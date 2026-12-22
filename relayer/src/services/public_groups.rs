//! In-memory registry of public groups, mirrored from chain events and persisted through
//! [`PublicGroupStore`]. Every public group lives in memory (groups, not members), so hot-path
//! checks such as "is this group public?" stay synchronous.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use chrono::{DateTime, Utc};
use tracing::warn;

use crate::models::public_group::{
    PUBLIC_KIND_MEMBER_JOINED, PUBLIC_KIND_MEMBER_LEFT, PUBLIC_KIND_MEMBER_REMOVED,
};
use crate::models::{PublicGroup, PublicMessage};
use crate::storage::{PublicGroupStore, StorageResult};

use super::event_parser::PublicGroupChainEvent;

/// Metadata keys (`messaging::insert_group_data`) mirrored for discovery.
pub const AVATAR_URL_KEY: &str = "avatar_url";
pub const RULES_KEY: &str = "rules";
pub const LINK_ALLOWLIST_KEY: &str = "link_allowlist";

/// Trending: each message adds 1 to a group's activity, halving every this many hours...
const TRENDING_HALF_LIFE_HOURS: f64 = 6.0;
/// ...plus this much per distinct member who posted within the window below.
const TRENDING_ACTIVE_MEMBER_WEIGHT: f64 = 3.0;
const TRENDING_ACTIVE_MEMBER_WINDOW_HOURS: i64 = 24;
/// Messages read back at startup to rebuild activity.
const TRENDING_SEED_LIMIT: i64 = 50_000;

#[derive(Debug, Clone, Default)]
struct GroupActivity {
    score: f64,
    scored_at: Option<DateTime<Utc>>,
    posters: HashMap<String, DateTime<Utc>>,
}

impl GroupActivity {
    fn decayed(&self, now: DateTime<Utc>) -> f64 {
        let Some(at) = self.scored_at else { return 0.0 };
        let hours = (now - at).num_milliseconds().max(0) as f64 / 3_600_000.0;
        self.score * 0.5f64.powf(hours / TRENDING_HALF_LIFE_HOURS)
    }

    fn record(&mut self, sender: &str, at: DateTime<Utc>) {
        let reference = self.scored_at.map_or(at, |prev| prev.max(at));
        self.score = self.decayed(reference) + 0.5f64.powf(
            (reference - at).num_milliseconds().max(0) as f64 / 3_600_000.0 / TRENDING_HALF_LIFE_HOURS,
        );
        self.scored_at = Some(reference);
        let seen = self.posters.entry(sender.to_ascii_lowercase()).or_insert(at);
        *seen = (*seen).max(at);
        let cutoff = reference - chrono::Duration::hours(TRENDING_ACTIVE_MEMBER_WINDOW_HOURS);
        self.posters.retain(|_, last| *last > cutoff);
    }

