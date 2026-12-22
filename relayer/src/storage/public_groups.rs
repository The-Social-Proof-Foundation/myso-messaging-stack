//! Storage for public groups and their plain-text messages.
//!
//! Group rows mirror chain events; messages get a per-group `seq` assigned at insert. Signatures
//! live in their own table and are only read by the signature endpoint.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgPoolOptions;
use sqlx::types::Json;
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::MembershipStoreType;
use crate::models::public_group::{PUBLIC_SYSTEM_KINDS, REACTORS_SHOWN, REPORT_OPEN};
use crate::models::{
    media_pieces, PublicAttachment, PublicMediaKind, PublicReactionSummary, PublicGroup, PublicMessage, PublicMessageSignature, PublicRemoval,
    PublicReport, PublicRestriction,
};
use crate::services::realtime::{
    PublicMessageNotifyEvent, MESSAGE_EVENTS_CHANNEL, PUBLIC_MESSAGE_CREATED_EVENT_TYPE,
    PUBLIC_MESSAGE_DELETED_EVENT_TYPE, PUBLIC_MESSAGE_REACTED_EVENT_TYPE,
    PUBLIC_MESSAGE_RESTORED_EVENT_TYPE,
};

use super::adapter::{StorageError, StorageResult};

/// Result of an insert: an existing row is returned when `(group, sender, nonce)` repeats.
#[derive(Debug, Clone)]
pub struct PublicInsert {
    pub message: PublicMessage,
    pub created: bool,
}

#[async_trait]
pub trait PublicGroupStore: Send + Sync {
    async fn load_groups(&self) -> StorageResult<Vec<PublicGroup>>;

    /// `(group_id, sender, created_at)` of visible messages since `since`, oldest first, up to
    /// `limit` rows: seeds discovery's activity ranking after a restart.
    async fn recent_activity(
        &self,
        since: DateTime<Utc>,
        limit: i64,
    ) -> StorageResult<Vec<(String, String, DateTime<Utc>)>>;

    /// Inserts or replaces a group's chain-mirrored fields. `last_order`, `last_message_at` and
    /// `created_at` of an existing row are kept.
    async fn upsert_group(&self, group: &PublicGroup) -> StorageResult<()>;

    async fn insert_attachment(&self, attachment: PublicAttachment) -> StorageResult<()>;

    async fn get_attachment(&self, id: Uuid) -> StorageResult<Option<PublicAttachment>>;

    /// Assigns the next `seq` in the group and stores the message, its signer key and signature,
    /// and links the message's attachments to it.
    async fn insert_message(
        &self,
        message: PublicMessage,
        signature: PublicMessageSignature,
    ) -> StorageResult<PublicInsert>;

    /// Stores a membership line (`PublicMessage::system`): assigns the next `seq` without
    /// touching `last_message_at`, so it never reorders discovery or the inbox. Idempotent on
    /// `(group, sender, nonce)`.
    async fn insert_system_message(&self, message: PublicMessage) -> StorageResult<PublicInsert>;

    async fn get_message(&self, id: Uuid) -> StorageResult<Option<PublicMessage>>;

    /// Messages in ascending `seq`: the newest page by default, older with `before_seq`,
    /// newer with `after_seq`.
    async fn list_messages(
        &self,
        group_id: &str,
        before_seq: Option<i64>,
        after_seq: Option<i64>,
        limit: i64,
    ) -> StorageResult<Vec<PublicMessage>>;

    async fn get_signature(&self, message_id: Uuid) -> StorageResult<Option<PublicMessageSignature>>;

    /// Visible (not deleted or hidden) messages carrying media of `kinds` (all when empty),
    /// newest first, older than `before_seq`.
    async fn list_media_messages(
        &self,
        group_id: &str,
        kinds: &[PublicMediaKind],
        before_seq: Option<i64>,
        limit: i64,
    ) -> StorageResult<Vec<PublicMessage>>;

    /// Visible messages after `after_seq`, from someone else, that mention `wallet` or reply to
    /// one of its messages; counts up to `cap`.
    async fn count_addressed_after(
        &self,
        group_id: &str,
        wallet: &str,
        after_seq: i64,
        cap: i64,
        exclude_senders: &[String],
    ) -> StorageResult<i64>;

    /// Visible messages after `after_seq` from someone else, membership lines excluded; counts
    /// up to `cap`.
    async fn count_unread_after(
        &self,
        group_id: &str,
        wallet: &str,
        after_seq: i64,
        cap: i64,
        exclude_senders: &[String],
    ) -> StorageResult<i64>;

    /// Soft-deletes a message. Returns the updated row, or `None` if it doesn't exist.
    async fn delete_message(&self, message_id: Uuid, by: &str) -> StorageResult<Option<PublicMessage>>;

    async fn set_message_hidden(
        &self,
        message_id: Uuid,
        hidden: bool,
    ) -> StorageResult<Option<PublicMessage>>;

    /// Stores a report. Returns false when this reporter already has a report on the target.
    async fn insert_report(&self, report: PublicReport) -> StorageResult<bool>;

    /// Distinct reporters with an open report on the message.
    async fn count_open_message_reporters(&self, message_id: Uuid) -> StorageResult<i64>;

    /// Open reports on the group or any of its messages, and their distinct reporters.
    async fn count_open_group_reports(&self, group_id: &str) -> StorageResult<(i64, i64)>;

    /// Oldest first.
    async fn list_reports(&self, status: &str, limit: i64) -> StorageResult<Vec<PublicReport>>;

    /// Closes every open report on a target (`message_id` none = the group itself) with
    /// `status`. Returns how many were closed.
    async fn resolve_reports(
        &self,
        group_id: &str,
        message_id: Option<Uuid>,
        status: &str,
    ) -> StorageResult<u64>;

    async fn get_restriction(&self, wallet: &str) -> StorageResult<Option<PublicRestriction>>;

    /// Stores or replaces the wallet's restriction.
    async fn set_restriction(&self, restriction: PublicRestriction) -> StorageResult<()>;

    /// Returns false when the wallet had no restriction.
    async fn clear_restriction(&self, wallet: &str) -> StorageResult<bool>;

    /// Records an automatic removal once per message.
    async fn record_removal(&self, removal: PublicRemoval) -> StorageResult<()>;

    /// Drops a removal that was undone before its digest went out.
    async fn forget_removal(&self, message_id: Uuid) -> StorageResult<()>;

    /// Marks every removal not yet in a digest as sent and returns them, oldest first.
    async fn take_undigested_removals(&self) -> StorageResult<Vec<PublicRemoval>>;

    /// Records when `member` joined (chain time); a rejoin replaces the earlier time.
    async fn record_member_joined(
        &self,
        group_id: &str,
        member: &str,
        at: DateTime<Utc>,
    ) -> StorageResult<()>;

    async fn remove_member_joined(&self, group_id: &str, member: &str) -> StorageResult<()>;

    /// Join times for the given members (lowercased keys); members without one are absent.
    async fn member_joined_at(
        &self,
        group_id: &str,
        members: &[String],
    ) -> StorageResult<HashMap<String, DateTime<Utc>>>;

    /// Adds or removes one reaction; false when it was already that way.
    async fn set_reaction(
        &self,
        message: &PublicMessage,
        reactor: &str,
        emoji: &str,
        add: bool,
    ) -> StorageResult<bool>;

    /// Different emojis `reactor` has on the message.
    async fn count_reactions_by(&self, message_id: Uuid, reactor: &str) -> StorageResult<i64>;

    /// Reactions per message, emojis in the order first used. `viewer` is listed first in each
    /// emoji's reactors when they reacted with it.
    async fn reaction_summaries(
        &self,
        message_ids: &[Uuid],
        viewer: Option<&str>,
        exclude_reactors: &[String],
    ) -> StorageResult<HashMap<Uuid, Vec<PublicReactionSummary>>>;
}

// === In-memory ===

#[derive(Default)]
struct MemoryState {
    groups: HashMap<String, PublicGroup>,
    messages: HashMap<Uuid, PublicMessage>,
    by_group: HashMap<String, Vec<Uuid>>,
    by_nonce: HashMap<(String, String, String), Uuid>,
    signatures: HashMap<Uuid, PublicMessageSignature>,
    reports: Vec<PublicReport>,
    attachments: HashMap<Uuid, PublicAttachment>,
    restrictions: HashMap<String, PublicRestriction>,
    removals: Vec<(PublicRemoval, bool)>,
    member_joins: HashMap<(String, String), DateTime<Utc>>,
    /// Per message: (reactor, emoji, when), oldest first.
    reactions: HashMap<Uuid, Vec<(String, String, DateTime<Utc>)>>,
}

/// In-memory store for local dev and tests (paired with `MEMBERSHIP_STORE_TYPE=memory`).
#[derive(Default)]
pub struct InMemoryPublicGroupStore {
    state: RwLock<MemoryState>,
}

