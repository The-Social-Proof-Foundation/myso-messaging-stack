//! Public-group push load control.
//!
//! Every public message would push each member who wants every message. When one group (or all
//! groups together) would push faster than APNs fan-out can sustain, that group switches to
//! bundled mode: members who want every message get one "N new messages" push per
//! [`DIGEST_INTERVAL_MS`] instead of one per message, while mentions, replies and announcements
//! still push right away. Once the rate has stayed under the exit thresholds for
//! [`EXIT_HOLD_MS`], the group returns to a push per message.
//!
//! The rate counts intended recipients (before presence and token filtering) whether or not the
//! group is bundled, so it keeps measuring what direct pushing would cost. State lives in a
//! [`PushLoadStore`]: in memory (one relayer instance) or Redis (`REDIS_URL`, shared by every
//! instance, so a group's rate covers all of its messages and each digest goes out once).
//! A store error fails open to direct pushes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tracing::warn;

use crate::services::public_limits::now_ms;

/// Span the push rate is averaged over.
pub const RATE_WINDOW_MS: u64 = 10_000;
/// One group alone pushing faster than this (recipients per second) gets bundled.
pub const GROUP_ENTER_PER_SEC: f64 = 1_000.0;
/// A bundled group returns to direct pushes below this, after [`EXIT_HOLD_MS`].
pub const GROUP_EXIT_PER_SEC: f64 = 250.0;
/// All public groups together pushing faster than this bundles every contributing group.
pub const GLOBAL_ENTER_PER_SEC: f64 = 5_000.0;
pub const GLOBAL_EXIT_PER_SEC: f64 = 2_000.0;
/// Under global pressure, groups pushing less than this stay direct: they aren't the cause.
pub const GLOBAL_CONTRIBUTOR_PER_SEC: f64 = 100.0;
/// The rate must stay under the exit thresholds this long before bundling ends, so a group
/// hovering around the threshold doesn't flap.
pub const EXIT_HOLD_MS: u64 = 60_000;
/// How often a bundled group sends its "N new messages" push.
pub const DIGEST_INTERVAL_MS: u64 = 30_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushMode {
    Direct,
    Bundled,
}

/// What to do with one new message's pushes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushDecision {
    pub mode: PushMode,
    /// Messages bundled before this one that must go out now because bundling just ended.
    pub flush: u32,
}

impl PushDecision {
    const DIRECT: Self = Self {
        mode: PushMode::Direct,
        flush: 0,
    };
    const BUNDLED: Self = Self {
        mode: PushMode::Bundled,
        flush: 0,
    };
}

/// A digest owed to a group's members.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digest {
    pub group_id: String,
    pub count: u32,
}

fn overloaded(group: f64, global: f64) -> bool {
    group > GROUP_ENTER_PER_SEC || (global > GLOBAL_ENTER_PER_SEC && group >= GLOBAL_CONTRIBUTOR_PER_SEC)
}

fn calm(group: f64, global: f64) -> bool {
    group < GROUP_EXIT_PER_SEC && (global < GLOBAL_EXIT_PER_SEC || group < GLOBAL_CONTRIBUTOR_PER_SEC)
}

/// Times are unix milliseconds from the caller.
#[async_trait]
pub trait PushLoadStore: Send + Sync {
    /// Records a message that would push `recipients` members and decides how to send it.
    async fn record(&self, group_id: &str, recipients: u64, now: u64) -> Result<PushDecision, String>;
    /// Digests whose interval has passed, plus whatever is left in groups whose bundling ends
    /// because they have been calm long enough with no new messages.
    async fn take_due(&self, now: u64) -> Result<Vec<Digest>, String>;
}

// === In-memory ===

#[derive(Default)]
struct Window {
    samples: Vec<(u64, u64)>,
}

impl Window {
    fn prune(&mut self, now: u64) {
        self.samples
            .retain(|(at, _)| now.saturating_sub(*at) < RATE_WINDOW_MS);
    }