    fn trending_score(&self, now: DateTime<Utc>) -> f64 {
        let cutoff = now - chrono::Duration::hours(TRENDING_ACTIVE_MEMBER_WINDOW_HOURS);
        let active = self.posters.values().filter(|at| **at > cutoff).count() as f64;
        self.decayed(now) + TRENDING_ACTIVE_MEMBER_WEIGHT * active
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoverySort {
    /// Recent message activity and members posting lately; newest message breaks ties.
    Trending,
    Members,
    New,
}

impl DiscoverySort {
    pub fn parse(value: Option<&str>) -> Option<Self> {
        match value.unwrap_or("trending") {
            "trending" => Some(Self::Trending),
            "members" => Some(Self::Members),
            "new" => Some(Self::New),
            _ => None,
        }
    }
}

pub struct PublicGroupRegistry {
    store: Arc<dyn PublicGroupStore>,
    groups: RwLock<HashMap<String, PublicGroup>>,
    activity: RwLock<HashMap<String, GroupActivity>>,
}

impl PublicGroupRegistry {
    pub fn new(store: Arc<dyn PublicGroupStore>) -> Self {
        Self {
            store,
            groups: RwLock::new(HashMap::new()),
            activity: RwLock::new(HashMap::new()),
        }
    }

    pub fn store(&self) -> &Arc<dyn PublicGroupStore> {
        &self.store
    }

    pub async fn load(&self) -> StorageResult<()> {
        let rows = self.store.load_groups().await?;
        let mut groups = self.groups.write().expect("public group registry poisoned");
        for row in rows {
            groups.insert(row.group_id.to_ascii_lowercase(), row);
        }
        drop(groups);
        let since = Utc::now() - chrono::Duration::hours(TRENDING_ACTIVE_MEMBER_WINDOW_HOURS);
        match self.store.recent_activity(since, TRENDING_SEED_LIMIT).await {
            Ok(recent) => {
                let mut activity = self.activity.write().expect("public group activity poisoned");
                for (group_id, sender, at) in recent {
                    activity
                        .entry(group_id.to_ascii_lowercase())
                        .or_default()
                        .record(&sender, at);
                }
            }
            Err(e) => warn!("public group activity seed failed: {e}"),
        }
        Ok(())
    }

    pub fn is_public(&self, group_id: &str) -> bool {
        self.groups
            .read()
            .expect("public group registry poisoned")
            .contains_key(&group_id.to_ascii_lowercase())
    }

    pub fn get(&self, group_id: &str) -> Option<PublicGroup> {
        self.groups
            .read()
            .expect("public group registry poisoned")
            .get(&group_id.to_ascii_lowercase())
            .cloned()
    }

    pub fn by_handle(&self, handle: &str) -> Option<PublicGroup> {
        let handle = handle.trim().trim_start_matches('@').to_ascii_lowercase();
        self.groups
            .read()
            .expect("public group registry poisoned")
            .values()
            .find(|g| g.handle.as_deref() == Some(handle.as_str()))
            .cloned()
    }

    /// Visible groups matching `query` (name or handle, case-insensitive), sorted, from
    /// `offset`. Returns the page and the next offset.
    pub fn list(
        &self,
        query: Option<&str>,
        sort: DiscoverySort,
        offset: usize,
        limit: usize,
    ) -> (Vec<PublicGroup>, Option<usize>) {
        let query = query
            .map(|q| q.trim().trim_start_matches('@').to_ascii_lowercase())
            .filter(|q| !q.is_empty());
        let mut rows: Vec<PublicGroup> = self
            .groups
            .read()
            .expect("public group registry poisoned")
            .values()
            .filter(|g| !g.hidden && !g.is_taken_down())
            .filter(|g| {
                query.as_deref().is_none_or(|q| {
                    g.name.to_ascii_lowercase().contains(q)
                        || g.handle.as_deref().is_some_and(|h| h.contains(q))
                })
            })
            .cloned()
            .collect();
        match sort {
            DiscoverySort::Trending => {
                let now = Utc::now();
                let activity = self.activity.read().expect("public group activity poisoned");
                let score = |g: &PublicGroup| {
                    activity
                        .get(&g.group_id.to_ascii_lowercase())
                        .map_or(0.0, |a| a.trending_score(now))
                };
                rows.sort_by(|a, b| {
                    score(b)
                        .total_cmp(&score(a))
                        .then(b.last_message_at.cmp(&a.last_message_at))
                        .then(b.member_count.cmp(&a.member_count))
                })
            }
            DiscoverySort::Members => rows.sort_by(|a, b| {
                b.member_count
                    .cmp(&a.member_count)
                    .then(b.created_at.cmp(&a.created_at))
            }),
            DiscoverySort::New => rows.sort_by(|a, b| b.created_at.cmp(&a.created_at)),
        }
        let total = rows.len();
        let page: Vec<PublicGroup> = rows.into_iter().skip(offset).take(limit).collect();
        let next = (offset + page.len() < total).then_some(offset + page.len());
        (page, next)
    }

    pub fn group_ids(&self) -> Vec<String> {
        self.groups
            .read()
            .expect("public group registry poisoned")
            .values()
            .map(|g| g.group_id.clone())
            .collect()
    }

    /// Visible groups any of `connections` belongs to, most connections first (then trending),
    /// leaving out groups `viewer` is already in. Each comes with its connection count.
    pub fn suggested(
        &self,
        viewer: Option<&str>,
        connections: &[String],
        groups_for_member: impl Fn(&str) -> Vec<String>,
        limit: usize,
    ) -> Vec<(PublicGroup, usize)> {
        let joined: HashSet<String> = viewer
            .map(|v| groups_for_member(v).into_iter().map(|g| g.to_ascii_lowercase()).collect())
            .unwrap_or_default();
        let mut mutuals: HashMap<String, usize> = HashMap::new();
        let mut seen = HashSet::new();
        for connection in connections {
            let connection = connection.to_ascii_lowercase();
            if !seen.insert(connection.clone()) || viewer.is_some_and(|v| v.eq_ignore_ascii_case(&connection)) {
                continue;
            }
            for group_id in groups_for_member(&connection) {
                *mutuals.entry(group_id.to_ascii_lowercase()).or_default() += 1;
            }
        }
        let now = Utc::now();
        let activity = self.activity.read().expect("public group activity poisoned");
        let groups = self.groups.read().expect("public group registry poisoned");
        let mut rows: Vec<(PublicGroup, usize, f64)> = mutuals
            .into_iter()
            .filter(|(id, _)| !joined.contains(id))
            .filter_map(|(id, count)| {
                let group = groups.get(&id)?;
                (!group.hidden && !group.is_taken_down()).then(|| {
                    let score = activity.get(&id).map_or(0.0, |a| a.trending_score(now));
                    (group.clone(), count, score)
                })
            })
            .collect();
        rows.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then(b.2.total_cmp(&a.2))
                .then(b.0.member_count.cmp(&a.0.member_count))
        });
        rows.into_iter().take(limit).map(|(g, count, _)| (g, count)).collect()
    }

