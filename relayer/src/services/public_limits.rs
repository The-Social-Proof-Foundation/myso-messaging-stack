//! Rate limits and abuse thresholds for public groups (per IP for readers, per wallet for
//! posters). Values are the v1 defaults from `docs/myso-messaging-stack/PublicGroups-Plan.md`.
//!
//! The rules run against a [`LimitStore`]: in memory (one relayer instance) or Redis
//! (`REDIS_URL`, shared by every instance). A Redis error fails open with a warning, so an outage
//! loosens limits instead of refusing every request.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use tracing::warn;

/// A request that went over a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limited {
    pub retry_after_secs: u64,
    pub code: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpBucket {
    History,
    Discovery,
    Signature,
    Reconnect,
}

impl IpBucket {
    fn rule(self) -> (usize, Duration) {
        match self {
            Self::History => (60, Duration::from_secs(60)),
            Self::Discovery => (30, Duration::from_secs(60)),
            Self::Signature => (10, Duration::from_secs(60)),
            Self::Reconnect => (10, Duration::from_secs(60)),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::History => "history",
            Self::Discovery => "discovery",
            Self::Signature => "signature",
            Self::Reconnect => "reconnect",
        }
    }
}

pub const MAX_WS_PER_IP: usize = 3;
pub const MAX_MENTIONS: usize = 5;

const IP_429_LIMIT: usize = 20;
const IP_429_WINDOW: Duration = Duration::from_secs(600);
const IP_BLOCK: Duration = Duration::from_secs(900);

const POSTS_PER_GROUP: (usize, Duration) = (5, Duration::from_secs(10));
const POSTS_GLOBAL: (usize, Duration) = (30, Duration::from_secs(60));
const SAME_TEXT: (usize, Duration) = (3, Duration::from_secs(60));
const SPAM_STRIKES: (usize, Duration) = (3, Duration::from_secs(300));
const SPAM_MUTE: Duration = Duration::from_secs(600);
/// Slow-mode timestamps outlive the longest slow mode (24 h).
const LAST_POST_TTL: Duration = Duration::from_secs(86_400);
/// Accounts younger than [`NEW_ACCOUNT_AGE`] post at most once per this interval.
const NEW_ACCOUNT_POST_INTERVAL: Duration = Duration::from_secs(30);
const REACTIONS_PER_WALLET: (usize, Duration) = (60, Duration::from_secs(60));
/// One reaction push per reactor and message in this window, so toggling doesn't spam the author.
const REACTION_PUSH_INTERVAL: Duration = Duration::from_secs(600);
pub const NEW_ACCOUNT_AGE: Duration = Duration::from_secs(86_400);
/// Accounts younger than this can't post links outside the group's allowlist.
pub const LINK_MIN_ACCOUNT_AGE: Duration = Duration::from_secs(7 * 86_400);

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn secs_ceil(wait_ms: u64) -> u64 {
    wait_ms.div_ceil(1000).max(1)
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(ms)
        .unwrap_or(0)
}

/// Storage primitives the rules need. Times are unix milliseconds from the caller.
#[async_trait]
pub trait LimitStore: Send + Sync {
    /// Counts a hit unless `key` already has `max` hits within `window_ms`; then returns the
    /// milliseconds until the oldest expires.
    async fn hit(&self, key: &str, max: usize, window_ms: u64, now: u64) -> Result<Result<(), u64>, String>;
    /// Milliseconds left on a deadline set by [`Self::set_deadline`], if any.
    async fn remaining(&self, key: &str, now: u64) -> Result<Option<u64>, String>;
    async fn set_deadline(&self, key: &str, until: u64, now: u64) -> Result<(), String>;
    async fn last(&self, key: &str) -> Result<Option<u64>, String>;
    async fn set_last(&self, key: &str, now: u64, ttl_ms: u64) -> Result<(), String>;
    /// Takes a connection slot for `ip` unless it already holds `max`.
    async fn ws_acquire(&self, ip: &str, max: usize) -> Result<bool, String>;
    async fn ws_release(&self, ip: &str);
}

/// Maps above this size are swept of expired entries on the next write.
const SWEEP_LEN: usize = 16_384;