impl InMemoryPublicGroupStore {
    pub fn new() -> Self {
        Self::default()
    }
}

fn poisoned<E: std::fmt::Display>(e: E) -> StorageError {
    StorageError::OperationFailed(format!("InMemoryPublicGroupStore lock poisoned: {e}"))
}

#[async_trait]
impl PublicGroupStore for InMemoryPublicGroupStore {
    async fn load_groups(&self) -> StorageResult<Vec<PublicGroup>> {
        let state = self.state.read().map_err(poisoned)?;
        Ok(state.groups.values().cloned().collect())
    }

    async fn recent_activity(
        &self,
        since: DateTime<Utc>,
        limit: i64,
    ) -> StorageResult<Vec<(String, String, DateTime<Utc>)>> {
        let state = self.state.read().map_err(poisoned)?;
        let mut rows: Vec<(String, String, DateTime<Utc>)> = state
            .messages
            .values()
            .filter(|m| m.created_at > since && m.deleted_at.is_none() && m.hidden_at.is_none())
            .filter(|m| !m.is_system())
            .map(|m| (m.group_id.clone(), m.sender.clone(), m.created_at))
            .collect();
        rows.sort_by_key(|r| r.2);
        rows.truncate(limit.max(0) as usize);
        Ok(rows)
    }

    async fn upsert_group(&self, group: &PublicGroup) -> StorageResult<()> {
        let mut state = self.state.write().map_err(poisoned)?;
        let mut row = group.clone();
        if let Some(existing) = state.groups.get(&group.group_id) {
            row.last_order = existing.last_order;
            row.last_message_at = existing.last_message_at;
            row.created_at = existing.created_at;
        }
        state.groups.insert(group.group_id.clone(), row);
        Ok(())
    }

    async fn insert_attachment(&self, attachment: PublicAttachment) -> StorageResult<()> {
        let mut state = self.state.write().map_err(poisoned)?;
        state.attachments.insert(attachment.id, attachment);
        Ok(())
    }

    async fn get_attachment(&self, id: Uuid) -> StorageResult<Option<PublicAttachment>> {
        let state = self.state.read().map_err(poisoned)?;
        Ok(state.attachments.get(&id).cloned())
    }

    async fn insert_message(
        &self,
        mut message: PublicMessage,
        signature: PublicMessageSignature,
    ) -> StorageResult<PublicInsert> {
        let mut state = self.state.write().map_err(poisoned)?;
        let nonce_key = (
            message.group_id.clone(),
            message.sender.clone(),
            message.nonce.clone(),
        );
        if let Some(existing) = state.by_nonce.get(&nonce_key) {
            let existing = state.messages[existing].clone();
            return Ok(PublicInsert {
                message: existing,
                created: false,
            });
        }
        let group = state
            .groups
            .get_mut(&message.group_id)
            .ok_or_else(|| StorageError::GroupNotFound(message.group_id.clone()))?;
        group.last_order += 1;
        group.last_message_at = Some(message.created_at);
        message.seq = group.last_order;

        state.by_nonce.insert(nonce_key, message.id);
        state
            .by_group
            .entry(message.group_id.clone())
            .or_default()
            .push(message.id);
        state.signatures.insert(message.id, signature);
        for attachment in &message.attachments {
            if let Some(stored) = state.attachments.get_mut(&attachment.id) {
                stored.message_id = Some(message.id);
            }
        }
        state.messages.insert(message.id, message.clone());
        Ok(PublicInsert {
            message,
            created: true,
        })
    }

    async fn insert_system_message(&self, mut message: PublicMessage) -> StorageResult<PublicInsert> {
        let mut state = self.state.write().map_err(poisoned)?;
        let nonce_key = (
            message.group_id.clone(),
            message.sender.clone(),
            message.nonce.clone(),
        );
        if let Some(existing) = state.by_nonce.get(&nonce_key) {
            let existing = state.messages[existing].clone();
            return Ok(PublicInsert {
                message: existing,
                created: false,
            });
        }
        let group = state
            .groups
            .get_mut(&message.group_id)
            .ok_or_else(|| StorageError::GroupNotFound(message.group_id.clone()))?;
        group.last_order += 1;
        message.seq = group.last_order;
        state.by_nonce.insert(nonce_key, message.id);
        state
            .by_group
            .entry(message.group_id.clone())
            .or_default()
            .push(message.id);
        state.messages.insert(message.id, message.clone());
        Ok(PublicInsert {
            message,
            created: true,
        })
    }

    async fn get_message(&self, id: Uuid) -> StorageResult<Option<PublicMessage>> {
        let state = self.state.read().map_err(poisoned)?;
        Ok(state.messages.get(&id).cloned())
    }

    async fn list_messages(
        &self,
        group_id: &str,
        before_seq: Option<i64>,
        after_seq: Option<i64>,
        limit: i64,
    ) -> StorageResult<Vec<PublicMessage>> {
        let state = self.state.read().map_err(poisoned)?;
        let Some(ids) = state.by_group.get(group_id) else {
            return Ok(vec![]);
        };
        let rows: Vec<PublicMessage> = ids
            .iter()
            .map(|id| state.messages[id].clone())
            .filter(|m| before_seq.is_none_or(|b| m.seq < b))
            .filter(|m| after_seq.is_none_or(|a| m.seq > a))
            .collect();
        let limit = limit.max(0) as usize;
        let page = if after_seq.is_some() {
            rows.into_iter().take(limit).collect()
        } else {
            let skip = rows.len().saturating_sub(limit);
            rows.into_iter().skip(skip).collect()
        };
        Ok(page)
    }

    async fn get_signature(&self, message_id: Uuid) -> StorageResult<Option<PublicMessageSignature>> {
        let state = self.state.read().map_err(poisoned)?;
        Ok(state.signatures.get(&message_id).cloned())
    }

    async fn list_media_messages(
        &self,
        group_id: &str,
        kinds: &[PublicMediaKind],
        before_seq: Option<i64>,
        limit: i64,
    ) -> StorageResult<Vec<PublicMessage>> {
        let state = self.state.read().map_err(poisoned)?;
        let Some(ids) = state.by_group.get(group_id) else {
            return Ok(vec![]);
        };
        Ok(ids
            .iter()
            .rev()
            .map(|id| &state.messages[id])
            .filter(|m| m.deleted_at.is_none() && m.hidden_at.is_none())
            .filter(|m| before_seq.is_none_or(|b| m.seq < b))
            .filter(|m| !media_pieces(m, kinds).is_empty())
            .take(limit.max(0) as usize)
            .cloned()
            .collect())
    }

    async fn count_addressed_after(
        &self,
        group_id: &str,
        wallet: &str,
        after_seq: i64,
        cap: i64,
        exclude_senders: &[String],
    ) -> StorageResult<i64> {
        let state = self.state.read().map_err(poisoned)?;
        let Some(ids) = state.by_group.get(group_id) else {
            return Ok(0);
        };
        let replies_to_wallet = |m: &PublicMessage| {
            m.reply_to
                .and_then(|parent| state.messages.get(&parent))
                .is_some_and(|parent| parent.sender == wallet)
        };
        let count = ids
            .iter()
            .map(|id| &state.messages[id])
            .filter(|m| m.seq > after_seq && m.deleted_at.is_none() && m.hidden_at.is_none())
            .filter(|m| m.sender != wallet && !exclude_senders.contains(&m.sender))
            .filter(|m| m.mentions.iter().any(|w| w == wallet) || replies_to_wallet(m))
            .take(cap.max(0) as usize)
            .count();
        Ok(count as i64)
    }

    async fn count_unread_after(
        &self,
        group_id: &str,
        wallet: &str,
        after_seq: i64,
        cap: i64,
        exclude_senders: &[String],
    ) -> StorageResult<i64> {
        let state = self.state.read().map_err(poisoned)?;
        let Some(ids) = state.by_group.get(group_id) else {
            return Ok(0);
        };
        let count = ids
            .iter()
            .map(|id| &state.messages[id])
            .filter(|m| m.seq > after_seq && m.deleted_at.is_none() && m.hidden_at.is_none())
            .filter(|m| !m.is_system())
            .filter(|m| m.sender != wallet && !exclude_senders.contains(&m.sender))
            .take(cap.max(0) as usize)
            .count();
        Ok(count as i64)
    }

    async fn delete_message(&self, message_id: Uuid, by: &str) -> StorageResult<Option<PublicMessage>> {
        let mut state = self.state.write().map_err(poisoned)?;
        let Some(message) = state.messages.get_mut(&message_id) else {
            return Ok(None);
        };
        if message.deleted_at.is_none() {
            message.deleted_at = Some(Utc::now());
            message.deleted_by = Some(by.to_string());
        }
        Ok(Some(message.clone()))
    }