    /// Records a stored message so discovery ordering stays current without a reload.
    pub fn note_message(&self, group_id: &str, seq: i64, at: DateTime<Utc>, sender: &str) {
        self.activity
            .write()
            .expect("public group activity poisoned")
            .entry(group_id.to_ascii_lowercase())
            .or_default()
            .record(sender, at);
        let mut groups = self.groups.write().expect("public group registry poisoned");
        if let Some(group) = groups.get_mut(&group_id.to_ascii_lowercase()) {
            group.last_order = group.last_order.max(seq);
            group.last_message_at = Some(at);
        }
    }

    /// Hides a group from discovery and reads, or shows it again (report review). Returns
    /// whether the group exists.
    pub async fn set_hidden(&self, group_id: &str, hidden: bool) -> bool {
        let updated = {
            let mut groups = self.groups.write().expect("public group registry poisoned");
            let Some(group) = groups.get_mut(&group_id.to_ascii_lowercase()) else {
                return false;
            };
            if group.hidden == hidden {
                return true;
            }
            group.hidden = hidden;
            group.clone()
        };
        if let Err(e) = self.store.upsert_group(&updated).await {
            warn!("public group {} persist failed: {e}", updated.group_id);
        }
        true
    }

    /// Takes a group down or restores it. Returns false for an unknown group.
    pub async fn set_taken_down(&self, group_id: &str, taken_down: bool) -> bool {
        let updated = {
            let mut groups = self.groups.write().expect("public group registry poisoned");
            let Some(group) = groups.get_mut(&group_id.to_ascii_lowercase()) else {
                return false;
            };
            if group.is_taken_down() == taken_down {
                return true;
            }
            group.taken_down_at = taken_down.then(Utc::now);
            group.clone()
        };
        if let Err(e) = self.store.upsert_group(&updated).await {
            warn!("public group {} persist failed: {e}", updated.group_id);
        }
        true
    }