#[derive(Default)]
pub struct MemoryLimitStore {
    windows: Mutex<HashMap<String, (u64, VecDeque<u64>)>>,
    deadlines: Mutex<HashMap<String, u64>>,
    lasts: Mutex<HashMap<String, (u64, u64)>>,
    ws: Mutex<HashMap<String, usize>>,
}

#[async_trait]
impl LimitStore for MemoryLimitStore {
    async fn hit(&self, key: &str, max: usize, window_ms: u64, now: u64) -> Result<Result<(), u64>, String> {
        let mut windows = self.windows.lock().expect("limit store poisoned");
        if windows.len() > SWEEP_LEN {
            windows.retain(|_, (window, q)| q.back().is_some_and(|t| now.saturating_sub(*t) < *window));
        }
        let (window, queue) = windows
            .entry(key.to_string())
            .or_insert_with(|| (window_ms, VecDeque::new()));
        *window = window_ms;
        while queue.front().is_some_and(|t| now.saturating_sub(*t) >= window_ms) {
            queue.pop_front();
        }
        if queue.len() >= max {
            let oldest = *queue.front().expect("non-empty at limit");
            return Ok(Err(window_ms.saturating_sub(now.saturating_sub(oldest))));
        }
        queue.push_back(now);
        Ok(Ok(()))
    }

    async fn remaining(&self, key: &str, now: u64) -> Result<Option<u64>, String> {
        let deadlines = self.deadlines.lock().expect("limit store poisoned");
        Ok(deadlines.get(key).filter(|until| **until > now).map(|until| until - now))
    }

    async fn set_deadline(&self, key: &str, until: u64, now: u64) -> Result<(), String> {
        let mut deadlines = self.deadlines.lock().expect("limit store poisoned");
        if deadlines.len() > SWEEP_LEN {
            deadlines.retain(|_, until| *until > now);
        }
        deadlines.insert(key.to_string(), until);
        Ok(())
    }

    async fn last(&self, key: &str) -> Result<Option<u64>, String> {
        Ok(self
            .lasts
            .lock()
            .expect("limit store poisoned")
            .get(key)
            .map(|(at, _)| *at))
    }

    async fn set_last(&self, key: &str, now: u64, ttl_ms: u64) -> Result<(), String> {
        let mut lasts = self.lasts.lock().expect("limit store poisoned");
        if lasts.len() > SWEEP_LEN {
            lasts.retain(|_, (at, ttl)| now.saturating_sub(*at) < *ttl);
        }
        lasts.insert(key.to_string(), (now, ttl_ms));
        Ok(())
    }

    async fn ws_acquire(&self, ip: &str, max: usize) -> Result<bool, String> {
        let mut ws = self.ws.lock().expect("limit store poisoned");
        let count = ws.entry(ip.to_string()).or_insert(0);
        if *count >= max {
            return Ok(false);
        }
        *count += 1;
        Ok(true)
    }

    async fn ws_release(&self, ip: &str) {
        let mut ws = self.ws.lock().expect("limit store poisoned");
        if let Some(count) = ws.get_mut(ip) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                ws.remove(ip);
            }
        }
    }
}

/// Redis-backed store shared by every relayer instance. Keys are prefixed `pg:lim:` and expire
/// on their own.
pub struct RedisLimitStore {
    conn: redis::aio::ConnectionManager,
    hit_script: redis::Script,
    ws_acquire_script: redis::Script,
    ws_release_script: redis::Script,
}

const KEY_PREFIX: &str = "pg:lim:";
/// A crashed instance's WebSocket counts clear themselves after this long.
const WS_COUNT_TTL_MS: u64 = 3_600_000;