    fn add(&mut self, now: u64, pushes: u64) {
        self.prune(now);
        self.samples.push((now, pushes));
    }

    fn per_sec(&mut self, now: u64) -> f64 {
        self.prune(now);
        let total: u64 = self.samples.iter().map(|(_, n)| n).sum();
        total as f64 * 1_000.0 / RATE_WINDOW_MS as f64
    }
}

#[derive(Default)]
struct GroupState {
    window: Window,
    bundled: bool,
    calm_since: Option<u64>,
    pending: u32,
    last_digest: u64,
}

impl GroupState {
    /// Tracks how long the group has been calm; true once that reaches [`EXIT_HOLD_MS`].
    fn calm_long_enough(&mut self, is_calm: bool, now: u64) -> bool {
        if !is_calm {
            self.calm_since = None;
            return false;
        }
        let since = *self.calm_since.get_or_insert(now);
        now.saturating_sub(since) >= EXIT_HOLD_MS
    }

    fn end_bundling(&mut self) -> u32 {
        self.bundled = false;
        self.calm_since = None;
        std::mem::take(&mut self.pending)
    }
}

#[derive(Default)]
struct Inner {
    groups: HashMap<String, GroupState>,
    global: Window,
}

/// One relayer instance's counters.
#[derive(Default)]
pub struct MemoryPushLoadStore {
    inner: Mutex<Inner>,
}

impl MemoryPushLoadStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mode(&self, group_id: &str) -> PushMode {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match inner.groups.get(group_id) {
            Some(group) if group.bundled => PushMode::Bundled,
            _ => PushMode::Direct,
        }
    }

    fn record_sync(&self, group_id: &str, recipients: u64, now: u64) -> PushDecision {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.global.add(now, recipients);
        let global = inner.global.per_sec(now);
        let group = inner.groups.entry(group_id.to_string()).or_default();
        group.window.add(now, recipients);
        let rate = group.window.per_sec(now);

        if !group.bundled {
            if !overloaded(rate, global) {
                return PushDecision::DIRECT;
            }
            group.bundled = true;
            group.calm_since = None;
            group.last_digest = now;
            group.pending += 1;
            return PushDecision::BUNDLED;
        }
        if !group.calm_long_enough(calm(rate, global), now) {
            group.pending += 1;
            return PushDecision::BUNDLED;
        }
        PushDecision {
            mode: PushMode::Direct,
            flush: group.end_bundling(),
        }
    }

    fn take_due_sync(&self, now: u64) -> Vec<Digest> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Inner { groups, global } = &mut *inner;
        let global = global.per_sec(now);
        let mut due = Vec::new();
        groups.retain(|group_id, group| {
            let rate = group.window.per_sec(now);
            if group.bundled {
                let mut count = 0;
                if group.pending > 0 && now.saturating_sub(group.last_digest) >= DIGEST_INTERVAL_MS {
                    count = std::mem::take(&mut group.pending);
                    group.last_digest = now;
                }
                if group.calm_long_enough(calm(rate, global), now) {
                    count += group.end_bundling();
                }
                if count > 0 {
                    due.push(Digest {
                        group_id: group_id.clone(),
                        count,
                    });
                }
            }
            group.bundled || !group.window.samples.is_empty()
        });
        due
    }
}

#[async_trait]
impl PushLoadStore for MemoryPushLoadStore {
    async fn record(&self, group_id: &str, recipients: u64, now: u64) -> Result<PushDecision, String> {
        Ok(self.record_sync(group_id, recipients, now))
    }

    async fn take_due(&self, now: u64) -> Result<Vec<Digest>, String> {
        Ok(self.take_due_sync(now))
    }
}

// === Redis ===

const KEY_PREFIX: &str = "pg:push:";
/// A bundled group with no messages and no digest loop (every instance down) clears itself.
const STATE_TTL_MS: u64 = 600_000;