    /// Applies a chain event. Events for groups that aren't public (handles, names, admin
    /// grants on private groups) are ignored. `member_count` is called for bans, which don't
    /// carry a count. Joins, leaves and bans also write a membership line keyed by
    /// `event_key` (`{tx_digest}:{event_index}`), returned when newly stored.
    pub async fn apply(
        &self,
        event: &PublicGroupChainEvent,
        event_key: &str,
        system_objects: &HashSet<String>,
        member_count: impl FnOnce() -> i64,
        now: DateTime<Utc>,
    ) -> Option<PublicMessage> {
        let updated = {
            let mut groups = self.groups.write().expect("public group registry poisoned");
            let key = event.group_id().to_ascii_lowercase();
            if let PublicGroupChainEvent::Created {
                group_id,
                creator,
                name,
                uuid,
            } = event
            {
                groups.entry(key.clone()).or_insert_with(|| {
                    PublicGroup::new(group_id.clone(), uuid.clone(), creator.clone(), name.clone(), now)
                });
            }
            let Some(group) = groups.get_mut(&key) else {
                return None;
            };
            if !apply_to_group(group, event, system_objects, member_count) {
                return None;
            }
            group.clone()
        };
        if let Err(e) = self.store.upsert_group(&updated).await {
            warn!("public group {} persist failed: {e}", updated.group_id);
        }
        let joins = match event {
            PublicGroupChainEvent::Created { creator, .. } => Some((creator, true)),
            PublicGroupChainEvent::Joined { member, .. } => Some((member, true)),
            PublicGroupChainEvent::Left { member, .. } | PublicGroupChainEvent::Banned { member, .. } => {
                Some((member, false))
            }
            _ => None,
        };
        if let Some((member, joined)) = joins {
            let result = if joined {
                self.store.record_member_joined(&updated.group_id, member, now).await
            } else {
                self.store.remove_member_joined(&updated.group_id, member).await
            };
            if let Err(e) = result {
                warn!("public group {} join time for {member} failed: {e}", updated.group_id);
            }
        }
        let line = match event {
            PublicGroupChainEvent::Joined { member, .. } => Some((member, PUBLIC_KIND_MEMBER_JOINED)),
            PublicGroupChainEvent::Left { member, .. } => Some((member, PUBLIC_KIND_MEMBER_LEFT)),
            PublicGroupChainEvent::Banned { member, .. } => Some((member, PUBLIC_KIND_MEMBER_REMOVED)),
            _ => None,
        };
        let (member, kind) = line?;
        if system_objects.contains(&member.to_ascii_lowercase()) {
            return None;
        }
        let message = PublicMessage::system(&updated.group_id, member, kind, event_key, now);
        match self.store.insert_system_message(message).await {
            Ok(inserted) if inserted.created => {
                self.note_order(&updated.group_id, inserted.message.seq);
                Some(inserted.message)
            }
            Ok(_) => None,
            Err(e) => {
                warn!("public group {} {kind} line for {member} failed: {e}", updated.group_id);
                None
            }
        }
    }

    /// Advances the cached `last_order` past a membership line (no activity, no `last_message_at`).
    fn note_order(&self, group_id: &str, seq: i64) {
        let mut groups = self.groups.write().expect("public group registry poisoned");
        if let Some(group) = groups.get_mut(&group_id.to_ascii_lowercase()) {
            group.last_order = group.last_order.max(seq);
        }
    }

    #[cfg(test)]
    pub fn insert_for_tests(&self, group: PublicGroup) {
        self.groups
            .write()
            .expect("public group registry poisoned")
            .insert(group.group_id.to_ascii_lowercase(), group);
    }
}

/// Returns whether anything changed.
fn apply_to_group(
    group: &mut PublicGroup,
    event: &PublicGroupChainEvent,
    system_objects: &HashSet<String>,
    member_count: impl FnOnce() -> i64,
) -> bool {
    match event {
        PublicGroupChainEvent::Created { .. } => {
            group.member_count = group.member_count.max(1);
            true
        }
        PublicGroupChainEvent::Joined { member_count, .. }
        | PublicGroupChainEvent::Left { member_count, .. } => {
            group.member_count = i64::try_from(*member_count).unwrap_or(i64::MAX);
            true
        }
        PublicGroupChainEvent::Banned { member, .. } => {
            remove_staff(group, member);
            group.moderators.retain(|m| !m.eq_ignore_ascii_case(member));
            group.member_count = member_count();
            true
        }
        PublicGroupChainEvent::ModeratorUpdated {
            member,
            is_moderator,
            ..
        } => {
            let wallet = member.to_ascii_lowercase();
            if *is_moderator {
                if !group.is_staff(&wallet) {
                    add_staff(group, &wallet);
                    group.moderators.push(wallet);
                }
            } else if group.is_moderator(&wallet) {
                group.moderators.retain(|m| *m != wallet);
                remove_staff(group, &wallet);
            }
            true
        }
        PublicGroupChainEvent::ConfigUpdated {
            join_mode,
            slow_mode_secs,
            posting_mode,
            member_cap,
            ..
        } => {
            group.join_mode = i16::from(*join_mode);
            group.slow_mode_secs = i32::try_from(*slow_mode_secs).unwrap_or(i32::MAX);
            group.posting_mode = i16::from(*posting_mode);
            group.member_cap = i64::try_from(*member_cap).unwrap_or(i64::MAX);
            true
        }
        PublicGroupChainEvent::HandleSet { handle, .. } => {
            group.handle = Some(handle.to_ascii_lowercase());
            true
        }
        PublicGroupChainEvent::HandleCleared { .. } => {
            group.handle = None;
            true
        }
        PublicGroupChainEvent::NameUpdated { name, .. } => {
            group.name = name.clone();
            true
        }
        PublicGroupChainEvent::DataUpdated { key, value, .. } => match key.as_str() {
            AVATAR_URL_KEY => {
                group.avatar_url = value.clone();
                true
            }
            RULES_KEY => {
                group.rules = value.clone();
                true
            }
            LINK_ALLOWLIST_KEY => {
                group.link_allowlist = value
                    .as_deref()
                    .map(parse_link_allowlist)
                    .unwrap_or_default();
                true
            }
            _ => false,
        },
        PublicGroupChainEvent::AdminGranted { member, .. } => {
            if system_objects.contains(&member.to_ascii_lowercase()) {
                return false;
            }
            add_staff(group, member);
            // An admin grant outranks moderation.
            group.moderators.retain(|m| !m.eq_ignore_ascii_case(member));
            true
        }
        PublicGroupChainEvent::AdminRevoked { member, .. } => {
            remove_staff(group, member);
            true
        }
    }
}