impl RedisLimitStore {
    pub async fn connect(url: &str) -> Result<Self, String> {
        let client = redis::Client::open(url).map_err(|e| e.to_string())?;
        let conn = redis::aio::ConnectionManager::new(client)
            .await
            .map_err(|e| e.to_string())?;
        Ok(Self {
            conn,
            hit_script: redis::Script::new(
                r"
                local now = tonumber(ARGV[1])
                local window = tonumber(ARGV[2])
                local max = tonumber(ARGV[3])
                redis.call('ZREMRANGEBYSCORE', KEYS[1], '-inf', now - window)
                if redis.call('ZCARD', KEYS[1]) >= max then
                  local oldest = redis.call('ZRANGE', KEYS[1], 0, 0, 'WITHSCORES')
                  return window - (now - tonumber(oldest[2]))
                end
                redis.call('ZADD', KEYS[1], now, ARGV[4])
                redis.call('PEXPIRE', KEYS[1], window)
                return -1
                ",
            ),
            ws_acquire_script: redis::Script::new(
                r"
                local n = redis.call('INCR', KEYS[1])
                redis.call('PEXPIRE', KEYS[1], ARGV[2])
                if n > tonumber(ARGV[1]) then
                  redis.call('DECR', KEYS[1])
                  return 0
                end
                return 1
                ",
            ),
            ws_release_script: redis::Script::new(
                r"
                local n = redis.call('DECR', KEYS[1])
                if n <= 0 then redis.call('DEL', KEYS[1]) end
                return n
                ",
            ),
        })
    }

    fn key(key: &str) -> String {
        format!("{KEY_PREFIX}{key}")
    }
}

#[async_trait]
impl LimitStore for RedisLimitStore {
    async fn hit(&self, key: &str, max: usize, window_ms: u64, now: u64) -> Result<Result<(), u64>, String> {
        let mut conn = self.conn.clone();
        let member = format!("{now}:{}", uuid::Uuid::new_v4().simple());
        let wait: i64 = self
            .hit_script
            .key(Self::key(key))
            .arg(now)
            .arg(window_ms)
            .arg(max)
            .arg(member)
            .invoke_async(&mut conn)
            .await
            .map_err(|e| e.to_string())?;
        Ok(if wait < 0 {
            Ok(())
        } else {
            Err(u64::try_from(wait).unwrap_or(0))
        })
    }

    async fn remaining(&self, key: &str, now: u64) -> Result<Option<u64>, String> {
        let mut conn = self.conn.clone();
        let until: Option<u64> = redis::cmd("GET")
            .arg(Self::key(key))
            .query_async(&mut conn)
            .await
            .map_err(|e| e.to_string())?;
        Ok(until.filter(|until| *until > now).map(|until| until - now))
    }

    async fn set_deadline(&self, key: &str, until: u64, now: u64) -> Result<(), String> {
        let mut conn = self.conn.clone();
        redis::cmd("SET")
            .arg(Self::key(key))
            .arg(until)
            .arg("PX")
            .arg(until.saturating_sub(now).max(1))
            .query_async::<()>(&mut conn)
            .await
            .map_err(|e| e.to_string())
    }

    async fn last(&self, key: &str) -> Result<Option<u64>, String> {
        let mut conn = self.conn.clone();
        redis::cmd("GET")
            .arg(Self::key(key))
            .query_async(&mut conn)
            .await
            .map_err(|e| e.to_string())
    }

    async fn set_last(&self, key: &str, now: u64, ttl_ms: u64) -> Result<(), String> {
        let mut conn = self.conn.clone();
        redis::cmd("SET")
            .arg(Self::key(key))
            .arg(now)
            .arg("PX")
            .arg(ttl_ms.max(1))
            .query_async::<()>(&mut conn)
            .await
            .map_err(|e| e.to_string())
    }

    async fn ws_acquire(&self, ip: &str, max: usize) -> Result<bool, String> {
        let mut conn = self.conn.clone();
        let ok: i64 = self
            .ws_acquire_script
            .key(Self::key(&format!("ws:{ip}")))
            .arg(max)
            .arg(WS_COUNT_TTL_MS)
            .invoke_async(&mut conn)
            .await
            .map_err(|e| e.to_string())?;
        Ok(ok == 1)
    }

    async fn ws_release(&self, ip: &str) {
        let mut conn = self.conn.clone();
        if let Err(e) = self
            .ws_release_script
            .key(Self::key(&format!("ws:{ip}")))
            .invoke_async::<i64>(&mut conn)
            .await
        {
            warn!("public limits: ws release for {ip} failed: {e}");
        }
    }
}

