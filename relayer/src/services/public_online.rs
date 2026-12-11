//! "N online" for public groups: live readers across relayer instances.
//!
//! Without Redis this is the local instance's subscriber count. With `REDIS_URL`, every instance
//! writes its count per group into the hash `pg:online:{group}` (field = instance id, value =
//! `count:timestamp_ms`) every [`HEARTBEAT`]; readers add up fields younger than [`STALE_AFTER`],
//! so a crashed instance drops out on its own.

use std::sync::Arc;
use std::time::Duration;

use tracing::warn;

use super::public_groups::PublicGroupRegistry;
use super::public_limits::now_ms;
use super::realtime::RealtimeHub;

pub const HEARTBEAT: Duration = Duration::from_secs(30);
const STALE_AFTER: Duration = Duration::from_secs(90);

pub struct PublicOnline {
    redis: Option<redis::aio::ConnectionManager>,
    instance: String,
}

fn key(group_id: &str) -> String {
    format!("pg:online:{}", group_id.to_ascii_lowercase())
}

/// Sums `count:timestamp` fields written within [`STALE_AFTER`], skipping `exclude`.
fn sum_fresh(fields: &[(String, String)], exclude: &str, now: u64) -> usize {
    let stale_ms = u64::try_from(STALE_AFTER.as_millis()).unwrap_or(u64::MAX);
    fields
        .iter()
        .filter(|(instance, _)| instance != exclude)
        .filter_map(|(_, value)| {
            let (count, at) = value.split_once(':')?;
            let at: u64 = at.parse().ok()?;
            (now.saturating_sub(at) < stale_ms).then(|| count.parse::<usize>().ok())?
        })
        .sum()
}

impl PublicOnline {
    pub fn local() -> Self {
        Self {
            redis: None,
            instance: String::new(),
        }
    }

    pub async fn redis(url: &str) -> Result<Self, String> {
        let client = redis::Client::open(url).map_err(|e| e.to_string())?;
        let conn = redis::aio::ConnectionManager::new(client)
            .await
            .map_err(|e| e.to_string())?;
        Ok(Self {
            redis: Some(conn),
            instance: uuid::Uuid::new_v4().simple().to_string(),
        })
    }

    /// This instance's live count plus other instances' last heartbeats.
    pub async fn online(&self, hub: &RealtimeHub, group_id: &str) -> usize {
        let local = hub.subscriber_count(group_id);
        let Some(conn) = &self.redis else {
            return local;
        };
        let mut conn = conn.clone();
        match redis::cmd("HGETALL")
            .arg(key(group_id))
            .query_async::<Vec<(String, String)>>(&mut conn)
            .await
        {
            Ok(fields) => local + sum_fresh(&fields, &self.instance, now_ms()),
            Err(e) => {
                warn!("public online count for {group_id} failed: {e}");
                local
            }
        }
    }

    /// Heartbeat loop; returns at once without Redis.
    pub async fn run(self: Arc<Self>, hub: Arc<RealtimeHub>, registry: Arc<PublicGroupRegistry>) {
        let Some(conn) = self.redis.clone() else {
            return;
        };
        let stale_ms = u64::try_from(STALE_AFTER.as_millis()).unwrap_or(u64::MAX);
        let mut tick = tokio::time::interval(HEARTBEAT);
        loop {
            tick.tick().await;
            let now = now_ms();
            let mut pipe = redis::pipe();
            for group_id in registry.group_ids() {
                let count = hub.subscriber_count(&group_id);
                let key = key(&group_id);
                if count > 0 {
                    pipe.cmd("HSET")
                        .arg(&key)
                        .arg(&self.instance)
                        .arg(format!("{count}:{now}"))
                        .ignore();
                    pipe.cmd("PEXPIRE").arg(&key).arg(stale_ms).ignore();
                } else {
                    pipe.cmd("HDEL").arg(&key).arg(&self.instance).ignore();
                }
            }
            let mut conn = conn.clone();
            if let Err(e) = pipe.query_async::<()>(&mut conn).await {
                warn!("public online heartbeat failed: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_fresh_counts_from_other_instances() {
        let now = 1_000_000;
        let fields = vec![
            ("me".to_string(), format!("5:{now}")),
            ("a".to_string(), format!("7:{}", now - 10_000)),
            ("b".to_string(), format!("3:{}", now - 200_000)),
            ("c".to_string(), "garbage".to_string()),
        ];
        assert_eq!(sum_fresh(&fields, "me", now), 7);
    }

    /// Run with `REDIS_URL=redis://127.0.0.1:6379 cargo test --lib two_instances -- --ignored`.
    #[tokio::test]
    #[ignore = "requires REDIS_URL"]
    async fn two_instances_share_counts_through_redis() {
        use crate::models::PublicGroup;
        use crate::storage::InMemoryPublicGroupStore;

        let url = std::env::var("REDIS_URL").expect("REDIS_URL required");
        let group = format!("0x{}", uuid::Uuid::new_v4().simple());
        let registry = Arc::new(PublicGroupRegistry::new(Arc::new(InMemoryPublicGroupStore::new())));
        registry.insert_for_tests(PublicGroup::new(
            group.clone(),
            "u".into(),
            "0xa".into(),
            "G".into(),
            chrono::Utc::now(),
        ));

        let hub_a = Arc::new(RealtimeHub::new());
        let hub_b = Arc::new(RealtimeHub::new());
        let a = Arc::new(PublicOnline::redis(&url).await.unwrap());
        let b = Arc::new(PublicOnline::redis(&url).await.unwrap());
        let _a1 = hub_a.subscribe_public(&group);
        let _a2 = hub_a.subscribe_public(&group);
        let _b1 = hub_b.subscribe_public(&group);
        // The first interval tick fires immediately.
        tokio::spawn(a.clone().run(hub_a.clone(), registry.clone()));
        tokio::spawn(b.clone().run(hub_b.clone(), registry.clone()));
        tokio::time::sleep(Duration::from_millis(300)).await;

        assert_eq!(a.online(&hub_a, &group).await, 3);
        assert_eq!(b.online(&hub_b, &group).await, 3);
    }

    #[tokio::test]
    async fn local_mode_counts_this_instance() {
        let hub = RealtimeHub::new();
        let online = PublicOnline::local();
        let _a = hub.subscribe_public("0xg");
        let _b = hub.subscribe_public("0xg");
        assert_eq!(online.online(&hub, "0xg").await, 2);
        assert_eq!(online.online(&hub, "0xother").await, 0);
    }
}