    async fn set_message_hidden(
        &self,
        message_id: Uuid,
        hidden: bool,
    ) -> StorageResult<Option<PublicMessage>> {
        let mut state = self.state.write().map_err(poisoned)?;
        let Some(message) = state.messages.get_mut(&message_id) else {
            return Ok(None);
        };
        message.hidden_at = if hidden {
            message.hidden_at.or(Some(Utc::now()))
        } else {
            None
        };
        Ok(Some(message.clone()))
    }

    async fn insert_report(&self, report: PublicReport) -> StorageResult<bool> {
        let mut state = self.state.write().map_err(poisoned)?;
        let duplicate = state.reports.iter().any(|r| {
            r.reporter == report.reporter
                && r.group_id == report.group_id
                && r.message_id == report.message_id
        });
        if duplicate {
            return Ok(false);
        }
        state.reports.push(report);
        Ok(true)
    }

    async fn count_open_message_reporters(&self, message_id: Uuid) -> StorageResult<i64> {
        let state = self.state.read().map_err(poisoned)?;
        let reporters: std::collections::HashSet<&str> = state
            .reports
            .iter()
            .filter(|r| r.status == REPORT_OPEN && r.message_id == Some(message_id))
            .map(|r| r.reporter.as_str())
            .collect();
        Ok(reporters.len() as i64)
    }

    async fn count_open_group_reports(&self, group_id: &str) -> StorageResult<(i64, i64)> {
        let state = self.state.read().map_err(poisoned)?;
        let open: Vec<&PublicReport> = state
            .reports
            .iter()
            .filter(|r| r.status == REPORT_OPEN && r.group_id == group_id)
            .collect();
        let reporters: std::collections::HashSet<&str> =
            open.iter().map(|r| r.reporter.as_str()).collect();
        Ok((open.len() as i64, reporters.len() as i64))
    }

    async fn list_reports(&self, status: &str, limit: i64) -> StorageResult<Vec<PublicReport>> {
        let state = self.state.read().map_err(poisoned)?;
        let mut rows: Vec<PublicReport> = state
            .reports
            .iter()
            .filter(|r| r.status == status)
            .cloned()
            .collect();
        rows.sort_by_key(|r| r.created_at);
        rows.truncate(limit.max(0) as usize);
        Ok(rows)
    }

    async fn resolve_reports(
        &self,
        group_id: &str,
        message_id: Option<Uuid>,
        status: &str,
    ) -> StorageResult<u64> {
        let mut state = self.state.write().map_err(poisoned)?;
        let now = Utc::now();
        let mut closed = 0;
        for report in state.reports.iter_mut().filter(|r| {
            r.status == REPORT_OPEN && r.group_id == group_id && r.message_id == message_id
        }) {
            report.status = status.to_string();
            report.resolved_at = Some(now);
            closed += 1;
        }
        Ok(closed)
    }
    async fn get_restriction(&self, wallet: &str) -> StorageResult<Option<PublicRestriction>> {
        let state = self.state.read().map_err(poisoned)?;
        Ok(state.restrictions.get(&wallet.to_ascii_lowercase()).cloned())
    }

    async fn set_restriction(&self, restriction: PublicRestriction) -> StorageResult<()> {
        let mut state = self.state.write().map_err(poisoned)?;
        let key = restriction.wallet.to_ascii_lowercase();
        state.restrictions.insert(key, restriction);
        Ok(())
    }

    async fn clear_restriction(&self, wallet: &str) -> StorageResult<bool> {
        let mut state = self.state.write().map_err(poisoned)?;
        Ok(state.restrictions.remove(&wallet.to_ascii_lowercase()).is_some())
    }

    async fn record_removal(&self, removal: PublicRemoval) -> StorageResult<()> {
        let mut state = self.state.write().map_err(poisoned)?;
        if !state.removals.iter().any(|(r, _)| r.message_id == removal.message_id) {
            state.removals.push((removal, false));
        }
        Ok(())
    }

    async fn forget_removal(&self, message_id: Uuid) -> StorageResult<()> {
        let mut state = self.state.write().map_err(poisoned)?;
        state
            .removals
            .retain(|(r, digested)| *digested || r.message_id != message_id);
        Ok(())
    }

    async fn take_undigested_removals(&self) -> StorageResult<Vec<PublicRemoval>> {
        let mut state = self.state.write().map_err(poisoned)?;
        let mut taken = Vec::new();
        for (removal, digested) in state.removals.iter_mut().filter(|(_, d)| !*d) {
            *digested = true;
            taken.push(removal.clone());
        }
        taken.sort_by_key(|r| r.removed_at);
        Ok(taken)
    }

    async fn record_member_joined(
        &self,
        group_id: &str,
        member: &str,
        at: DateTime<Utc>,
    ) -> StorageResult<()> {
        let mut state = self.state.write().map_err(poisoned)?;
        state
            .member_joins
            .insert((group_id.to_ascii_lowercase(), member.to_ascii_lowercase()), at);
        Ok(())
    }

    async fn remove_member_joined(&self, group_id: &str, member: &str) -> StorageResult<()> {
        let mut state = self.state.write().map_err(poisoned)?;
        state
            .member_joins
            .remove(&(group_id.to_ascii_lowercase(), member.to_ascii_lowercase()));
        Ok(())
    }

    async fn member_joined_at(
        &self,
        group_id: &str,
        members: &[String],
    ) -> StorageResult<HashMap<String, DateTime<Utc>>> {
        let state = self.state.read().map_err(poisoned)?;
        let group = group_id.to_ascii_lowercase();
        Ok(members
            .iter()
            .filter_map(|m| {
                let key = m.to_ascii_lowercase();
                state
                    .member_joins
                    .get(&(group.clone(), key.clone()))
                    .map(|at| (key, *at))
            })
            .collect())
    }