/// The rules. Cheap to share: everything lives in the store.
pub struct PublicLimits {
    store: Arc<dyn LimitStore>,
}

impl Default for PublicLimits {
    fn default() -> Self {
        Self::new()
    }
}

/// Releases a WebSocket slot for its IP when dropped.
pub struct WsPermit {
    store: Arc<dyn LimitStore>,
    ip: String,
}

impl Drop for WsPermit {
    fn drop(&mut self) {
        let store = self.store.clone();
        let ip = std::mem::take(&mut self.ip);
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move { store.ws_release(&ip).await });
            }
            Err(_) => warn!("public limits: WebSocket slot for {ip} dropped outside a runtime"),
        }
    }
}

fn fail_open<T>(what: &str, result: Result<T, String>, fallback: T) -> T {
    result.unwrap_or_else(|e| {
        warn!("public limits: {what} failed, allowing: {e}");
        fallback
    })
}

impl PublicLimits {
    /// In-memory limits for a single instance.
    pub fn new() -> Self {
        Self::with_store(Arc::new(MemoryLimitStore::default()))
    }

    pub fn with_store(store: Arc<dyn LimitStore>) -> Self {
        Self { store }
    }

    pub async fn check_ip(&self, ip: &str, bucket: IpBucket) -> Result<(), Limited> {
        self.check_ip_at(ip, bucket, now_ms()).await
    }

    pub async fn check_ip_at(&self, ip: &str, bucket: IpBucket, now: u64) -> Result<(), Limited> {
        let block_key = format!("ipblock:{ip}");
        if let Some(left) = fail_open("ip block", self.store.remaining(&block_key, now).await, None) {
            return Err(Limited {
                retry_after_secs: secs_ceil(left),
                code: "IP_BLOCKED",
            });
        }
        let (max, window) = bucket.rule();
        let key = format!("ip:{}:{ip}", bucket.name());
        let hit = fail_open("ip bucket", self.store.hit(&key, max, ms(window), now).await, Ok(()));
        let Err(wait) = hit else {
            return Ok(());
        };
        let rejections = fail_open(
            "ip rejections",
            self.store
                .hit(&format!("ip429:{ip}"), IP_429_LIMIT, ms(IP_429_WINDOW), now)
                .await,
            Ok(()),
        );
        if rejections.is_err() {
            fail_open(
                "ip block set",
                self.store.set_deadline(&block_key, now + ms(IP_BLOCK), now).await,
                (),
            );
        }
        Err(Limited {
            retry_after_secs: secs_ceil(wait),
            code: "RATE_LIMITED",
        })
    }

    pub async fn acquire_ws(&self, ip: &str) -> Option<WsPermit> {
        fail_open("ws acquire", self.store.ws_acquire(ip, MAX_WS_PER_IP).await, true).then(|| {
            WsPermit {
                store: self.store.clone(),
                ip: ip.to_string(),
            }
        })
    }

    /// Checks and counts a post. Staff skip slow mode only; every other limit applies to them.
    pub async fn check_post(
        &self,
        wallet: &str,
        group_id: &str,
        text_hash: &str,
        slow_mode_secs: u32,
        is_staff: bool,
    ) -> Result<(), Limited> {
        self.check_post_at(wallet, group_id, text_hash, slow_mode_secs, is_staff, now_ms())
            .await
    }