/// `example.com, www.Other.org` → `["example.com", "other.org"]`.
pub fn parse_link_allowlist(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|d| d.trim().to_ascii_lowercase().trim_start_matches("www.").to_string())
        .filter(|d| !d.is_empty())
        .collect()
}

fn add_staff(group: &mut PublicGroup, member: &str) {
    if !group.is_staff(member) {
        group.staff.push(member.to_ascii_lowercase());
    }
}

/// The creator stays staff: they hold `PermissionsAdmin`, which can't be removed by a
/// moderator change.
fn remove_staff(group: &mut PublicGroup, member: &str) {
    if group.creator.eq_ignore_ascii_case(member) {
        return;
    }
    group.staff.retain(|s| !s.eq_ignore_ascii_case(member));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::InMemoryPublicGroupStore;

    fn registry() -> PublicGroupRegistry {
        PublicGroupRegistry::new(Arc::new(InMemoryPublicGroupStore::new()))
    }

    fn created(group: &str, creator: &str, name: &str) -> PublicGroupChainEvent {
        PublicGroupChainEvent::Created {
            group_id: group.into(),
            creator: creator.into(),
            name: name.into(),
            uuid: "u".into(),
        }
    }

    #[tokio::test]
    async fn create_then_settings_handle_and_metadata() {
        let r = registry();
        let none = HashSet::new();
        r.apply(&created("0xG", "0xalice", "Room"), "tx:0", &none, || 0, Utc::now()).await;
        assert!(r.is_public("0xg"));
        r.apply(
            &PublicGroupChainEvent::ConfigUpdated {
                group_id: "0xg".into(),
                join_mode: 2,
                slow_mode_secs: 30,
                posting_mode: 1,
                member_cap: 10,
            },
            "tx:0", &none,
            || 0,
            Utc::now(),
        )
        .await;
        r.apply(
            &PublicGroupChainEvent::HandleSet { group_id: "0xg".into(), handle: "Rust".into() },
            "tx:0", &none,
            || 0,
            Utc::now(),
        )
        .await;
        r.apply(
            &PublicGroupChainEvent::DataUpdated {
                group_id: "0xg".into(),
                key: RULES_KEY.into(),
                value: Some("be kind".into()),
            },
            "tx:0", &none,
            || 0,
            Utc::now(),
        )
        .await;
        let g = r.by_handle("@rust").unwrap();
        assert_eq!(g.slow_mode_secs, 30);
        assert_eq!(g.posting_mode, 1);
        assert_eq!(g.rules.as_deref(), Some("be kind"));

        // Persisted too.
        let reloaded = registry_with_store(r.store().clone()).await;
        assert_eq!(reloaded.get("0xg").unwrap().handle.as_deref(), Some("rust"));
    }

    async fn registry_with_store(store: Arc<dyn PublicGroupStore>) -> PublicGroupRegistry {
        let r = PublicGroupRegistry::new(store);
        r.load().await.unwrap();
        r
    }

    #[tokio::test]
    async fn records_and_clears_member_join_times() {
        let store: Arc<dyn PublicGroupStore> = Arc::new(InMemoryPublicGroupStore::new());
        let r = registry_with_store(Arc::clone(&store)).await;
        let none = HashSet::new();
        let t0 = Utc::now();
        r.apply(&created("0xg", "0xalice", "Room"), "tx:0", &none, || 0, t0).await;
        let t1 = t0 + chrono::Duration::minutes(5);
        let joined = PublicGroupChainEvent::Joined {
            group_id: "0xg".into(),
            member: "0xBob".into(),
            member_count: 2,
        };
        r.apply(&joined, "tx:0", &none, || 0, t1).await;
        let wanted = vec!["0xalice".to_string(), "0xbob".to_string(), "0xcarol".to_string()];
        let times = store.member_joined_at("0xg", &wanted).await.unwrap();
        assert_eq!(times.get("0xalice"), Some(&t0));
        assert_eq!(times.get("0xbob"), Some(&t1));
        assert!(!times.contains_key("0xcarol"));
        let left = PublicGroupChainEvent::Left {
            group_id: "0xg".into(),
            member: "0xbob".into(),
            member_count: 1,
        };
        r.apply(&left, "tx:0", &none, || 0, t1).await;
        let times = store.member_joined_at("0xg", &wanted).await.unwrap();
        assert!(!times.contains_key("0xbob"));
    }

    #[tokio::test]
    async fn membership_changes_write_idempotent_lines_that_never_count_as_unread() {
        let store: Arc<dyn PublicGroupStore> = Arc::new(InMemoryPublicGroupStore::new());
        let r = registry_with_store(Arc::clone(&store)).await;
        let none = HashSet::new();
        let t0 = Utc::now();
        assert!(r.apply(&created("0xg", "0xalice", "Room"), "tx:0", &none, || 0, t0).await.is_none());
        let joined = PublicGroupChainEvent::Joined {
            group_id: "0xg".into(),
            member: "0xBob".into(),
            member_count: 2,
        };
        let line = r.apply(&joined, "tx:1", &none, || 0, t0).await.expect("join line");
        assert_eq!(line.kind, "member_joined");
        assert_eq!(line.sender, "0xbob");
        assert_eq!(line.seq, 1);
        assert!(line.is_system());
        assert!(r.apply(&joined, "tx:1", &none, || 0, t0).await.is_none(), "replay is idempotent");
        let left = PublicGroupChainEvent::Left {
            group_id: "0xg".into(),
            member: "0xbob".into(),
            member_count: 1,
        };
        let line = r.apply(&left, "tx:2", &none, || 0, t0).await.expect("leave line");
        assert_eq!(line.kind, "member_left");
        assert_eq!(line.seq, 2);
        let group = r.get("0xg").unwrap();
        assert_eq!(group.last_order, 2);
        assert!(group.last_message_at.is_none(), "lines don't count as activity");
        let page = store.list_messages("0xg", None, None, 10).await.unwrap();
        assert_eq!(page.len(), 2);
        assert_eq!(store.count_unread_after("0xg", "0xalice", 0, 100, &[]).await.unwrap(), 0);
    }

    #[test]
    fn trending_weighs_recent_activity_and_active_members() {
        let r = registry();
        let now = Utc::now();
        for id in ["0xbusy", "0xquiet", "0xstale"] {
            r.insert_for_tests(PublicGroup::new(id.into(), "u".into(), "0xa".into(), id.into(), now));
        }
        for (i, sender) in ["0x1", "0x2", "0x3"].iter().enumerate() {
            r.note_message("0xbusy", i as i64 + 1, now - chrono::Duration::minutes(30), sender);
        }
        r.note_message("0xstale", 1, now - chrono::Duration::hours(40), "0x1");
        r.note_message("0xquiet", 1, now - chrono::Duration::minutes(5), "0x9");
        let (page, _) = r.list(None, DiscoverySort::Trending, 0, 10);
        let order: Vec<&str> = page.iter().map(|g| g.group_id.as_str()).collect();
        assert_eq!(order, vec!["0xbusy", "0xquiet", "0xstale"]);
    }

    #[test]
    fn suggestions_rank_by_connections_and_skip_joined_groups() {
        let r = registry();
        let now = Utc::now();
        for id in ["0xa", "0xb", "0xc", "0xhidden"] {
            let mut g = PublicGroup::new(id.into(), "u".into(), "0xz".into(), id.into(), now);
            g.hidden = id == "0xhidden";
            r.insert_for_tests(g);
        }
        let member_of = |wallet: &str| -> Vec<String> {
            match wallet {
                "0xf1" => vec!["0xa".into(), "0xb".into(), "0xhidden".into()],
                "0xf2" => vec!["0xb".into()],
                "0xme" => vec!["0xc".into()],
                "0xf3" => vec!["0xc".into()],
                _ => vec![],
            }
        };
        let connections: Vec<String> = ["0xf1", "0xf2", "0xf3", "0xF1"].iter().map(|s| s.to_string()).collect();
        let found = r.suggested(Some("0xme"), &connections, member_of, 10);
        let ranked: Vec<(&str, usize)> = found.iter().map(|(g, n)| (g.group_id.as_str(), *n)).collect();
        assert_eq!(ranked, vec![("0xb", 2), ("0xa", 1)]);
    }

    #[tokio::test]
    async fn private_group_events_are_ignored() {
        let r = registry();
        r.apply(
            &PublicGroupChainEvent::NameUpdated { group_id: "0xp".into(), name: "secret".into() },
            "tx:0", &HashSet::new(),
            || 0,
            Utc::now(),
        )
        .await;
        assert!(!r.is_public("0xp"));
    }

    #[tokio::test]
    async fn staff_tracks_moderators_admins_and_bans() {
        let r = registry();
        let system: HashSet<String> = ["0xleaver".to_string()].into();
        r.apply(&created("0xg", "0xalice", "Room"), "tx:0", &system, || 0, Utc::now()).await;
        for event in [
            PublicGroupChainEvent::AdminGranted { group_id: "0xg".into(), member: "0xleaver".into() },
            PublicGroupChainEvent::ModeratorUpdated { group_id: "0xg".into(), member: "0xbob".into(), is_moderator: true },
            PublicGroupChainEvent::AdminGranted { group_id: "0xg".into(), member: "0xcarol".into() },
        ] {
            r.apply(&event, "tx:0", &system, || 0, Utc::now()).await;
        }
        let g = r.get("0xg").unwrap();
        assert!(g.is_staff("0xalice") && g.is_staff("0xbob") && g.is_staff("0xcarol"));
        assert!(!g.is_staff("0xleaver"));
        assert!(g.is_moderator("0xbob") && !g.is_admin("0xbob"));
        assert!(g.is_admin("0xcarol") && g.is_admin("0xalice"));

        r.apply(
            &PublicGroupChainEvent::Banned { group_id: "0xg".into(), member: "0xbob".into() },
            "tx:0", &system,
            || 7,
            Utc::now(),
        )
        .await;
        r.apply(
            &PublicGroupChainEvent::ModeratorUpdated { group_id: "0xg".into(), member: "0xalice".into(), is_moderator: false },
            "tx:0", &system,
            || 0,
            Utc::now(),
        )
        .await;
        let g = r.get("0xg").unwrap();
        assert!(!g.is_staff("0xbob"));
        assert!(g.is_staff("0xalice"));
        assert!(!g.is_moderator("0xbob"), "a ban ends moderation");
        assert!(g.is_admin("0xalice"), "the creator stays an admin");
        assert_eq!(g.member_count, 7);
    }

    #[tokio::test]
    async fn discovery_filters_sorts_and_pages() {
        let r = registry();
        let now = Utc::now();
        for (id, name, members) in [("0x1", "Rust fans", 5), ("0x2", "Go fans", 50), ("0x3", "Rustaceans", 9)] {
            let mut g = PublicGroup::new(id.into(), "u".into(), "0xa".into(), name.into(), now);
            g.member_count = members;
            r.insert_for_tests(g);
        }
        let mut hidden = PublicGroup::new("0x4".into(), "u".into(), "0xa".into(), "Rust spam".into(), now);
        hidden.hidden = true;
        r.insert_for_tests(hidden);

        let (page, next) = r.list(Some("rust"), DiscoverySort::Members, 0, 1);
        assert_eq!(page[0].group_id, "0x3");
        assert_eq!(next, Some(1));
        let (page, next) = r.list(Some("rust"), DiscoverySort::Members, 1, 1);
        assert_eq!(page[0].group_id, "0x1");
        assert_eq!(next, None);

        r.note_message("0x1", 3, now, "0xa");
        let (page, _) = r.list(None, DiscoverySort::Trending, 0, 10);
        assert_eq!(page[0].group_id, "0x1");
    }
}