    async fn set_reaction(
        &self,
        message: &PublicMessage,
        reactor: &str,
        emoji: &str,
        add: bool,
    ) -> StorageResult<bool> {
        let mut state = self.state.write().map_err(poisoned)?;
        let reactor = reactor.to_ascii_lowercase();
        let list = state.reactions.entry(message.id).or_default();
        let existing = list.iter().position(|(r, e, _)| *r == reactor && e == emoji);
        match (add, existing) {
            (true, None) => {
                list.push((reactor, emoji.to_string(), Utc::now()));
                Ok(true)
            }
            (false, Some(index)) => {
                list.remove(index);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn count_reactions_by(&self, message_id: Uuid, reactor: &str) -> StorageResult<i64> {
        let state = self.state.read().map_err(poisoned)?;
        let reactor = reactor.to_ascii_lowercase();
        Ok(state
            .reactions
            .get(&message_id)
            .map(|list| list.iter().filter(|(r, _, _)| *r == reactor).count() as i64)
            .unwrap_or(0))
    }

    async fn reaction_summaries(
        &self,
        message_ids: &[Uuid],
        viewer: Option<&str>,
        exclude_reactors: &[String],
    ) -> StorageResult<HashMap<Uuid, Vec<PublicReactionSummary>>> {
        let state = self.state.read().map_err(poisoned)?;
        let viewer = viewer.map(str::to_ascii_lowercase);
        let mut out = HashMap::new();
        for id in message_ids {
            let Some(list) = state.reactions.get(id).filter(|l| !l.is_empty()) else {
                continue;
            };
            let mut summaries: Vec<PublicReactionSummary> = Vec::new();
            for (_, emoji, _) in list {
                if summaries.iter().any(|s| s.emoji == *emoji) {
                    continue;
                }
                let mut reactors: Vec<&(String, String, DateTime<Utc>)> = list
                    .iter()
                    .filter(|(r, e, _)| e == emoji && !exclude_reactors.contains(r))
                    .collect();
                if reactors.is_empty() {
                    continue;
                }
                reactors.sort_by(|a, b| {
                    let a_viewer = viewer.as_deref() == Some(a.0.as_str());
                    let b_viewer = viewer.as_deref() == Some(b.0.as_str());
                    b_viewer.cmp(&a_viewer).then(b.2.cmp(&a.2))
                });
                summaries.push(PublicReactionSummary {
                    emoji: emoji.clone(),
                    count: reactors.len() as i64,
                    reactors: reactors
                        .iter()
                        .take(REACTORS_SHOWN)
                        .map(|(r, _, _)| r.clone())
                        .collect(),
                });
            }
            out.insert(*id, summaries);
        }
        Ok(out)
    }
}

// === Postgres ===

pub struct PostgresPublicGroupStore {
    pool: PgPool,
}

impl PostgresPublicGroupStore {
    pub async fn connect(database_url: &str) -> Result<Arc<Self>, String> {
        let pool = PgPoolOptions::new()
            .max_connections(5)
            .connect(database_url)
            .await
            .map_err(|e| e.to_string())?;
        crate::storage::migrations::run_migrations(&pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(Arc::new(Self { pool }))
    }

    async fn notify(&self, event_type: &'static str, message: &PublicMessage) {
        let payload = PublicMessageNotifyEvent {
            event_type: event_type.to_string(),
            group_id: message.group_id.clone(),
            message_id: message.id,
        };
        let Ok(payload) = serde_json::to_string(&payload) else {
            return;
        };
        if let Err(e) = sqlx::query("SELECT pg_notify($1, $2)")
            .bind(MESSAGE_EVENTS_CHANNEL)
            .bind(payload)
            .execute(&self.pool)
            .await
        {
            tracing::warn!("public message notify failed: {e}");
        }
    }

    async fn find_by_nonce(
        &self,
        group_id: &str,
        sender: &str,
        nonce: &str,
    ) -> StorageResult<Option<PublicMessage>> {
        let row = sqlx::query_as::<_, PublicMessageRow>(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM public_messages \
             WHERE group_id = $1 AND sender = $2 AND nonce = $3"
        ))
        .bind(group_id)
        .bind(sender)
        .bind(nonce)
        .fetch_optional(&self.pool)
        .await
        .map_err(op_failed)?;
        Ok(row.map(Into::into))
    }
}

const MESSAGE_COLUMNS: &str = "id, group_id, seq, sender, kind, text, shared_post_address, \
    reply_to, mentions, nonce, client_created_at_ms, key_id, created_at, deleted_at, deleted_by, \
    hidden_at, attachments";

const ATTACHMENT_COLUMNS: &str =
    "id, group_id, uploader, mime_type, size, hash, message_id, created_at, width, height";

const REPORT_COLUMNS: &str =
    "id, group_id, message_id, reporter, reason, note, status, created_at, resolved_at";

const GROUP_COLUMNS: &str = "group_id, uuid, creator, name, handle, avatar_url, rules, join_mode, \
    slow_mode_secs, posting_mode, member_cap, member_count, staff, moderators, link_allowlist, \
    hidden, taken_down_at, last_order, last_message_at, created_at";

fn op_failed(e: sqlx::Error) -> StorageError {
    StorageError::OperationFailed(e.to_string())
}

fn is_unique_violation(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .and_then(|db| db.code())
        .is_some_and(|code| code == "23505")
}

#[async_trait]
impl PublicGroupStore for PostgresPublicGroupStore {
    async fn load_groups(&self) -> StorageResult<Vec<PublicGroup>> {
        let rows = sqlx::query_as::<_, PublicGroupRow>(&format!(
            "SELECT {GROUP_COLUMNS} FROM public_groups"
        ))
        .fetch_all(&self.pool)
        .await
        .map_err(op_failed)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn recent_activity(
        &self,
        since: DateTime<Utc>,
        limit: i64,
    ) -> StorageResult<Vec<(String, String, DateTime<Utc>)>> {
        sqlx::query_as(
            "SELECT group_id, sender, created_at FROM public_messages \
             WHERE created_at > $1 AND deleted_at IS NULL AND hidden_at IS NULL \
               AND NOT (kind = ANY($3)) \
             ORDER BY created_at LIMIT $2",
        )
        .bind(since)
        .bind(limit)
        .bind(&PUBLIC_SYSTEM_KINDS[..])
        .fetch_all(&self.pool)
        .await
        .map_err(op_failed)
    }

    async fn upsert_group(&self, group: &PublicGroup) -> StorageResult<()> {
        sqlx::query(
            r#"INSERT INTO public_groups (
                group_id, uuid, creator, name, handle, avatar_url, rules, join_mode,
                slow_mode_secs, posting_mode, member_cap, member_count, staff, hidden,
                link_allowlist, moderators, taken_down_at, last_order, last_message_at, created_at
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $16, $17, $18, 0, NULL, $15)
            ON CONFLICT (group_id) DO UPDATE SET
                uuid = EXCLUDED.uuid,
                creator = EXCLUDED.creator,
                name = EXCLUDED.name,
                handle = EXCLUDED.handle,
                avatar_url = EXCLUDED.avatar_url,
                rules = EXCLUDED.rules,
                join_mode = EXCLUDED.join_mode,
                slow_mode_secs = EXCLUDED.slow_mode_secs,
                posting_mode = EXCLUDED.posting_mode,
                member_cap = EXCLUDED.member_cap,
                member_count = EXCLUDED.member_count,
                staff = EXCLUDED.staff,
                hidden = EXCLUDED.hidden,
                link_allowlist = EXCLUDED.link_allowlist,
                moderators = EXCLUDED.moderators,
                taken_down_at = EXCLUDED.taken_down_at"#,
        )
        .bind(&group.group_id)
        .bind(&group.uuid)
        .bind(&group.creator)
        .bind(&group.name)
        .bind(&group.handle)
        .bind(&group.avatar_url)
        .bind(&group.rules)
        .bind(group.join_mode)
        .bind(group.slow_mode_secs)
        .bind(group.posting_mode)
        .bind(group.member_cap)
        .bind(group.member_count)
        .bind(Json(&group.staff))
        .bind(group.hidden)
        .bind(group.created_at)
        .bind(Json(&group.link_allowlist))
        .bind(Json(&group.moderators))
        .bind(group.taken_down_at)
        .execute(&self.pool)
        .await
        .map_err(op_failed)?;
        Ok(())
    }

    async fn insert_attachment(&self, a: PublicAttachment) -> StorageResult<()> {
        sqlx::query(&format!(
            "INSERT INTO public_attachments ({ATTACHMENT_COLUMNS}) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)"
        ))
        .bind(a.id)
        .bind(&a.group_id)
        .bind(&a.uploader)
        .bind(&a.mime_type)
        .bind(a.size)
        .bind(&a.hash)
        .bind(a.message_id)
        .bind(a.created_at)
        .bind(a.width)
        .bind(a.height)
        .execute(&self.pool)
        .await
        .map_err(op_failed)?;
        Ok(())
    }

    async fn get_attachment(&self, id: Uuid) -> StorageResult<Option<PublicAttachment>> {
        let row = sqlx::query_as::<_, PublicAttachmentRow>(&format!(
            "SELECT {ATTACHMENT_COLUMNS} FROM public_attachments WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(op_failed)?;
        Ok(row.map(|r| PublicAttachment {
            id: r.id,
            group_id: r.group_id,
            uploader: r.uploader,
            mime_type: r.mime_type,
            size: r.size,
            hash: r.hash,
            message_id: r.message_id,
            created_at: r.created_at,
            width: r.width,
            height: r.height,
        }))
    }

    async fn insert_message(
        &self,
        mut message: PublicMessage,
        signature: PublicMessageSignature,
    ) -> StorageResult<PublicInsert> {
        if let Some(existing) = self
            .find_by_nonce(&message.group_id, &message.sender, &message.nonce)
            .await?
        {
            return Ok(PublicInsert {
                message: existing,
                created: false,
            });
        }

        let mut tx = self.pool.begin().await.map_err(op_failed)?;
        // The row lock on the group serializes seq assignment per group.
        let seq: Option<i64> = sqlx::query_scalar(
            "UPDATE public_groups SET last_order = last_order + 1, last_message_at = $2 \
             WHERE group_id = $1 RETURNING last_order",
        )
        .bind(&message.group_id)
        .bind(message.created_at)
        .fetch_optional(&mut *tx)
        .await
        .map_err(op_failed)?;
        let Some(seq) = seq else {
            return Err(StorageError::GroupNotFound(message.group_id));
        };
        message.seq = seq;

        sqlx::query(
            "INSERT INTO signer_keys (key_id, public_key) VALUES ($1, $2) \
             ON CONFLICT (key_id) DO NOTHING",
        )
        .bind(&message.key_id)
        .bind(&signature.public_key)
        .execute(&mut *tx)
        .await
        .map_err(op_failed)?;

        let inserted = sqlx::query(
            r#"INSERT INTO public_messages (
                id, group_id, seq, sender, kind, text, shared_post_address, reply_to, mentions,
                nonce, client_created_at_ms, key_id, created_at, attachments
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)"#,
        )
        .bind(message.id)
        .bind(&message.group_id)
        .bind(message.seq)
        .bind(&message.sender)
        .bind(&message.kind)
        .bind(&message.text)
        .bind(&message.shared_post_address)
        .bind(message.reply_to)
        .bind(Json(&message.mentions))
        .bind(&message.nonce)
        .bind(message.client_created_at_ms)
        .bind(&message.key_id)
        .bind(message.created_at)
        .bind(Json(&message.attachments))
        .execute(&mut *tx)
        .await;
        if let Err(e) = inserted {
            if is_unique_violation(&e) {
                drop(tx);
                // A concurrent retry with the same nonce won the race.
                if let Some(existing) = self
                    .find_by_nonce(&message.group_id, &message.sender, &message.nonce)
                    .await?
                {
                    return Ok(PublicInsert {
                        message: existing,
                        created: false,
                    });
                }
            }
            return Err(op_failed(e));
        }

        sqlx::query(
            "INSERT INTO public_message_signatures \
             (message_id, signature, multisig_public_key, member_index) VALUES ($1, $2, $3, $4)",
        )
        .bind(message.id)
        .bind(&signature.signature)
        .bind(&signature.multisig_public_key)
        .bind(signature.member_index)
        .execute(&mut *tx)
        .await
        .map_err(op_failed)?;

        if !message.attachments.is_empty() {
            let ids: Vec<Uuid> = message.attachments.iter().map(|a| a.id).collect();
            sqlx::query("UPDATE public_attachments SET message_id = $1 WHERE id = ANY($2)")
                .bind(message.id)
                .bind(&ids)
                .execute(&mut *tx)
                .await
                .map_err(op_failed)?;
        }

        tx.commit().await.map_err(op_failed)?;
        self.notify(PUBLIC_MESSAGE_CREATED_EVENT_TYPE, &message).await;
        Ok(PublicInsert {
            message,
            created: true,
        })
    }

    async fn insert_system_message(&self, mut message: PublicMessage) -> StorageResult<PublicInsert> {
        if let Some(existing) = self
            .find_by_nonce(&message.group_id, &message.sender, &message.nonce)
            .await?
        {
            return Ok(PublicInsert {
                message: existing,
                created: false,
            });
        }
        let mut tx = self.pool.begin().await.map_err(op_failed)?;
        let seq: Option<i64> = sqlx::query_scalar(
            "UPDATE public_groups SET last_order = last_order + 1 \
             WHERE group_id = $1 RETURNING last_order",
        )
        .bind(&message.group_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(op_failed)?;
        let Some(seq) = seq else {
            return Err(StorageError::GroupNotFound(message.group_id));
        };
        message.seq = seq;
        let inserted = sqlx::query(
            r#"INSERT INTO public_messages (
                id, group_id, seq, sender, kind, text, mentions, nonce, client_created_at_ms,
                key_id, created_at, attachments
            ) VALUES ($1, $2, $3, $4, $5, '', '[]'::jsonb, $6, $7, NULL, $8, '[]'::jsonb)"#,
        )
        .bind(message.id)
        .bind(&message.group_id)
        .bind(message.seq)
        .bind(&message.sender)
        .bind(&message.kind)
        .bind(&message.nonce)
        .bind(message.client_created_at_ms)
        .bind(message.created_at)
        .execute(&mut *tx)
        .await;
        if let Err(e) = inserted {
            if is_unique_violation(&e) {
                drop(tx);
                if let Some(existing) = self
                    .find_by_nonce(&message.group_id, &message.sender, &message.nonce)
                    .await?
                {
                    return Ok(PublicInsert {
                        message: existing,
                        created: false,
                    });
                }
            }
            return Err(op_failed(e));
        }
        tx.commit().await.map_err(op_failed)?;
        self.notify(PUBLIC_MESSAGE_CREATED_EVENT_TYPE, &message).await;
        Ok(PublicInsert {
            message,
            created: true,
        })
    }

    async fn get_message(&self, id: Uuid) -> StorageResult<Option<PublicMessage>> {
        let row = sqlx::query_as::<_, PublicMessageRow>(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM public_messages WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(op_failed)?;
        Ok(row.map(Into::into))
    }

    async fn list_messages(
        &self,
        group_id: &str,
        before_seq: Option<i64>,
        after_seq: Option<i64>,
        limit: i64,
    ) -> StorageResult<Vec<PublicMessage>> {
        let rows = if let Some(after) = after_seq {
            sqlx::query_as::<_, PublicMessageRow>(&format!(
                "SELECT {MESSAGE_COLUMNS} FROM public_messages \
                 WHERE group_id = $1 AND seq > $2 ORDER BY seq ASC LIMIT $3"
            ))
            .bind(group_id)
            .bind(after)
            .bind(limit)
            .fetch_all(&self.pool)
            .await
        } else {
            let mut rows = sqlx::query_as::<_, PublicMessageRow>(&format!(
                "SELECT {MESSAGE_COLUMNS} FROM public_messages \
                 WHERE group_id = $1 AND seq < $2 ORDER BY seq DESC LIMIT $3"
            ))
            .bind(group_id)
            .bind(before_seq.unwrap_or(i64::MAX))
            .bind(limit)
            .fetch_all(&self.pool)
            .await;
            if let Ok(rows) = rows.as_mut() {
                rows.reverse();
            }
            rows
        }
        .map_err(op_failed)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn list_media_messages(
        &self,
        group_id: &str,
        kinds: &[PublicMediaKind],
        before_seq: Option<i64>,
        limit: i64,
    ) -> StorageResult<Vec<PublicMessage>> {
        let all = kinds.is_empty();
        let want = |k| all || kinds.contains(&k);
        let rows = sqlx::query_as::<_, PublicMessageRow>(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM public_messages \
             WHERE group_id = $1 AND seq < $2 AND deleted_at IS NULL AND hidden_at IS NULL \
               AND (attachments <> '[]'::jsonb OR text LIKE '%media.giphy.com/media/%') \
               AND ( \
                 ($3 AND EXISTS (SELECT 1 FROM jsonb_array_elements(attachments) a \
                   WHERE a->>'mime_type' LIKE 'image/%' AND lower(a->>'mime_type') <> 'image/gif')) \
                 OR ($4 AND (text LIKE '%media.giphy.com/media/%' \
                   OR EXISTS (SELECT 1 FROM jsonb_array_elements(attachments) a \
                     WHERE lower(a->>'mime_type') = 'image/gif'))) \
                 OR ($5 AND EXISTS (SELECT 1 FROM jsonb_array_elements(attachments) a \
                   WHERE a->>'mime_type' LIKE 'video/%')) \
               ) \
             ORDER BY seq DESC LIMIT $6"
        ))
        .bind(group_id)
        .bind(before_seq.unwrap_or(i64::MAX))
        .bind(want(PublicMediaKind::Image))
        .bind(want(PublicMediaKind::Gif))
        .bind(want(PublicMediaKind::Video))
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(op_failed)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn count_addressed_after(
        &self,
        group_id: &str,
        wallet: &str,
        after_seq: i64,
        cap: i64,
        exclude_senders: &[String],
    ) -> StorageResult<i64> {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM ( \
               SELECT 1 FROM public_messages m \
               WHERE m.group_id = $1 AND m.seq > $3 AND m.sender <> $2 \
                 AND NOT (m.sender = ANY($5)) \
                 AND m.deleted_at IS NULL AND m.hidden_at IS NULL \
                 AND (m.mentions ? $2 OR EXISTS ( \
                   SELECT 1 FROM public_messages p WHERE p.id = m.reply_to AND p.sender = $2)) \
               LIMIT $4) addressed",
        )
        .bind(group_id)
        .bind(wallet)
        .bind(after_seq)
        .bind(cap)
        .bind(exclude_senders)
        .fetch_one(&self.pool)
        .await
        .map_err(op_failed)
    }

    async fn count_unread_after(
        &self,
        group_id: &str,
        wallet: &str,
        after_seq: i64,
        cap: i64,
        exclude_senders: &[String],
    ) -> StorageResult<i64> {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM ( \
               SELECT 1 FROM public_messages m \
               WHERE m.group_id = $1 AND m.seq > $3 AND m.sender <> $2 \
                 AND NOT (m.sender = ANY($5)) AND NOT (m.kind = ANY($6)) \
                 AND m.deleted_at IS NULL AND m.hidden_at IS NULL \
               LIMIT $4) unread",
        )
        .bind(group_id)
        .bind(wallet)
        .bind(after_seq)
        .bind(cap)
        .bind(exclude_senders)
        .bind(&PUBLIC_SYSTEM_KINDS[..])
        .fetch_one(&self.pool)
        .await
        .map_err(op_failed)
    }

    async fn get_signature(&self, message_id: Uuid) -> StorageResult<Option<PublicMessageSignature>> {
        let row = sqlx::query_as::<_, SignatureRow>(
            "SELECT s.signature, k.public_key, s.multisig_public_key, s.member_index \
             FROM public_message_signatures s \
             JOIN public_messages m ON m.id = s.message_id \
             JOIN signer_keys k ON k.key_id = m.key_id \
             WHERE s.message_id = $1",
        )
        .bind(message_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(op_failed)?;
        Ok(row.map(|r| PublicMessageSignature {
            signature: r.signature,
            public_key: r.public_key,
            multisig_public_key: r.multisig_public_key,
            member_index: r.member_index,
        }))
    }

    async fn delete_message(&self, message_id: Uuid, by: &str) -> StorageResult<Option<PublicMessage>> {
        let row = sqlx::query_as::<_, PublicMessageRow>(&format!(
            "UPDATE public_messages \
             SET deleted_at = COALESCE(deleted_at, NOW()), deleted_by = COALESCE(deleted_by, $2) \
             WHERE id = $1 RETURNING {MESSAGE_COLUMNS}"
        ))
        .bind(message_id)
        .bind(by)
        .fetch_optional(&self.pool)
        .await
        .map_err(op_failed)?;
        let message: Option<PublicMessage> = row.map(Into::into);
        if let Some(message) = &message {
            self.notify(PUBLIC_MESSAGE_DELETED_EVENT_TYPE, message).await;
        }
        Ok(message)
    }

    async fn set_message_hidden(
        &self,
        message_id: Uuid,
        hidden: bool,
    ) -> StorageResult<Option<PublicMessage>> {
        let row = sqlx::query_as::<_, PublicMessageRow>(&format!(
            "UPDATE public_messages \
             SET hidden_at = CASE WHEN $2 THEN COALESCE(hidden_at, NOW()) ELSE NULL END \
             WHERE id = $1 RETURNING {MESSAGE_COLUMNS}"
        ))
        .bind(message_id)
        .bind(hidden)
        .fetch_optional(&self.pool)
        .await
        .map_err(op_failed)?;
        let message: Option<PublicMessage> = row.map(Into::into);
        if let Some(message) = &message {
            // Hidden goes out like a deletion; un-hiding re-sends the message.
            let event_type = if hidden {
                PUBLIC_MESSAGE_DELETED_EVENT_TYPE
            } else {
                PUBLIC_MESSAGE_RESTORED_EVENT_TYPE
            };
            self.notify(event_type, message).await;
        }
        Ok(message)
    }

    async fn insert_report(&self, report: PublicReport) -> StorageResult<bool> {
        let result = sqlx::query(
            "INSERT INTO public_reports \
             (id, group_id, message_id, reporter, reason, note, status, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT DO NOTHING",
        )
        .bind(report.id)
        .bind(&report.group_id)
        .bind(report.message_id)
        .bind(&report.reporter)
        .bind(&report.reason)
        .bind(&report.note)
        .bind(&report.status)
        .bind(report.created_at)
        .execute(&self.pool)
        .await
        .map_err(op_failed)?;
        Ok(result.rows_affected() == 1)
    }

    async fn count_open_message_reporters(&self, message_id: Uuid) -> StorageResult<i64> {
        sqlx::query_scalar(
            "SELECT COUNT(DISTINCT reporter) FROM public_reports \
             WHERE message_id = $1 AND status = 'open'",
        )
        .bind(message_id)
        .fetch_one(&self.pool)
        .await
        .map_err(op_failed)
    }

    async fn count_open_group_reports(&self, group_id: &str) -> StorageResult<(i64, i64)> {
        sqlx::query_as(
            "SELECT COUNT(*), COUNT(DISTINCT reporter) FROM public_reports \
             WHERE group_id = $1 AND status = 'open'",
        )
        .bind(group_id)
        .fetch_one(&self.pool)
        .await
        .map_err(op_failed)
    }

    async fn list_reports(&self, status: &str, limit: i64) -> StorageResult<Vec<PublicReport>> {
        let rows = sqlx::query_as::<_, PublicReportRow>(&format!(
            "SELECT {REPORT_COLUMNS} FROM public_reports WHERE status = $1 \
             ORDER BY created_at ASC LIMIT $2"
        ))
        .bind(status)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(op_failed)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn resolve_reports(
        &self,
        group_id: &str,
        message_id: Option<Uuid>,
        status: &str,
    ) -> StorageResult<u64> {
        let result = sqlx::query(
            "UPDATE public_reports SET status = $3, resolved_at = NOW() \
             WHERE group_id = $1 AND message_id IS NOT DISTINCT FROM $2 AND status = 'open'",
        )
        .bind(group_id)
        .bind(message_id)
        .bind(status)
        .execute(&self.pool)
        .await
        .map_err(op_failed)?;
        Ok(result.rows_affected())
    }
    async fn get_restriction(&self, wallet: &str) -> StorageResult<Option<PublicRestriction>> {
        let row = sqlx::query_as::<_, PublicRestrictionRow>(
            "SELECT wallet, kind, until, reason, created_at FROM public_restrictions \
             WHERE wallet = $1",
        )
        .bind(wallet.to_ascii_lowercase())
        .fetch_optional(&self.pool)
        .await
        .map_err(op_failed)?;
        Ok(row.map(|r| PublicRestriction {
            wallet: r.wallet,
            kind: r.kind,
            until: r.until,
            reason: r.reason,
            created_at: r.created_at,
        }))
    }

    async fn set_restriction(&self, r: PublicRestriction) -> StorageResult<()> {
        sqlx::query(
            "INSERT INTO public_restrictions (wallet, kind, until, reason, created_at) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (wallet) DO UPDATE SET kind = EXCLUDED.kind, until = EXCLUDED.until, \
             reason = EXCLUDED.reason, created_at = EXCLUDED.created_at",
        )
        .bind(r.wallet.to_ascii_lowercase())
        .bind(&r.kind)
        .bind(r.until)
        .bind(&r.reason)
        .bind(r.created_at)
        .execute(&self.pool)
        .await
        .map_err(op_failed)?;
        Ok(())
    }

    async fn clear_restriction(&self, wallet: &str) -> StorageResult<bool> {
        let result = sqlx::query("DELETE FROM public_restrictions WHERE wallet = $1")
            .bind(wallet.to_ascii_lowercase())
            .execute(&self.pool)
            .await
            .map_err(op_failed)?;
        Ok(result.rows_affected() > 0)
    }

    async fn record_removal(&self, r: PublicRemoval) -> StorageResult<()> {
        sqlx::query(
            "INSERT INTO public_moderation_removals \
             (message_id, group_id, sender, poster_label, rule, removed_at) \
             VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (message_id) DO NOTHING",
        )
        .bind(r.message_id)
        .bind(&r.group_id)
        .bind(&r.sender)
        .bind(&r.poster_label)
        .bind(&r.rule)
        .bind(r.removed_at)
        .execute(&self.pool)
        .await
        .map_err(op_failed)?;
        Ok(())
    }

    async fn forget_removal(&self, message_id: Uuid) -> StorageResult<()> {
        sqlx::query(
            "DELETE FROM public_moderation_removals WHERE message_id = $1 AND digested_at IS NULL",
        )
        .bind(message_id)
        .execute(&self.pool)
        .await
        .map_err(op_failed)?;
        Ok(())
    }

    async fn take_undigested_removals(&self) -> StorageResult<Vec<PublicRemoval>> {
        let mut rows = sqlx::query_as::<_, PublicRemovalRow>(
            "UPDATE public_moderation_removals SET digested_at = NOW() \
             WHERE digested_at IS NULL \
             RETURNING message_id, group_id, sender, poster_label, rule, removed_at",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(op_failed)?;
        rows.sort_by_key(|r| r.removed_at);
        Ok(rows
            .into_iter()
            .map(|r| PublicRemoval {
                message_id: r.message_id,
                group_id: r.group_id,
                sender: r.sender,
                poster_label: r.poster_label,
                rule: r.rule,
                removed_at: r.removed_at,
            })
            .collect())
    }

    async fn record_member_joined(
        &self,
        group_id: &str,
        member: &str,
        at: DateTime<Utc>,
    ) -> StorageResult<()> {
        sqlx::query(
            "INSERT INTO public_group_member_joins (group_id, member, joined_at) VALUES ($1, $2, $3) \
             ON CONFLICT (group_id, member) DO UPDATE SET joined_at = EXCLUDED.joined_at",
        )
        .bind(group_id.to_ascii_lowercase())
        .bind(member.to_ascii_lowercase())
        .bind(at)
        .execute(&self.pool)
        .await
        .map_err(|e| StorageError::OperationFailed(e.to_string()))?;
        Ok(())
    }

    async fn remove_member_joined(&self, group_id: &str, member: &str) -> StorageResult<()> {
        sqlx::query("DELETE FROM public_group_member_joins WHERE group_id = $1 AND member = $2")
            .bind(group_id.to_ascii_lowercase())
            .bind(member.to_ascii_lowercase())
            .execute(&self.pool)
            .await
            .map_err(|e| StorageError::OperationFailed(e.to_string()))?;
        Ok(())
    }

    async fn member_joined_at(
        &self,
        group_id: &str,
        members: &[String],
    ) -> StorageResult<HashMap<String, DateTime<Utc>>> {
        if members.is_empty() {
            return Ok(HashMap::new());
        }
        let lowered: Vec<String> = members.iter().map(|m| m.to_ascii_lowercase()).collect();
        let rows: Vec<(String, DateTime<Utc>)> = sqlx::query_as(
            "SELECT member, joined_at FROM public_group_member_joins \
             WHERE group_id = $1 AND member = ANY($2)",
        )
        .bind(group_id.to_ascii_lowercase())
        .bind(&lowered)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| StorageError::OperationFailed(e.to_string()))?;
        Ok(rows.into_iter().collect())
    }

    async fn set_reaction(
        &self,
        message: &PublicMessage,
        reactor: &str,
        emoji: &str,
        add: bool,
    ) -> StorageResult<bool> {
        let reactor = reactor.to_ascii_lowercase();
        let result = if add {
            sqlx::query(
                "INSERT INTO public_message_reactions (message_id, group_id, reactor, emoji) \
                 VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
            )
            .bind(message.id)
            .bind(message.group_id.to_ascii_lowercase())
            .bind(&reactor)
            .bind(emoji)
            .execute(&self.pool)
            .await
        } else {
            sqlx::query(
                "DELETE FROM public_message_reactions \
                 WHERE message_id = $1 AND reactor = $2 AND emoji = $3",
            )
            .bind(message.id)
            .bind(&reactor)
            .bind(emoji)
            .execute(&self.pool)
            .await
        }
        .map_err(|e| StorageError::OperationFailed(e.to_string()))?;
        let changed = result.rows_affected() > 0;
        if changed {
            self.notify(PUBLIC_MESSAGE_REACTED_EVENT_TYPE, message).await;
        }
        Ok(changed)
    }

    async fn count_reactions_by(&self, message_id: Uuid, reactor: &str) -> StorageResult<i64> {
        let (count,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*)::bigint FROM public_message_reactions \
             WHERE message_id = $1 AND reactor = $2",
        )
        .bind(message_id)
        .bind(reactor.to_ascii_lowercase())
        .fetch_one(&self.pool)
        .await
        .map_err(|e| StorageError::OperationFailed(e.to_string()))?;
        Ok(count)
    }

    async fn reaction_summaries(
        &self,
        message_ids: &[Uuid],
        viewer: Option<&str>,
        exclude_reactors: &[String],
    ) -> StorageResult<HashMap<Uuid, Vec<PublicReactionSummary>>> {
        if message_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(Uuid, String, i64, Vec<String>)> = sqlx::query_as(
            "SELECT message_id, emoji, COUNT(*)::bigint, \
                    (ARRAY_AGG(reactor ORDER BY COALESCE(reactor = $2, false) DESC, created_at DESC))[1:$3] \
             FROM public_message_reactions WHERE message_id = ANY($1) AND NOT (reactor = ANY($4)) \
             GROUP BY message_id, emoji ORDER BY message_id, MIN(created_at)",
        )
        .bind(message_ids)
        .bind(viewer.map(str::to_ascii_lowercase))
        .bind(REACTORS_SHOWN as i32)
        .bind(exclude_reactors)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| StorageError::OperationFailed(e.to_string()))?;
        let mut out: HashMap<Uuid, Vec<PublicReactionSummary>> = HashMap::new();
        for (message_id, emoji, count, reactors) in rows {
            out.entry(message_id).or_default().push(PublicReactionSummary {
                emoji,
                count,
                reactors,
            });
        }
        Ok(out)
    }
}

#[derive(sqlx::FromRow)]
struct PublicRestrictionRow {
    wallet: String,
    kind: String,
    until: Option<DateTime<Utc>>,
    reason: Option<String>,
    created_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct PublicRemovalRow {
    message_id: Uuid,
    group_id: String,
    sender: String,
    poster_label: Option<String>,
    rule: String,
    removed_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct PublicAttachmentRow {
    id: Uuid,
    group_id: String,
    uploader: String,
    mime_type: String,
    size: i64,
    hash: String,
    message_id: Option<Uuid>,
    created_at: DateTime<Utc>,
    width: Option<i32>,
    height: Option<i32>,
}

#[derive(sqlx::FromRow)]
struct PublicReportRow {
    id: Uuid,
    group_id: String,
    message_id: Option<Uuid>,
    reporter: String,
    reason: String,
    note: Option<String>,
    status: String,
    created_at: DateTime<Utc>,
    resolved_at: Option<DateTime<Utc>>,
}

impl From<PublicReportRow> for PublicReport {
    fn from(r: PublicReportRow) -> Self {
        Self {
            id: r.id,
            group_id: r.group_id,
            message_id: r.message_id,
            reporter: r.reporter,
            reason: r.reason,
            note: r.note,
            status: r.status,
            created_at: r.created_at,
            resolved_at: r.resolved_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct PublicGroupRow {
    group_id: String,
    uuid: String,
    creator: String,
    name: String,
    handle: Option<String>,
    avatar_url: Option<String>,
    rules: Option<String>,
    join_mode: i16,
    slow_mode_secs: i32,
    posting_mode: i16,
    member_cap: i64,
    member_count: i64,
    staff: Json<Vec<String>>,
    moderators: Json<Vec<String>>,
    link_allowlist: Json<Vec<String>>,
    hidden: bool,
    taken_down_at: Option<DateTime<Utc>>,
    last_order: i64,
    last_message_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

impl From<PublicGroupRow> for PublicGroup {
    fn from(r: PublicGroupRow) -> Self {
        Self {
            group_id: r.group_id,
            uuid: r.uuid,
            creator: r.creator,
            name: r.name,
            handle: r.handle,
            avatar_url: r.avatar_url,
            rules: r.rules,
            join_mode: r.join_mode,
            slow_mode_secs: r.slow_mode_secs,
            posting_mode: r.posting_mode,
            member_cap: r.member_cap,
            member_count: r.member_count,
            staff: r.staff.0,
            moderators: r.moderators.0,
            link_allowlist: r.link_allowlist.0,
            hidden: r.hidden,
            taken_down_at: r.taken_down_at,
            last_order: r.last_order,
            last_message_at: r.last_message_at,
            created_at: r.created_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct PublicMessageRow {
    id: Uuid,
    group_id: String,
    seq: i64,
    sender: String,
    kind: String,
    text: String,
    shared_post_address: Option<String>,
    reply_to: Option<Uuid>,
    mentions: Json<Vec<String>>,
    nonce: String,
    client_created_at_ms: i64,
    key_id: Option<Vec<u8>>,
    created_at: DateTime<Utc>,
    deleted_at: Option<DateTime<Utc>>,
    deleted_by: Option<String>,
    hidden_at: Option<DateTime<Utc>>,
    attachments: Json<Vec<crate::models::PublicAttachmentRef>>,
}

impl From<PublicMessageRow> for PublicMessage {
    fn from(r: PublicMessageRow) -> Self {
        Self {
            id: r.id,
            group_id: r.group_id,
            seq: r.seq,
            sender: r.sender,
            kind: r.kind,
            text: r.text,
            shared_post_address: r.shared_post_address,
            reply_to: r.reply_to,
            mentions: r.mentions.0,
            nonce: r.nonce,
            client_created_at_ms: r.client_created_at_ms,
            key_id: r.key_id.unwrap_or_default(),
            created_at: r.created_at,
            deleted_at: r.deleted_at,
            deleted_by: r.deleted_by,
            hidden_at: r.hidden_at,
            attachments: r.attachments.0,
        }
    }
}

#[derive(sqlx::FromRow)]
struct SignatureRow {
    signature: Vec<u8>,
    public_key: Vec<u8>,
    multisig_public_key: Option<Vec<u8>>,
    member_index: Option<i16>,
}

pub async fn create_public_group_store_async(
    store_type: MembershipStoreType,
    database_url: Option<&str>,
) -> Arc<dyn PublicGroupStore> {
    match store_type {
        MembershipStoreType::InMemory => Arc::new(InMemoryPublicGroupStore::new()),
        MembershipStoreType::Postgres => {
            let url = database_url
                .expect("DATABASE_URL required when MEMBERSHIP_STORE_TYPE=postgres");
            PostgresPublicGroupStore::connect(url)
                .await
                .expect("Failed to connect Postgres public group store")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(group: &str, nonce: &str) -> PublicMessage {
        PublicMessage {
            id: Uuid::new_v4(),
            group_id: group.to_string(),
            seq: 0,
            sender: "0xalice".to_string(),
            kind: "text".to_string(),
            text: "hi".to_string(),
            shared_post_address: None,
            reply_to: None,
            mentions: vec![],
            nonce: nonce.to_string(),
            client_created_at_ms: 0,
            key_id: vec![1; 32],
            created_at: Utc::now(),
            deleted_at: None,
            deleted_by: None,
            hidden_at: None,
            attachments: vec![],
        }
    }

    fn signature() -> PublicMessageSignature {
        PublicMessageSignature {
            signature: vec![0; 3309],
            public_key: vec![0; 1952],
            multisig_public_key: None,
            member_index: None,
        }
    }

    #[tokio::test]
    async fn in_memory_assigns_seq_and_dedupes_nonce() {
        let store = InMemoryPublicGroupStore::new();
        let group = PublicGroup::new("0xg".into(), "u".into(), "0xalice".into(), "G".into(), Utc::now());
        store.upsert_group(&group).await.unwrap();

        let first = store.insert_message(message("0xg", "n1"), signature()).await.unwrap();
        let second = store.insert_message(message("0xg", "n2"), signature()).await.unwrap();
        let repeat = store.insert_message(message("0xg", "n1"), signature()).await.unwrap();
        assert_eq!(first.message.seq, 1);
        assert_eq!(second.message.seq, 2);
        assert!(!repeat.created);
        assert_eq!(repeat.message.id, first.message.id);

        let page = store.list_messages("0xg", None, None, 1).await.unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].seq, 2);
        let older = store.list_messages("0xg", Some(2), None, 10).await.unwrap();
        assert_eq!(older.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![1]);
        let newer = store.list_messages("0xg", None, Some(1), 10).await.unwrap();
        assert_eq!(newer.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![2]);
    }

    #[tokio::test]
    async fn in_memory_rejects_unknown_group_and_keeps_order_on_upsert() {
        let store = InMemoryPublicGroupStore::new();
        assert!(matches!(
            store.insert_message(message("0xnone", "n"), signature()).await,
            Err(StorageError::GroupNotFound(_))
        ));

        let mut group = PublicGroup::new("0xg".into(), "u".into(), "0xa".into(), "G".into(), Utc::now());
        store.upsert_group(&group).await.unwrap();
        store.insert_message(message("0xg", "n"), signature()).await.unwrap();
        group.name = "Renamed".into();
        store.upsert_group(&group).await.unwrap();
        let groups = store.load_groups().await.unwrap();
        assert_eq!(groups[0].last_order, 1);
        assert_eq!(groups[0].name, "Renamed");
    }

    #[tokio::test]
    async fn in_memory_soft_delete() {
        let store = InMemoryPublicGroupStore::new();
        let group = PublicGroup::new("0xg".into(), "u".into(), "0xa".into(), "G".into(), Utc::now());
        store.upsert_group(&group).await.unwrap();
        let inserted = store.insert_message(message("0xg", "n"), signature()).await.unwrap();
        let deleted = store.delete_message(inserted.message.id, "0xmod").await.unwrap().unwrap();
        assert!(deleted.deleted_at.is_some());
        assert_eq!(deleted.deleted_by.as_deref(), Some("0xmod"));
        assert!(store.delete_message(Uuid::new_v4(), "0xmod").await.unwrap().is_none());
    }

    fn attachment_ref(mime: &str) -> crate::models::PublicAttachmentRef {
        crate::models::PublicAttachmentRef {
            id: Uuid::new_v4(),
            mime_type: mime.to_string(),
            size: 10,
            hash: "h".to_string(),
            width: None,
            height: None,
        }
    }

    #[tokio::test]
    async fn in_memory_lists_media_by_kind_newest_first() {
        let store = InMemoryPublicGroupStore::new();
        let group = PublicGroup::new("0xg".into(), "u".into(), "0xa".into(), "G".into(), Utc::now());
        store.upsert_group(&group).await.unwrap();
        let mut photo = message("0xg", "1");
        photo.attachments = vec![attachment_ref("image/jpeg")];
        let photo = store.insert_message(photo, signature()).await.unwrap().message;
        store.insert_message(message("0xg", "2"), signature()).await.unwrap();
        let mut gif = message("0xg", "3");
        gif.text = "lol https://media.giphy.com/media/abc/200w.gif#w=200&h=150".to_string();
        let gif = store.insert_message(gif, signature()).await.unwrap().message;
        let mut video = message("0xg", "4");
        video.attachments = vec![attachment_ref("video/mp4")];
        let video = store.insert_message(video, signature()).await.unwrap().message;
        let mut gone = message("0xg", "5");
        gone.attachments = vec![attachment_ref("image/png")];
        let gone = store.insert_message(gone, signature()).await.unwrap().message;
        store.delete_message(gone.id, "0xa").await.unwrap();

        let all = store.list_media_messages("0xg", &[], None, 10).await.unwrap();
        let ids: Vec<Uuid> = all.iter().map(|m| m.id).collect();
        assert_eq!(ids, vec![video.id, gif.id, photo.id]);

        let gifs = store.list_media_messages("0xg", &[PublicMediaKind::Gif], None, 10).await.unwrap();
        assert_eq!(gifs.len(), 1);
        let pieces = media_pieces(&gifs[0], &[PublicMediaKind::Gif]);
        assert_eq!(pieces[0].gif_url.as_deref(), Some("https://media.giphy.com/media/abc/200w.gif#w=200&h=150"));

        let older = store.list_media_messages("0xg", &[], Some(gif.seq), 10).await.unwrap();
        assert_eq!(older.iter().map(|m| m.id).collect::<Vec<_>>(), vec![photo.id]);
    }

    #[tokio::test]
    async fn in_memory_reactions_toggle_and_summarize() {
        let store = InMemoryPublicGroupStore::new();
        let group = PublicGroup::new("0xg".into(), "u".into(), "0xa".into(), "G".into(), Utc::now());
        store.upsert_group(&group).await.unwrap();
        let msg = store.insert_message(message("0xg", "1"), signature()).await.unwrap().message;

        assert!(store.set_reaction(&msg, "0xB", "\u{2764}\u{fe0f}", true).await.unwrap());
        assert!(!store.set_reaction(&msg, "0xb", "\u{2764}\u{fe0f}", true).await.unwrap());
        assert!(store.set_reaction(&msg, "0xc", "\u{2764}\u{fe0f}", true).await.unwrap());
        assert!(store.set_reaction(&msg, "0xb", "\u{1f525}", true).await.unwrap());
        assert_eq!(store.count_reactions_by(msg.id, "0xB").await.unwrap(), 2);

        let summaries = store.reaction_summaries(&[msg.id], Some("0xb"), &[]).await.unwrap();
        let list = &summaries[&msg.id];
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].emoji, "\u{2764}\u{fe0f}");
        assert_eq!(list[0].count, 2);
        assert_eq!(list[0].reactors.first().map(String::as_str), Some("0xb"));
        assert_eq!(list[1].count, 1);

        assert!(store.set_reaction(&msg, "0xb", "\u{1f525}", false).await.unwrap());
        assert!(!store.set_reaction(&msg, "0xb", "\u{1f525}", false).await.unwrap());
        let summaries = store.reaction_summaries(&[msg.id], None, &[]).await.unwrap();
        assert_eq!(summaries[&msg.id].len(), 1);
    }

    #[tokio::test]
    async fn in_memory_excludes_blocked_senders_and_reactors() {
        let store = InMemoryPublicGroupStore::new();
        let group = PublicGroup::new("0xg".into(), "u".into(), "0xa".into(), "G".into(), Utc::now());
        store.upsert_group(&group).await.unwrap();
        for (nonce, sender) in [("1", "0xspam"), ("2", "0xfriend")] {
            let mut m = message("0xg", nonce);
            m.sender = sender.into();
            m.mentions = vec!["0xme".into()];
            store.insert_message(m, signature()).await.unwrap();
        }
        let blocked = vec!["0xspam".to_string()];
        assert_eq!(store.count_addressed_after("0xg", "0xme", 0, 100, &[]).await.unwrap(), 2);
        assert_eq!(store.count_addressed_after("0xg", "0xme", 0, 100, &blocked).await.unwrap(), 1);

        let msg = store.insert_message(message("0xg", "3"), signature()).await.unwrap().message;
        store.set_reaction(&msg, "0xspam", "\u{1f525}", true).await.unwrap();
        store.set_reaction(&msg, "0xspam", "\u{2764}\u{fe0f}", true).await.unwrap();
        store.set_reaction(&msg, "0xfriend", "\u{2764}\u{fe0f}", true).await.unwrap();
        let summaries = store.reaction_summaries(&[msg.id], None, &blocked).await.unwrap();
        let list = &summaries[&msg.id];
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].emoji, "\u{2764}\u{fe0f}");
        assert_eq!(list[0].count, 1);
        assert_eq!(list[0].reactors, vec!["0xfriend".to_string()]);
    }

    #[test]
    fn reaction_emoji_validation() {
        use crate::models::valid_reaction_emoji;
        assert!(valid_reaction_emoji("\u{1f44d}"));
        assert!(valid_reaction_emoji("\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}"));
        assert!(valid_reaction_emoji("1\u{fe0f}\u{20e3}"));
        assert!(!valid_reaction_emoji(""));
        assert!(!valid_reaction_emoji("hi"));
        assert!(!valid_reaction_emoji("\u{1f44d} \u{1f44d}"));
        assert!(!valid_reaction_emoji("123"));
        assert!(!valid_reaction_emoji(&"\u{1f44d}".repeat(20)));
    }
}