/// Shared helpers: `rate(key, now, add)` sums one-second buckets inside the window (adding
/// `add` to the current one), `calm_long_enough(state, is_calm, now)` tracks the calm hold.
const LUA_PRELUDE: &str = r"
local window = tonumber(ARGV[3])
local function rate(key, now, add)
  local sec = math.floor(now / 1000)
  if add > 0 then
    redis.call('HINCRBY', key, sec, add)
    redis.call('PEXPIRE', key, window * 2)
  end
  local oldest = sec - math.floor(window / 1000)
  local all = redis.call('HGETALL', key)
  local total = 0
  for i = 1, #all, 2 do
    if tonumber(all[i]) <= oldest then
      redis.call('HDEL', key, all[i])
    else
      total = total + tonumber(all[i + 1])
    end
  end
  return total * 1000 / window
end
local enter, exit_rate = tonumber(ARGV[4]), tonumber(ARGV[5])
local genter, gexit, contrib = tonumber(ARGV[6]), tonumber(ARGV[7]), tonumber(ARGV[8])
local hold, interval, ttl = tonumber(ARGV[9]), tonumber(ARGV[10]), tonumber(ARGV[11])
local function is_overloaded(g, all) return g > enter or (all > genter and g >= contrib) end
local function is_calm(g, all) return g < exit_rate and (all < gexit or g < contrib) end
local function calm_long_enough(state, calm, now)
  if not calm then
    redis.call('HDEL', state, 'calm_since')
    return false
  end
  local since = tonumber(redis.call('HGET', state, 'calm_since'))
  if not since then
    since = now
    redis.call('HSET', state, 'calm_since', now)
  end
  return now - since >= hold
end
local function end_bundling(state, set, group)
  local pending = tonumber(redis.call('HGET', state, 'pending')) or 0
  redis.call('DEL', state)
  redis.call('SREM', set, group)
  return pending
end
";

/// KEYS: group rate, global rate, group state, bundled set.
/// ARGV: now, group id, window, thresholds…, recipients (ARGV[12]).
/// Returns {bundled (0/1), flush}.
const RECORD_SCRIPT: &str = r"
local now, group = tonumber(ARGV[1]), ARGV[2]
local add = tonumber(ARGV[12])
local g = rate(KEYS[1], now, add)
local all = rate(KEYS[2], now, add)
local state, set = KEYS[3], KEYS[4]
if redis.call('HEXISTS', state, 'bundled') == 0 then
  if not is_overloaded(g, all) then return {0, 0} end
  redis.call('HSET', state, 'bundled', now, 'last_digest', now, 'pending', 1)
  redis.call('PEXPIRE', state, ttl)
  redis.call('SADD', set, group)
  return {1, 0}
end
redis.call('PEXPIRE', state, ttl)
if not calm_long_enough(state, is_calm(g, all), now) then
  redis.call('HINCRBY', state, 'pending', 1)
  return {1, 0}
end
return {0, end_bundling(state, set, group)}
";

/// Same KEYS and ARGV as the record script, without recipients. Returns the digest count.
const TAKE_DUE_SCRIPT: &str = r"
local now, group = tonumber(ARGV[1]), ARGV[2]
local state, set = KEYS[3], KEYS[4]
if redis.call('HEXISTS', state, 'bundled') == 0 then
  redis.call('SREM', set, group)
  return 0
end
local g = rate(KEYS[1], now, 0)
local all = rate(KEYS[2], now, 0)
local count = 0
local pending = tonumber(redis.call('HGET', state, 'pending')) or 0
local last = tonumber(redis.call('HGET', state, 'last_digest')) or 0
if pending > 0 and now - last >= interval then
  count = pending
  redis.call('HSET', state, 'pending', 0, 'last_digest', now)
end
if calm_long_enough(state, is_calm(g, all), now) then
  count = count + end_bundling(state, set, group)
end
return count
";