    pub async fn check_post_at(
        &self,
        wallet: &str,
        group_id: &str,
        text_hash: &str,
        slow_mode_secs: u32,
        is_staff: bool,
        now: u64,
    ) -> Result<(), Limited> {
        let pair = format!("{wallet}:{group_id}");
        let mute_key = format!("spammute:{pair}");
        if let Some(left) = fail_open("spam mute", self.store.remaining(&mute_key, now).await, None) {
            return Err(Limited {
                retry_after_secs: secs_ceil(left),
                code: "SPAM_MUTED",
            });
        }
        let last_key = format!("last:{pair}");
        if !is_staff && slow_mode_secs > 0 {
            if let Some(last) = fail_open("slow mode", self.store.last(&last_key).await, None) {
                let slow = u64::from(slow_mode_secs) * 1000;
                let elapsed = now.saturating_sub(last);
                if elapsed < slow {
                    return Err(Limited {
                        retry_after_secs: secs_ceil(slow - elapsed),
                        code: "SLOW_MODE",
                    });
                }
            }
        }
        let rate = |result| match fail_open("post rate", result, Ok(())) {
            Ok(()) => Ok(()),
            Err(wait) => Err(Limited {
                retry_after_secs: secs_ceil(wait),
                code: "RATE_LIMITED",
            }),
        };
        rate(self
            .store
            .hit(&format!("post:{pair}"), POSTS_PER_GROUP.0, ms(POSTS_PER_GROUP.1), now)
            .await)?;
        rate(self
            .store
            .hit(&format!("postall:{wallet}"), POSTS_GLOBAL.0, ms(POSTS_GLOBAL.1), now)
            .await)?;
        let same = fail_open(
            "same text",
            self.store
                .hit(&format!("text:{wallet}:{text_hash}"), SAME_TEXT.0, ms(SAME_TEXT.1), now)
                .await,
            Ok(()),
        );
        if let Err(wait) = same {
            self.strike(&pair, now).await;
            return Err(Limited {
                retry_after_secs: secs_ceil(wait),
                code: "DUPLICATE_TEXT",
            });
        }
        fail_open(
            "slow mode set",
            self.store.set_last(&last_key, now, ms(LAST_POST_TTL)).await,
            (),
        );
        Ok(())
    }

    /// New accounts: one post per 30 s across all public groups.
    pub async fn check_reaction(&self, wallet: &str) -> Result<(), Limited> {
        let hit = fail_open(
            "reaction",
            self.store
                .hit(
                    &format!("react:{wallet}"),
                    REACTIONS_PER_WALLET.0,
                    ms(REACTIONS_PER_WALLET.1),
                    now_ms(),
                )
                .await,
            Ok(()),
        );
        hit.map_err(|wait| Limited {
            retry_after_secs: secs_ceil(wait),
            code: "RATE_LIMITED",
        })
    }

    /// True the first time `reactor` reacts to `message_id` within the push interval.
    pub async fn take_reaction_push(&self, message_id: &str, reactor: &str) -> bool {
        fail_open(
            "reaction push",
            self.store
                .hit(
                    &format!("reactpush:{message_id}:{reactor}"),
                    1,
                    ms(REACTION_PUSH_INTERVAL),
                    now_ms(),
                )
                .await,
            Ok(()),
        )
        .is_ok()
    }

    pub async fn check_new_account(&self, wallet: &str) -> Result<(), Limited> {
        self.check_new_account_at(wallet, now_ms()).await
    }

    pub async fn check_new_account_at(&self, wallet: &str, now: u64) -> Result<(), Limited> {
        let hit = fail_open(
            "new account",
            self.store
                .hit(&format!("new:{wallet}"), 1, ms(NEW_ACCOUNT_POST_INTERVAL), now)
                .await,
            Ok(()),
        );
        hit.map_err(|wait| Limited {
            retry_after_secs: secs_ceil(wait),
            code: "NEW_ACCOUNT_SLOW",
        })
    }

    /// Counts a spam rejection; three within five minutes mute the wallet in that group for ten.
    async fn strike(&self, pair: &str, now: u64) {
        let struck_out = fail_open(
            "spam strike",
            self.store
                .hit(&format!("strike:{pair}"), SPAM_STRIKES.0 - 1, ms(SPAM_STRIKES.1), now)
                .await,
            Ok(()),
        )
        .is_err();
        if struck_out {
            fail_open(
                "spam mute set",
                self.store
                    .set_deadline(&format!("spammute:{pair}"), now + ms(SPAM_MUTE), now)
                    .await,
                (),
            );
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const S: u64 = 1000;

    /// The rule suite, run against any store (memory here, Redis in an integration test).
    pub(crate) async fn run_rule_suite(store: Arc<dyn LimitStore>, tag: &str) {
        let limits = PublicLimits::with_store(store);
        let ip = format!("1.1.1.{tag}");
        let now = 1_000_000;
        for _ in 0..10 {
            assert!(limits.check_ip_at(&ip, IpBucket::Signature, now).await.is_ok());
        }
        let err = limits.check_ip_at(&ip, IpBucket::Signature, now).await.unwrap_err();
        assert_eq!(err.code, "RATE_LIMITED");
        assert!(limits.check_ip_at(&format!("2.{ip}"), IpBucket::Signature, now).await.is_ok());
        assert!(limits.check_ip_at(&ip, IpBucket::History, now).await.is_ok());
        for _ in 0..20 {
            let _ = limits.check_ip_at(&ip, IpBucket::Signature, now).await;
        }
        let err = limits.check_ip_at(&ip, IpBucket::History, now).await.unwrap_err();
        assert_eq!(err.code, "IP_BLOCKED");

        let a = format!("0xa{tag}");
        limits.check_post_at(&a, "g", "h1", 30, false, now).await.unwrap();
        let err = limits.check_post_at(&a, "g", "h2", 30, false, now + 10 * S).await.unwrap_err();
        assert_eq!((err.code, err.retry_after_secs), ("SLOW_MODE", 20));
        assert!(limits.check_post_at(&a, "g", "h3", 30, false, now + 31 * S).await.is_ok());
        let staff = format!("0xs{tag}");
        limits.check_post_at(&staff, "g", "h1", 30, true, now).await.unwrap();
        assert!(limits.check_post_at(&staff, "g", "h2", 30, true, now).await.is_ok());

        let b = format!("0xb{tag}");
        for i in 0..5 {
            limits.check_post_at(&b, "g", &format!("h{i}"), 0, false, now).await.unwrap();
        }
        let err = limits.check_post_at(&b, "g", "h9", 0, false, now).await.unwrap_err();
        assert_eq!(err.code, "RATE_LIMITED");
        assert!(limits.check_post_at(&b, "other", "h9", 0, false, now).await.is_ok());

        let c = format!("0xc{tag}");
        let mut t = now;
        for _ in 0..3 {
            limits.check_post_at(&c, "g", "same", 0, false, t).await.unwrap();
            t += 3 * S;
        }
        for _ in 0..3 {
            let err = limits.check_post_at(&c, "g", "same", 0, false, t).await.unwrap_err();
            assert_eq!(err.code, "DUPLICATE_TEXT");
            t += 3 * S;
        }
        let err = limits.check_post_at(&c, "g", "fresh", 0, false, t).await.unwrap_err();
        assert_eq!(err.code, "SPAM_MUTED");

        let n = format!("0xn{tag}");
        limits.check_new_account_at(&n, now).await.unwrap();
        let err = limits.check_new_account_at(&n, now + 5 * S).await.unwrap_err();
        assert_eq!((err.code, err.retry_after_secs), ("NEW_ACCOUNT_SLOW", 25));
        assert!(limits.check_new_account_at(&n, now + 30 * S).await.is_ok());

        let ws_ip = format!("ws.{tag}");
        let mut permits = Vec::new();
        for _ in 0..MAX_WS_PER_IP {
            permits.push(limits.acquire_ws(&ws_ip).await.expect("slot"));
        }
        assert!(limits.acquire_ws(&ws_ip).await.is_none());
        drop(permits);
        // Releases run on spawned tasks.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(limits.acquire_ws(&ws_ip).await.is_some());
    }

    #[tokio::test]
    async fn memory_store_rules() {
        run_rule_suite(Arc::new(MemoryLimitStore::default()), "mem").await;
    }

    /// Run with `REDIS_URL=redis://127.0.0.1:6379 cargo test --lib redis_store_rules -- --ignored`.
    #[tokio::test]
    #[ignore = "requires REDIS_URL"]
    async fn redis_store_rules() {
        let url = std::env::var("REDIS_URL").expect("REDIS_URL required");
        let store = RedisLimitStore::connect(&url).await.unwrap();
        run_rule_suite(Arc::new(store), &uuid::Uuid::new_v4().simple().to_string()).await;
    }
}