/// Counters shared by every relayer instance.
pub struct RedisPushLoadStore {
    conn: redis::aio::ConnectionManager,
    prefix: String,
    record_script: redis::Script,
    take_due_script: redis::Script,
}

impl RedisPushLoadStore {
    pub async fn connect(url: &str) -> Result<Self, String> {
        Self::connect_with_prefix(url, KEY_PREFIX).await
    }

    /// Keys under `prefix` instead of `pg:push:`, so tests sharing a Redis stay apart.
    pub async fn connect_with_prefix(url: &str, prefix: &str) -> Result<Self, String> {
        let client = redis::Client::open(url).map_err(|e| e.to_string())?;
        let conn = redis::aio::ConnectionManager::new(client)
            .await
            .map_err(|e| e.to_string())?;
        Ok(Self {
            conn,
            prefix: prefix.to_string(),
            record_script: redis::Script::new(&format!("{LUA_PRELUDE}{RECORD_SCRIPT}")),
            take_due_script: redis::Script::new(&format!("{LUA_PRELUDE}{TAKE_DUE_SCRIPT}")),
        })
    }

    /// Set of group ids currently bundled, walked by every instance's digest loop.
    fn bundled_set(&self) -> String {
        format!("{}bundled", self.prefix)
    }

    fn invocation<'a>(
        &self,
        script: &'a redis::Script,
        group_id: &str,
        now: u64,
    ) -> redis::ScriptInvocation<'a> {
        let prefix = &self.prefix;
        let mut invocation = script.prepare_invoke();
        invocation
            .key(format!("{prefix}rate:{group_id}"))
            .key(format!("{prefix}rate:_all"))
            .key(format!("{prefix}state:{group_id}"))
            .key(self.bundled_set())
            .arg(now)
            .arg(group_id)
            .arg(RATE_WINDOW_MS)
            .arg(GROUP_ENTER_PER_SEC)
            .arg(GROUP_EXIT_PER_SEC)
            .arg(GLOBAL_ENTER_PER_SEC)
            .arg(GLOBAL_EXIT_PER_SEC)
            .arg(GLOBAL_CONTRIBUTOR_PER_SEC)
            .arg(EXIT_HOLD_MS)
            .arg(DIGEST_INTERVAL_MS)
            .arg(STATE_TTL_MS);
        invocation
    }
}

#[async_trait]
impl PushLoadStore for RedisPushLoadStore {
    async fn record(&self, group_id: &str, recipients: u64, now: u64) -> Result<PushDecision, String> {
        let mut conn = self.conn.clone();
        let (bundled, flush): (i64, i64) = self.invocation(&self.record_script, group_id, now)
            .arg(recipients)
            .invoke_async(&mut conn)
            .await
            .map_err(|e| e.to_string())?;
        Ok(PushDecision {
            mode: if bundled == 1 {
                PushMode::Bundled
            } else {
                PushMode::Direct
            },
            flush: u32::try_from(flush).unwrap_or(0),
        })
    }

    async fn take_due(&self, now: u64) -> Result<Vec<Digest>, String> {
        let mut conn = self.conn.clone();
        let groups: Vec<String> = redis::cmd("SMEMBERS")
            .arg(self.bundled_set())
            .query_async(&mut conn)
            .await
            .map_err(|e| e.to_string())?;
        let mut due = Vec::new();
        for group_id in groups {
            let count: i64 = self.invocation(&self.take_due_script, &group_id, now)
                .invoke_async(&mut conn)
                .await
                .map_err(|e| e.to_string())?;
            if count > 0 {
                due.push(Digest {
                    group_id,
                    count: u32::try_from(count).unwrap_or(u32::MAX),
                });
            }
        }
        Ok(due)
    }
}

// === Facade ===

/// Push load control used by the handlers. Store errors fall back to direct pushes.
pub struct PublicPush {
    store: Arc<dyn PushLoadStore>,
}

impl Default for PublicPush {
    fn default() -> Self {
        Self::with_store(Arc::new(MemoryPushLoadStore::new()))
    }
}

impl PublicPush {
    pub fn with_store(store: Arc<dyn PushLoadStore>) -> Self {
        Self { store }
    }

    pub async fn record(&self, group_id: &str, recipients: usize) -> PushDecision {
        match self.store.record(group_id, recipients as u64, now_ms()).await {
            Ok(decision) => decision,
            Err(e) => {
                warn!("public push load: record failed ({e}); pushing directly");
                PushDecision::DIRECT
            }
        }
    }

    pub async fn take_due(&self) -> Vec<Digest> {
        self.store.take_due(now_ms()).await.unwrap_or_else(|e| {
            warn!("public push load: digest check failed ({e})");
            Vec::new()
        })
    }
}

/// Splits push recipients into those the message addresses (mentioned or the replied-to
/// author), who push right away even while bundled, and everyone else.
pub fn split_addressed(
    recipients: Vec<String>,
    mentions: &[String],
    reply_author: Option<&str>,
) -> (Vec<String>, Vec<String>) {
    recipients.into_iter().partition(|wallet| {
        mentions.iter().any(|m| m.eq_ignore_ascii_case(wallet))
            || reply_author.is_some_and(|r| r.eq_ignore_ascii_case(wallet))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: u64 = 1_700_000_000_000;

    /// A burst of 20 messages a second to 1,000 members, then one message every 10 s.
    async fn bundles_then_recovers(store: &dyn PushLoadStore, group: &str) {
        let mut now = START;
        let mut bundled = 0;
        for _ in 0..200 {
            now += 50;
            if store.record(group, 1_000, now).await.unwrap().mode == PushMode::Bundled {
                bundled += 1;
            }
        }
        assert!(
            (185..=190).contains(&bundled),
            "bundles once ten seconds of traffic pass 1,000 pushes/s (got {bundled})"
        );

        now += DIGEST_INTERVAL_MS;
        let due = store.take_due(now).await.unwrap();
        let due: Vec<_> = due.into_iter().filter(|d| d.group_id == group).collect();
        assert_eq!(due, vec![Digest { group_id: group.into(), count: bundled }]);
        assert!(
            store.take_due(now).await.unwrap().iter().all(|d| d.group_id != group),
            "one digest per interval"
        );

        let mut decision = PushDecision::BUNDLED;
        for _ in 0..12 {
            now += 10_000;
            decision = store.record(group, 1_000, now).await.unwrap();
            if decision.mode == PushMode::Direct {
                break;
            }
        }
        assert_eq!(decision.mode, PushMode::Direct, "direct again after the hold");
        assert!(decision.flush > 0, "messages bundled since the last digest go out on exit");
    }

    /// A burst, then silence: the digest loop alone ends bundling and sends the rest.
    async fn quiet_group_recovers_without_new_messages(store: &dyn PushLoadStore, group: &str) {
        let mut now = START;
        let mut bundled = 0;
        for _ in 0..200 {
            now += 50;
            if store.record(group, 1_000, now).await.unwrap().mode == PushMode::Bundled {
                bundled += 1;
            }
        }
        let mut sent = 0;
        for _ in 0..20 {
            now += 5_000;
            sent += store
                .take_due(now)
                .await
                .unwrap()
                .iter()
                .filter(|d| d.group_id == group)
                .map(|d| d.count)
                .sum::<u32>();
        }
        assert_eq!(sent, bundled, "every bundled message is counted in some digest");
        let next = store.record(group, 10, now + 1_000).await.unwrap();
        assert_eq!(next, PushDecision::DIRECT);
    }

    #[tokio::test]
    async fn small_groups_push_directly() {
        let store = MemoryPushLoadStore::new();
        for i in 0..100 {
            let decision = store.record("g", 50, START + i * 100).await.unwrap();
            assert_eq!(decision, PushDecision::DIRECT);
        }
        assert!(store.take_due(START + 60_000).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_busy_group_bundles_then_returns_to_direct_after_calming() {
        let store = MemoryPushLoadStore::new();
        bundles_then_recovers(&store, "big").await;
        assert_eq!(store.mode("big"), PushMode::Direct);
    }

    #[tokio::test]
    async fn a_quiet_group_leaves_bundling_on_its_own() {
        quiet_group_recovers_without_new_messages(&MemoryPushLoadStore::new(), "quiet").await;
    }

    #[tokio::test]
    async fn global_pressure_bundles_contributors_only() {
        let store = MemoryPushLoadStore::new();
        // Ten groups at ~600 pushes/s each: none alone is over 1,000, together 6,000.
        for step in 0..100 {
            let now = START + step * 100;
            for g in 0..10 {
                store.record(&format!("mid{g}"), 60, now).await.unwrap();
            }
            store.record("tiny", 1, now).await.unwrap();
        }
        assert_eq!(store.mode("mid0"), PushMode::Bundled);
        assert_eq!(store.mode("tiny"), PushMode::Direct);
    }

    #[test]
    fn addressed_recipients_are_split_out() {
        let (addressed, rest) = split_addressed(
            vec!["0xa".into(), "0xb".into(), "0xc".into()],
            &["0xA".into()],
            Some("0xc"),
        );
        assert_eq!(addressed, vec!["0xa", "0xc"]);
        assert_eq!(rest, vec!["0xb"]);
    }

    fn redis_url() -> String {
        std::env::var("REDIS_URL").expect("REDIS_URL required")
    }

    fn test_prefix() -> String {
        format!("test:push:{}:", uuid::Uuid::new_v4().simple())
    }

    fn unique_group() -> String {
        format!("t-{}", uuid::Uuid::new_v4().simple())
    }

    #[tokio::test]
    #[ignore = "requires REDIS_URL pointing at a test Redis"]
    async fn redis_store_bundles_then_recovers() {
        let prefix = test_prefix();
        let store = RedisPushLoadStore::connect_with_prefix(&redis_url(), &prefix).await.unwrap();
        bundles_then_recovers(&store, &unique_group()).await;
    }

    #[tokio::test]
    #[ignore = "requires REDIS_URL pointing at a test Redis"]
    async fn redis_store_quiet_group_leaves_bundling_on_its_own() {
        let prefix = test_prefix();
        let store = RedisPushLoadStore::connect_with_prefix(&redis_url(), &prefix).await.unwrap();
        quiet_group_recovers_without_new_messages(&store, &unique_group()).await;
    }

    #[tokio::test]
    #[ignore = "requires REDIS_URL pointing at a test Redis"]
    async fn redis_instances_share_rate_and_send_each_digest_once() {
        let prefix = test_prefix();
        let a = RedisPushLoadStore::connect_with_prefix(&redis_url(), &prefix).await.unwrap();
        let b = RedisPushLoadStore::connect_with_prefix(&redis_url(), &prefix).await.unwrap();
        let group = unique_group();
        let mut now = START;
        let mut bundled = 0;
        // 600 pushes per instance per second: neither alone would trip the group threshold.
        for i in 0..200 {
            now += 50;
            let store: &dyn PushLoadStore = if i % 2 == 0 { &a } else { &b };
            if store.record(&group, 600, now).await.unwrap().mode == PushMode::Bundled {
                bundled += 1;
            }
        }
        assert!(bundled > 0, "combined traffic across instances trips the group");
        now += DIGEST_INTERVAL_MS;
        let count = |due: Vec<Digest>| -> u32 {
            due.iter().filter(|d| d.group_id == group).map(|d| d.count).sum()
        };
        let from_a = count(a.take_due(now).await.unwrap());
        let from_b = count(b.take_due(now).await.unwrap());
        assert_eq!(from_a, bundled, "the first instance to check sends the digest");
        assert_eq!(from_b, 0, "the other instance doesn't send it again");
    }
}
