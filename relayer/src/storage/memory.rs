//! In-memory storage implementation for in-memory storage of messages and attachments.

use async_trait::async_trait;
use chrono::Utc;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::RwLock;
use uuid::Uuid;

use crate::models::{
    Attachment, ConversationPreferences, ConversationPreferencesPatch, ConversationReport,
    EncryptedBlobRecord, GroupActivity, Message, PaidEscrowRecord, PushTokenRecord,
    ReceiptStateResponse, SyncStatus,
};

use super::adapter::{PutUserReadStateResult, StorageAdapter, StorageError, StorageResult};

/// In-memory storage backend using HashMaps protected by RwLock for thread-safety.
/// RwLock allows either many readers OR one writer at a time
/// Thread-safe for concurrent access. Data is lost on restart.
///
/// Lock ordering: always acquire `messages` before `nonces` to prevent deadlocks.
pub struct InMemoryStorage {
    /// All messages indexed by ID
    messages: RwLock<HashMap<Uuid, Message>>,
    /// Tracks the highest order number per group
    group_orders: RwLock<HashMap<String, i64>>,
    /// All message nonces for O(1) duplicate detection
    nonces: RwLock<HashSet<Vec<u8>>>,
    /// Pinned on-chain sequence numbers per group.
    pins_by_group: RwLock<HashMap<String, BTreeSet<i64>>>,
    /// Delivery watermark per `(group_id, member_address) )`.
    delivered_watermarks: RwLock<HashMap<(String, String), u64>>,
    read_watermarks: RwLock<HashMap<(String, String), u64>>,
    user_read_states: RwLock<HashMap<String, EncryptedBlobRecord>>,
    push_tokens: RwLock<HashMap<(String, String), PushTokenRecord>>,
    presence: RwLock<HashMap<String, chrono::DateTime<chrono::Utc>>>,
    last_active: RwLock<HashMap<String, chrono::DateTime<chrono::Utc>>>,
    /// On-chain paid DM escrows keyed by `(group_id, seq)`.
    paid_escrows: RwLock<HashMap<(String, i64), PaidEscrowRecord>>,
    /// Per-member conversation prefs keyed by `(group_id, wallet)`.
    conversation_preferences: RwLock<HashMap<(String, String), ConversationPreferences>>,
    wallet_privacy: RwLock<HashMap<String, crate::models::WalletPrivacyPrefs>>,
    /// Metadata-only conversation reports. No message content.
    conversation_reports: RwLock<Vec<ConversationReport>>,
    /// v2 encrypted-event pushes: (group_id, wallet, event_id, event_order, sender, at).
    event_notifications:
        RwLock<Vec<(String, String, Uuid, i64, String, chrono::DateTime<chrono::Utc>)>>,
}

impl InMemoryStorage {
    pub fn new() -> Self {
        Self {
            messages: RwLock::new(HashMap::new()),
            group_orders: RwLock::new(HashMap::new()),
            nonces: RwLock::new(HashSet::new()),
            pins_by_group: RwLock::new(HashMap::new()),
            delivered_watermarks: RwLock::new(HashMap::new()),
            read_watermarks: RwLock::new(HashMap::new()),
            user_read_states: RwLock::new(HashMap::new()),
            push_tokens: RwLock::new(HashMap::new()),
            presence: RwLock::new(HashMap::new()),
            last_active: RwLock::new(HashMap::new()),
            paid_escrows: RwLock::new(HashMap::new()),
            conversation_preferences: RwLock::new(HashMap::new()),
            wallet_privacy: RwLock::new(HashMap::new()),
            conversation_reports: RwLock::new(Vec::new()),
            event_notifications: RwLock::new(Vec::new()),
        }
    }

    /// Gets the next order number for a specific group (auto-increment)
    fn next_order(&self, group_id: &str) -> StorageResult<i64> {
        let mut orders = self
            .group_orders
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let next = orders.get(group_id).map(|o| o + 1).unwrap_or(1); // Look up current max order for this group, add 1, store the new max
        orders.insert(group_id.to_string(), next);
        Ok(next)
    }
}

impl Default for InMemoryStorage {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl StorageAdapter for InMemoryStorage {
    async fn health_check(&self) -> StorageResult<()> {
        Ok(())
    }

    async fn create_message(&self, mut message: Message) -> StorageResult<Message> {
        // Assign next order for the group
        let order = self.next_order(&message.group_id)?;
        message.set_order(order);

        let mut messages = self
            .messages
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;

        // Check for duplicate ID
        if messages.contains_key(&message.id) {
            return Err(StorageError::DuplicateId(message.id));
        }

        if let Some(key) = message.idempotency_key.as_deref() {
            if messages
                .values()
                .any(|m| m.idempotency_key.as_deref() == Some(key))
            {
                return Err(StorageError::DuplicateIdempotencyKey);
            }
        }

        // O(1) nonce duplicate check via HashSet
        let mut nonces = self
            .nonces
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        if nonces.contains(&message.nonce) {
            return Err(StorageError::DuplicateNonce);
        }

        nonces.insert(message.nonce.clone());
        messages.insert(message.id, message.clone());

        Ok(message)
    }

    async fn get_message(&self, id: Uuid) -> StorageResult<Message> {
        let messages = self
            .messages
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        messages.get(&id).cloned().ok_or(StorageError::NotFound(id))
    }

    async fn get_message_by_idempotency_key(
        &self,
        idempotency_key: &str,
    ) -> StorageResult<Option<Message>> {
        let messages = self
            .messages
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        Ok(messages
            .values()
            .find(|m| m.idempotency_key.as_deref() == Some(idempotency_key))
            .cloned())
    }

    async fn get_messages_by_group(
        &self,
        group_id: &str,
        after_order: Option<i64>,
        before_order: Option<i64>,
        limit: usize,
    ) -> StorageResult<Vec<Message>> {
        let messages = self
            .messages
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;

        let mut filtered: Vec<Message> = messages
            .values()
            .filter(|m| m.group_id == group_id)
            .filter(|m| {
                let order = m.order.unwrap_or(0);
                // Apply both after_order and before_order filters together
                // after_order: exclusive lower bound (order > after_order)
                // before_order: exclusive upper bound (order < before_order)
                match (after_order, before_order) {
                    (Some(after), Some(before)) => order > after && order < before,
                    (Some(after), None) => order > after,
                    (None, Some(before)) => order < before,
                    (None, None) => true,
                }
            })
            .cloned()
            .collect();

        // Sort by order ascending
        filtered.sort_by_key(|m| m.order.unwrap_or(0));

        // Newest window when scrolling up or on initial load; oldest-first when after_order set
        if after_order.is_none() {
            if filtered.len() > limit {
                let start = filtered.len() - limit;
                filtered = filtered.split_off(start);
            }
        } else if filtered.len() > limit {
            filtered.truncate(limit);
        }

        Ok(filtered)
    }

    async fn update_message(
        &self,
        id: Uuid,
        encrypted_msg: Vec<u8>,
        nonce: Vec<u8>,
        key_version: i64,
        attachments: Vec<Attachment>,
        signature: Vec<u8>,
        signature_version: i16,
        public_key: Vec<u8>,
    ) -> StorageResult<Message> {
        let mut messages = self
            .messages
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;

        let message = messages.get_mut(&id).ok_or(StorageError::NotFound(id))?;

        // Check new nonce isn't already used by another message
        let mut nonces = self
            .nonces
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        if message.nonce != nonce && nonces.contains(&nonce) {
            return Err(StorageError::DuplicateNonce);
        }
        // Swap old nonce for new one in the set
        nonces.remove(&message.nonce);
        nonces.insert(nonce.clone());

        message.update_content(
            encrypted_msg,
            nonce,
            key_version,
            attachments,
            signature,
            signature_version,
            public_key,
        );

        Ok(message.clone())
    }

    async fn update_message_metadata_trusted(
        &self,
        id: Uuid,
        patch: serde_json::Value,
        allowed_from_status: &[&str],
    ) -> StorageResult<Option<Message>> {
        let mut messages = self
            .messages
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let message = messages.get_mut(&id).ok_or(StorageError::NotFound(id))?;

        use crate::models::MessageKind;
        if !matches!(
            message.kind,
            MessageKind::TokenTransfer | MessageKind::RequestPayment
        ) {
            return Ok(None);
        }
        let current = message
            .metadata
            .as_ref()
            .and_then(|m| m.get("status"))
            .and_then(|s| s.as_str());
        if !current.is_some_and(|s| allowed_from_status.contains(&s)) {
            return Ok(None);
        }
        let mut merged = message
            .metadata
            .clone()
            .unwrap_or_else(|| serde_json::json!({}));
        if let (Some(dst), Some(src)) = (merged.as_object_mut(), patch.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        message.metadata = Some(merged);
        message.updated_at = Utc::now();
        if matches!(message.sync_status, SyncStatus::Synced | SyncStatus::Updated) {
            message.sync_status = SyncStatus::UpdatePending;
        }
        Ok(Some(message.clone()))
    }

    async fn list_token_transfers_by_digest(&self, digest: &str) -> StorageResult<Vec<Message>> {
        let messages = self
            .messages
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        Ok(messages
            .values()
            .filter(|m| {
                m.kind == crate::models::MessageKind::TokenTransfer
                    && m.metadata
                        .as_ref()
                        .and_then(|v| v.get("digest"))
                        .and_then(|v| v.as_str())
                        == Some(digest)
            })
            .cloned()
            .collect())
    }

    async fn list_pending_token_transfers(
        &self,
        older_than: chrono::DateTime<chrono::Utc>,
        limit: usize,
    ) -> StorageResult<Vec<Message>> {
        let messages = self
            .messages
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let mut out: Vec<Message> = messages
            .values()
            .filter(|m| {
                m.kind == crate::models::MessageKind::TokenTransfer
                    && m.created_at < older_than
                    && m.metadata
                        .as_ref()
                        .and_then(|v| v.get("status"))
                        .and_then(|v| v.as_str())
                        == Some("pending")
            })
            .cloned()
            .collect();
        out.sort_by_key(|m| m.created_at);
        out.truncate(limit);
        Ok(out)
    }

    async fn delete_message(&self, id: Uuid) -> StorageResult<Message> {
        let mut messages = self
            .messages
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;

        let message = messages.get_mut(&id).ok_or(StorageError::NotFound(id))?;

        message.mark_for_deletion();

        Ok(message.clone())
    }

    async fn update_sync_status(
        &self,
        id: Uuid,
        status: SyncStatus,
        quilt_patch_id: Option<String>,
    ) -> StorageResult<Message> {
        let mut messages = self
            .messages
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;

        let message = messages.get_mut(&id).ok_or(StorageError::NotFound(id))?;

        message.sync_status = status;
        message.updated_at = Utc::now();
        if let Some(patch_id) = quilt_patch_id {
            message.quilt_patch_id = Some(patch_id);
        }

        Ok(message.clone())
    }
    async fn get_messages_by_sync_status(
        &self,
        status: SyncStatus,
        limit: usize,
    ) -> StorageResult<Vec<Message>> {
        let messages = self
            .messages
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;

        let filtered: Vec<Message> = messages
            .values()
            .filter(|m| m.sync_status == status)
            .take(limit)
            .cloned()
            .collect();

        Ok(filtered)
    }

    async fn record_paid_escrow(&self, escrow: PaidEscrowRecord) -> StorageResult<()> {
        let mut escrows = self
            .paid_escrows
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        escrows.insert((escrow.group_id.clone(), escrow.seq), escrow);
        Ok(())
    }

    async fn has_paid_escrow(
        &self,
        group_id: &str,
        payer: &str,
        recipient: &str,
        min_amount: i64,
        validity: Option<crate::storage::PaidEscrowValidityFilter>,
    ) -> StorageResult<bool> {
        let escrows = self
            .paid_escrows
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        Ok(escrows.values().any(|e| {
            e.group_id == group_id
                && e.payer == payer
                && e.recipient == recipient
                && e.amount >= min_amount
                && validity.map_or(true, |v| v.is_valid(e.created_at_ms))
        }))
    }

    async fn latest_paid_escrow_amount(
        &self,
        group_id: &str,
        payer: &str,
        recipient: &str,
        validity: Option<crate::storage::PaidEscrowValidityFilter>,
    ) -> StorageResult<Option<i64>> {
        let escrows = self
            .paid_escrows
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        Ok(escrows
            .values()
            .filter(|e| {
                e.group_id == group_id
                    && e.payer == payer
                    && e.recipient == recipient
                    && validity.map_or(true, |v| v.is_valid(e.created_at_ms))
            })
            .max_by_key(|e| e.seq)
            .map(|e| e.amount))
    }

    async fn has_message_from(&self, group_id: &str, sender: &str) -> StorageResult<bool> {
        let messages = self
            .messages
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        Ok(messages.values().any(|m| {
            m.group_id == group_id
                && m.sender_wallet_addr == sender
                && !matches!(
                    m.kind,
                    crate::models::MessageKind::System | crate::models::MessageKind::Commit
                )
        }))
    }

    async fn get_group_activity(
        &self,
        group_id: &str,
        after_order: i64,
        viewer: &str,
    ) -> StorageResult<GroupActivity> {
        use crate::models::{MessageKind, SystemType};

        let messages = self
            .messages
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;

        let mut latest_order = 0i64;
        let mut human = 0i64;
        let mut own = 0i64;
        let mut other_system = 0i64;
        let mut has_join = false;
        let mut latest_activity_ms: Option<i64> = None;
        for m in messages.values().filter(|m| m.group_id == group_id) {
            let order = m.order.unwrap_or(0);
            latest_order = latest_order.max(order);
            if m.kind != MessageKind::Commit {
                let ms = m.created_at.timestamp_millis();
                latest_activity_ms = Some(latest_activity_ms.map_or(ms, |v| v.max(ms)));
            }
            let deleted = matches!(
                m.sync_status,
                SyncStatus::DeletePending | SyncStatus::Deleted
            );
            if order <= after_order || deleted {
                continue;
            }
            if m.kind.is_control() {
                // Encrypted reactions / edits / deletes are not unread messages.
                continue;
            }
            if m.kind == MessageKind::System {
                if m.system_type == Some(SystemType::MemberJoined) {
                    has_join = true;
                } else if !m.system_type.is_some_and(SystemType::is_escrow) {
                    other_system += 1;
                }
            } else if m.sender_wallet_addr == viewer {
                own += 1;
            } else {
                human += 1;
            }
        }

        // Joins collapse to one unread when there is no human tip yet.
        let join_pending = if has_join && human + own == 0 { 1 } else { 0 };
        let unread_count = human + other_system + join_pending;

        Ok(GroupActivity {
            latest_order,
            unread_count,
            latest_activity_ms,
        })
    }

    async fn record_event_notifications(
        &self,
        group_id: &str,
        event_id: Uuid,
        event_order: i64,
        sender: &str,
        wallets: &[String],
    ) -> StorageResult<()> {
        let mut rows = self
            .event_notifications
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let now = chrono::Utc::now();
        for wallet in wallets {
            if !rows.iter().any(|r| r.2 == event_id && &r.1 == wallet) {
                rows.push((group_id.to_string(), wallet.clone(), event_id, event_order, sender.to_string(), now));
            }
        }
        Ok(())
    }

    async fn get_reaction_activity(
        &self,
        group_id: &str,
        viewer: &str,
        after: chrono::DateTime<chrono::Utc>,
    ) -> StorageResult<crate::models::ReactionActivity> {
        let rows = self
            .event_notifications
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let mine: Vec<_> = rows
            .iter()
            .filter(|r| r.0 == group_id && r.1.eq_ignore_ascii_case(viewer))
            .collect();
        let unread_count = mine.iter().filter(|r| r.5 > after).count() as i64;
        let latest = mine.iter().max_by_key(|r| r.5).map(|r| crate::models::LatestReaction {
            member: r.4.clone(),
            emoji: String::new(),
            chain_seq: r.3,
            message_id: r.2,
            message_kind: "event".to_string(),
            message_sender: viewer.to_string(),
            created_at_ms: r.5.timestamp_millis(),
        });
        Ok(crate::models::ReactionActivity { unread_count, latest })
    }

    async fn set_pin_for_seq(&self, group_id: &str, chain_seq: i64, on: bool) -> StorageResult<()> {
        let mut pins = self
            .pins_by_group
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let set = pins.entry(group_id.to_string()).or_default();
        if on {
            set.insert(chain_seq);
        } else {
            set.remove(&chain_seq);
        }
        Ok(())
    }

    async fn list_pins(&self, group_id: &str) -> StorageResult<Vec<i64>> {
        let pins = self
            .pins_by_group
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let mut v: Vec<i64> = pins
            .get(group_id)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default();
        v.sort_unstable();
        Ok(v)
    }

    async fn advance_member_receipts(
        &self,
        group_id: &str,
        member: &str,
        delivered_upto: Option<u64>,
        read_upto: Option<u64>,
    ) -> StorageResult<Option<crate::models::MemberReceipt>> {
        if delivered_upto.is_none() && read_upto.is_none() {
            return Ok(None);
        }
        let tip = self
            .get_group_activity(group_id, 0, "")
            .await?
            .latest_order
            .max(0) as u64;
        let clamp = |v: u64| v.min(tip);
        let key = (group_id.to_string(), member.to_string());

        let mut dmap = self
            .delivered_watermarks
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let mut rmap = self
            .read_watermarks
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;

        let cur_d = dmap.get(&key).copied().unwrap_or(0);
        let cur_r = rmap.get(&key).copied().unwrap_or(0);
        let mut next_d = cur_d;
        let mut next_r = cur_r;
        if let Some(d) = delivered_upto.map(clamp) {
            next_d = next_d.max(d);
        }
        if let Some(r) = read_upto.map(clamp) {
            next_r = next_r.max(r);
        }
        next_d = next_d.max(next_r);
        if next_d == cur_d && next_r == cur_r {
            return Ok(None);
        }
        dmap.insert(key.clone(), next_d);
        rmap.insert(key, next_r);
        Ok(Some(crate::models::MemberReceipt {
            member: member.to_string(),
            delivered_upto: next_d,
            read_upto: next_r,
        }))
    }

    async fn list_group_receipts(
        &self,
        group_id: &str,
    ) -> StorageResult<Vec<crate::models::MemberReceipt>> {
        let d = self
            .delivered_watermarks
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let r = self
            .read_watermarks
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let mut members: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for (g, m) in d.keys() {
            if g == group_id {
                members.insert(m.clone());
            }
        }
        for (g, m) in r.keys() {
            if g == group_id {
                members.insert(m.clone());
            }
        }
        Ok(members
            .into_iter()
            .map(|member| {
                let key = (group_id.to_string(), member.clone());
                crate::models::MemberReceipt {
                    member,
                    delivered_upto: d.get(&key).copied().unwrap_or(0),
                    read_upto: r.get(&key).copied().unwrap_or(0),
                }
            })
            .collect())
    }

    async fn get_receipt_state(
        &self,
        group_id: &str,
        member: &str,
    ) -> StorageResult<ReceiptStateResponse> {
        let d = self
            .delivered_watermarks
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let r = self
            .read_watermarks
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let key = (group_id.to_string(), member.to_string());
        Ok(ReceiptStateResponse {
            delivered_upto: d.get(&key).copied(),
            read_upto: r.get(&key).copied(),
        })
    }

    async fn get_conversation_preferences(
        &self,
        group_id: &str,
        wallet: &str,
    ) -> StorageResult<Option<ConversationPreferences>> {
        let map = self
            .conversation_preferences
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        Ok(map
            .get(&(group_id.to_string(), wallet.to_string()))
            .cloned())
    }

    async fn upsert_conversation_preferences(
        &self,
        group_id: &str,
        wallet: &str,
        patch: ConversationPreferencesPatch,
    ) -> StorageResult<ConversationPreferences> {
        let mut map = self
            .conversation_preferences
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let key = (group_id.to_string(), wallet.to_string());
        let current = map
            .get(&key)
            .cloned()
            .unwrap_or_else(ConversationPreferences::defaults);
        let had_row = map.contains_key(&key);
        let next = ConversationPreferences {
            notification_mode: patch.notification_mode.unwrap_or(current.notification_mode),
            receipt_mode: patch.receipt_mode.unwrap_or(current.receipt_mode),
            hide_online_presence: patch
                .hide_online_presence
                .unwrap_or(current.hide_online_presence),
            archived: patch.archived.unwrap_or(current.archived),
            version: if had_row {
                current.version.saturating_add(1)
            } else {
                1
            },
        };
        map.insert(key, next.clone());
        Ok(next)
    }

    async fn list_archived_groups(&self, wallet: &str) -> StorageResult<Vec<String>> {
        let map = self
            .conversation_preferences
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let mut groups: Vec<String> = map
            .iter()
            .filter(|((_, w), prefs)| w == wallet && prefs.archived)
            .map(|((group, _), _)| group.clone())
            .collect();
        groups.sort();
        Ok(groups)
    }

    async fn unarchive_for_new_message(
        &self,
        group_id: &str,
        sender: &str,
    ) -> StorageResult<Vec<String>> {
        let mut map = self
            .conversation_preferences
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let mut wallets = Vec::new();
        for ((group, wallet), prefs) in map.iter_mut() {
            if group == group_id
                && !wallet.eq_ignore_ascii_case(sender)
                && prefs.archived
                && prefs.notification_mode != "none"
            {
                prefs.archived = false;
                prefs.version = prefs.version.saturating_add(1);
                wallets.push(wallet.clone());
            }
        }
        Ok(wallets)
    }

    async fn list_wallets_with_notification_mode(
        &self,
        group_id: &str,
        mode: &str,
    ) -> StorageResult<Vec<String>> {
        let map = self
            .conversation_preferences
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        Ok(map
            .iter()
            .filter(|((group, _), prefs)| group == group_id && prefs.notification_mode == mode)
            .map(|((_, wallet), _)| wallet.clone())
            .collect())
    }

    async fn list_hidden_presence(
        &self,
        group_id: &str,
        wallets: &[String],
    ) -> StorageResult<std::collections::HashSet<String>> {
        let map = self
            .conversation_preferences
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let global = self
            .wallet_privacy
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        Ok(wallets
            .iter()
            .filter(|wallet| {
                global
                    .get(&wallet.to_ascii_lowercase())
                    .is_some_and(|prefs| prefs.hide_online_presence)
                    || map
                        .get(&(group_id.to_string(), (*wallet).clone()))
                        .is_some_and(|prefs| prefs.hide_online_presence)
            })
            .cloned()
            .collect())
    }

    async fn get_wallet_privacy_prefs(
        &self,
        wallet: &str,
    ) -> StorageResult<crate::models::WalletPrivacyPrefs> {
        let map = self
            .wallet_privacy
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        Ok(map.get(&wallet.to_ascii_lowercase()).copied().unwrap_or_default())
    }

    async fn set_wallet_privacy_prefs(
        &self,
        wallet: &str,
        prefs: crate::models::WalletPrivacyPrefs,
    ) -> StorageResult<()> {
        let mut map = self
            .wallet_privacy
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        map.insert(wallet.to_ascii_lowercase(), prefs);
        Ok(())
    }

    async fn list_notification_modes(
        &self,
        group_id: &str,
        wallets: &[String],
    ) -> StorageResult<HashMap<String, String>> {
        if wallets.is_empty() {
            return Ok(HashMap::new());
        }
        let map = self
            .conversation_preferences
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let mut out = HashMap::new();
        for wallet in wallets {
            if let Some(prefs) = map.get(&(group_id.to_string(), wallet.clone())) {
                out.insert(wallet.clone(), prefs.notification_mode.clone());
            }
        }
        Ok(out)
    }

    async fn get_user_read_state(
        &self,
        wallet: &str,
    ) -> StorageResult<Option<EncryptedBlobRecord>> {
        let states = self
            .user_read_states
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        Ok(states.get(wallet).cloned())
    }

    async fn put_user_read_state(
        &self,
        wallet: &str,
        encrypted_blob: Vec<u8>,
        expected_version: Option<u64>,
    ) -> StorageResult<PutUserReadStateResult> {
        let mut states = self
            .user_read_states
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;

        let current_version = states.get(wallet).map(|r| r.blob_version);

        // CAS check: only when the caller supplied an expectation AND a row
        // exists. Rows are never deleted, so "expected but absent" only occurs
        // for odd client state — treat it as a create.
        if let (Some(expected), Some(current)) = (expected_version, current_version) {
            if expected != current {
                return Ok(PutUserReadStateResult::Conflict {
                    current: states.get(wallet).cloned().expect("checked above"),
                });
            }
        }

        let blob_version = current_version.unwrap_or(0) + 1;
        states.insert(
            wallet.to_string(),
            EncryptedBlobRecord {
                encrypted_blob,
                blob_version,
                updated_at: Utc::now(),
            },
        );
        Ok(PutUserReadStateResult::Stored { blob_version })
    }

    async fn upsert_push_token(&self, record: PushTokenRecord) -> StorageResult<()> {
        let mut tokens = self
            .push_tokens
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        tokens.retain(|(wallet, token), existing| {
            if *token == record.token {
                return *wallet == record.wallet;
            }
            !(*wallet == record.wallet
                && record.device_id.is_some()
                && existing.device_id == record.device_id)
        });
        tokens.insert((record.wallet.clone(), record.token.clone()), record);
        Ok(())
    }

    async fn delete_push_token(&self, wallet: &str, token: &str) -> StorageResult<()> {
        let mut tokens = self
            .push_tokens
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        tokens.remove(&(wallet.to_string(), token.to_string()));
        Ok(())
    }

    async fn list_push_tokens_for_wallet(
        &self,
        wallet: &str,
    ) -> StorageResult<Vec<PushTokenRecord>> {
        let tokens = self
            .push_tokens
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        Ok(tokens
            .values()
            .filter(|t| t.wallet == wallet)
            .cloned()
            .collect())
    }

    async fn list_push_tokens_for_wallets(
        &self,
        wallets: &[String],
    ) -> StorageResult<HashMap<String, Vec<PushTokenRecord>>> {
        if wallets.is_empty() {
            return Ok(HashMap::new());
        }
        let wallet_set: HashSet<&str> = wallets.iter().map(String::as_str).collect();
        let tokens = self
            .push_tokens
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let mut out: HashMap<String, Vec<PushTokenRecord>> = HashMap::new();
        for token in tokens.values() {
            if wallet_set.contains(token.wallet.as_str()) {
                out.entry(token.wallet.clone())
                    .or_default()
                    .push(token.clone());
            }
        }
        Ok(out)
    }

    async fn update_presence(&self, wallet: &str) -> StorageResult<()> {
        let mut presence = self
            .presence
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        let now = Utc::now();
        presence.insert(wallet.to_string(), now);
        drop(presence);
        self.last_active
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?
            .insert(wallet.to_string(), now);
        Ok(())
    }

    async fn get_last_active(
        &self,
        wallet: &str,
    ) -> StorageResult<Option<chrono::DateTime<chrono::Utc>>> {
        let last_active = self
            .last_active
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        Ok(last_active.get(wallet).copied())
    }

    async fn clear_presence(&self, wallet: &str) -> StorageResult<()> {
        let mut presence = self
            .presence
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        presence.remove(wallet);
        Ok(())
    }

    async fn get_presence_last_seen(
        &self,
        wallet: &str,
    ) -> StorageResult<Option<chrono::DateTime<chrono::Utc>>> {
        let presence = self
            .presence
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        Ok(presence.get(wallet).copied())
    }

    async fn get_presence_last_seen_for_wallets(
        &self,
        wallets: &[String],
    ) -> StorageResult<HashMap<String, chrono::DateTime<chrono::Utc>>> {
        if wallets.is_empty() {
            return Ok(HashMap::new());
        }
        let wallet_set: HashSet<&str> = wallets.iter().map(String::as_str).collect();
        let presence = self
            .presence
            .read()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        Ok(presence
            .iter()
            .filter(|(wallet, _)| wallet_set.contains(wallet.as_str()))
            .map(|(wallet, last_seen)| (wallet.clone(), *last_seen))
            .collect())
    }

    async fn insert_conversation_report(&self, report: ConversationReport) -> StorageResult<()> {
        let mut reports = self
            .conversation_reports
            .write()
            .map_err(|e| StorageError::OperationFailed(format!("Lock poisoned: {}", e)))?;
        reports.push(report);
        Ok(())
    }

    async fn notify_realtime_event(&self, _payload_json: &str) -> StorageResult<()> {
        // Single-instance in-memory deployments publish inline; nothing to do.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Message, SystemType};
    use chrono::Utc;

    fn unique_nonce(i: u8) -> Vec<u8> {
        let mut nonce = vec![0u8; 12];
        nonce[0] = i;
        nonce
    }

    #[tokio::test]
    async fn test_create_message_assigns_order() {
        let storage = InMemoryStorage::new();
        let msg = Message::new(
            "group_1".to_string(),
            "0xabc".to_string(),
            vec![1, 2, 3],
            unique_nonce(0),
            0,
            vec![],
            vec![0u8; 64],
            vec![0u8; 33],
        );

        let created = storage.create_message(msg).await.unwrap();

        assert_eq!(created.order, Some(1));
        assert_eq!(created.group_id, "group_1");
    }

    fn sample_message(group_id: &str, nonce_seed: u8) -> Message {
        Message::new(
            group_id.to_string(),
            "0xabc".to_string(),
            vec![1, 2, 3],
            unique_nonce(nonce_seed),
            0,
            vec![],
            vec![0u8; 64],
            vec![0u8; 33],
        )
    }

    #[tokio::test]
    async fn test_get_group_activity_counts_and_boundaries() {
        let storage = InMemoryStorage::new();

        // Empty group: zeros.
        let empty = storage.get_group_activity("group_1", 0, "").await.unwrap();
        assert_eq!(empty.latest_order, 0);
        assert_eq!(empty.unread_count, 0);
        assert_eq!(empty.latest_activity_ms, None);

        for i in 0..4u8 {
            storage
                .create_message(sample_message("group_1", i))
                .await
                .unwrap();
        }
        // Another group's messages must not leak into the count.
        storage
            .create_message(sample_message("group_2", 100))
            .await
            .unwrap();

        let all = storage.get_group_activity("group_1", 0, "").await.unwrap();
        assert_eq!(all.latest_order, 4);
        assert_eq!(all.unread_count, 4);
        assert!(all.latest_activity_ms.is_some());

        // after_order is exclusive: order > 2 leaves orders 3 and 4.
        let after = storage.get_group_activity("group_1", 2, "").await.unwrap();
        assert_eq!(after.latest_order, 4);
        assert_eq!(after.unread_count, 2);

        let own = storage.get_group_activity("group_1", 0, "0xabc").await.unwrap();
        assert_eq!(own.latest_order, 4);
        assert_eq!(own.unread_count, 0);

        // Watermark at (or past) the head: zero unread.
        let head = storage.get_group_activity("group_1", 4, "").await.unwrap();
        assert_eq!(head.unread_count, 0);
        assert_eq!(head.latest_order, 4);
    }

    #[tokio::test]
    async fn test_get_group_activity_excludes_deleted_but_keeps_latest_order() {
        let storage = InMemoryStorage::new();

        let mut ids = Vec::new();
        for i in 0..3u8 {
            let created = storage
                .create_message(sample_message("group_1", i))
                .await
                .unwrap();
            ids.push(created.id);
        }

        // Soft-delete the newest message (order 3).
        storage.delete_message(ids[2]).await.unwrap();

        let activity = storage.get_group_activity("group_1", 0, "").await.unwrap();
        // Order assignment is monotonic — deleted rows keep their slot.
        assert_eq!(activity.latest_order, 3);
        // But deleted messages never count as unread.
        assert_eq!(activity.unread_count, 2);
    }

    #[tokio::test]
    async fn test_get_group_activity_coalesces_member_joined() {
        let storage = InMemoryStorage::new();

        storage
            .create_message(Message::new_system(
                "group_1".into(),
                "0xcreator".into(),
                SystemType::MemberJoined,
                None,
                "tx:0:member_joined".into(),
                Utc::now(),
            ))
            .await
            .unwrap();
        storage
            .create_message(Message::new_system(
                "group_1".into(),
                "0xpeer".into(),
                SystemType::MemberJoined,
                None,
                "tx:1:member_joined".into(),
                Utc::now(),
            ))
            .await
            .unwrap();

        // Invite / join-only: two joins → one unread.
        let joins_only = storage.get_group_activity("group_1", 0, "").await.unwrap();
        assert_eq!(joins_only.latest_order, 2);
        assert_eq!(joins_only.unread_count, 1);

        storage
            .create_message(sample_message("group_1", 10))
            .await
            .unwrap();

        // Beginning of chat: joins + first human → one unread.
        let with_text = storage.get_group_activity("group_1", 0, "").await.unwrap();
        assert_eq!(with_text.latest_order, 3);
        assert_eq!(with_text.unread_count, 1);

        storage
            .create_message(sample_message("group_1", 11))
            .await
            .unwrap();
        let two_text = storage.get_group_activity("group_1", 0, "").await.unwrap();
        assert_eq!(two_text.unread_count, 2);

        // Leave still counts alongside human messages.
        storage
            .create_message(Message::new_system(
                "group_1".into(),
                "0xpeer".into(),
                SystemType::MemberLeft,
                None,
                "tx:2:member_left".into(),
                Utc::now(),
            ))
            .await
            .unwrap();
        let with_leave = storage.get_group_activity("group_1", 0, "").await.unwrap();
        assert_eq!(with_leave.unread_count, 3);
    }

    #[tokio::test]
    async fn test_put_user_read_state_versions_and_cas() {
        let storage = InMemoryStorage::new();

        // First write (no expectation): server assigns version 1.
        let first = storage
            .put_user_read_state("0xw", vec![1], None)
            .await
            .unwrap();
        let PutUserReadStateResult::Stored { blob_version } = first else {
            panic!("expected stored");
        };
        assert_eq!(blob_version, 1);

        // Legacy last-writer-wins (no expected_version): always succeeds, bumps version.
        let lww = storage
            .put_user_read_state("0xw", vec![2], None)
            .await
            .unwrap();
        let PutUserReadStateResult::Stored { blob_version } = lww else {
            panic!("expected stored");
        };
        assert_eq!(blob_version, 2);

        // CAS success: matching expectation.
        let cas_ok = storage
            .put_user_read_state("0xw", vec![3], Some(2))
            .await
            .unwrap();
        let PutUserReadStateResult::Stored { blob_version } = cas_ok else {
            panic!("expected stored");
        };
        assert_eq!(blob_version, 3);

        // CAS conflict: stale expectation returns the current record unchanged.
        let conflict = storage
            .put_user_read_state("0xw", vec![9], Some(2))
            .await
            .unwrap();
        let PutUserReadStateResult::Conflict { current } = conflict else {
            panic!("expected conflict");
        };
        assert_eq!(current.blob_version, 3);
        assert_eq!(current.encrypted_blob, vec![3]);

        // Stored blob was not clobbered by the conflicting write.
        let stored = storage.get_user_read_state("0xw").await.unwrap().unwrap();
        assert_eq!(stored.blob_version, 3);
        assert_eq!(stored.encrypted_blob, vec![3]);
    }

    #[tokio::test]
    async fn test_create_multiple_messages_increments_order() {
        let storage = InMemoryStorage::new();

        let msg1 = Message::new(
            "group_1".to_string(),
            "0xabc".to_string(),
            vec![1],
            unique_nonce(1),
            0,
            vec![],
            vec![0u8; 64],
            vec![0u8; 33],
        );
        let msg2 = Message::new(
            "group_1".to_string(),
            "0xdef".to_string(),
            vec![2],
            unique_nonce(2),
            0,
            vec![],
            vec![0u8; 64],
            vec![0u8; 33],
        );
        let msg3 = Message::new(
            "group_1".to_string(),
            "0x123".to_string(),
            vec![3],
            unique_nonce(3),
            0,
            vec![],
            vec![0u8; 64],
            vec![0u8; 33],
        );

        let created1 = storage.create_message(msg1).await.unwrap();
        let created2 = storage.create_message(msg2).await.unwrap();
        let created3 = storage.create_message(msg3).await.unwrap();

        assert_eq!(created1.order, Some(1));
        assert_eq!(created2.order, Some(2));
        assert_eq!(created3.order, Some(3));
    }

    #[tokio::test]
    async fn test_paid_escrow_upsert_and_lookup() {
        let storage = InMemoryStorage::new();
        let record = crate::models::PaidEscrowRecord {
            group_id: "group_1".to_string(),
            seq: 0,
            payer: "0xpayer".to_string(),
            recipient: "0xrecipient".to_string(),
            amount: 100,
            created_at_ms: 0,
        };

        storage.record_paid_escrow(record.clone()).await.unwrap();
        // Checkpoint replay upserts on (group_id, seq).
        storage.record_paid_escrow(record).await.unwrap();

        assert!(storage
            .has_paid_escrow("group_1", "0xpayer", "0xrecipient", 0, None)
            .await
            .unwrap());
        assert!(storage
            .has_paid_escrow("group_1", "0xpayer", "0xrecipient", 100, None)
            .await
            .unwrap());
        // min_amount above escrowed value does not match.
        assert!(!storage
            .has_paid_escrow("group_1", "0xpayer", "0xrecipient", 101, None)
            .await
            .unwrap());
        // Direction matters.
        assert!(!storage
            .has_paid_escrow("group_1", "0xrecipient", "0xpayer", 0, None)
            .await
            .unwrap());
        // Group scope matters.
        assert!(!storage
            .has_paid_escrow("group_2", "0xpayer", "0xrecipient", 0, None)
            .await
            .unwrap());

        // Latest-amount lookup returns the highest-seq escrow for the pair.
        assert_eq!(
            storage
                .latest_paid_escrow_amount("group_1", "0xpayer", "0xrecipient", None)
                .await
                .unwrap(),
            Some(100)
        );
        storage
            .record_paid_escrow(crate::models::PaidEscrowRecord {
                group_id: "group_1".to_string(),
                seq: 1,
                payer: "0xpayer".to_string(),
                recipient: "0xrecipient".to_string(),
                amount: 250,
                created_at_ms: 1,
            })
            .await
            .unwrap();
        assert_eq!(
            storage
                .latest_paid_escrow_amount("group_1", "0xpayer", "0xrecipient", None)
                .await
                .unwrap(),
            Some(250)
        );
        // Direction matters for the amount lookup too.
        assert_eq!(
            storage
                .latest_paid_escrow_amount("group_1", "0xrecipient", "0xpayer", None)
                .await
                .unwrap(),
            None
        );

        let now_ms = chrono::Utc::now().timestamp_millis();
        let validity = crate::storage::PaidEscrowValidityFilter {
            now_ms,
            payment_expiration_ms: 2_592_000_000,
        };
        // Legacy test fixtures with `created_at_ms: 0` are treated as expired.
        assert!(!storage
            .has_paid_escrow("group_1", "0xpayer", "0xrecipient", 0, Some(validity))
            .await
            .unwrap());
        storage
            .record_paid_escrow(crate::models::PaidEscrowRecord {
                group_id: "group_1".to_string(),
                seq: 2,
                payer: "0xpayer".to_string(),
                recipient: "0xrecipient".to_string(),
                amount: 500,
                created_at_ms: now_ms,
            })
            .await
            .unwrap();
        assert!(storage
            .has_paid_escrow("group_1", "0xpayer", "0xrecipient", 0, Some(validity))
            .await
            .unwrap());
        assert_eq!(
            storage
                .latest_paid_escrow_amount("group_1", "0xpayer", "0xrecipient", Some(validity))
                .await
                .unwrap(),
            Some(500)
        );
    }

    #[tokio::test]
    async fn test_has_message_from_is_per_sender() {
        let storage = InMemoryStorage::new();
        let msg = Message::new(
            "group_1".to_string(),
            "0xalice".to_string(),
            vec![1],
            unique_nonce(42),
            0,
            vec![],
            vec![0u8; 64],
            vec![0u8; 33],
        );
        storage.create_message(msg).await.unwrap();

        assert!(storage
            .has_message_from("group_1", "0xalice")
            .await
            .unwrap());
        // Same group, different sender — their first outbound message is still pending.
        assert!(!storage.has_message_from("group_1", "0xbob").await.unwrap());
        assert!(!storage
            .has_message_from("group_2", "0xalice")
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn test_create_message_rejects_duplicate_nonce() {
        let storage = InMemoryStorage::new();

        let msg1 = Message::new(
            "group_1".to_string(),
            "0xabc".to_string(),
            vec![1],
            unique_nonce(99),
            0,
            vec![],
            vec![0u8; 64],
            vec![0u8; 33],
        );
        let msg2 = Message::new(
            "group_1".to_string(),
            "0xdef".to_string(),
            vec![2],
            unique_nonce(99), // same nonce
            0,
            vec![],
            vec![0u8; 64],
            vec![0u8; 33],
        );

        storage.create_message(msg1).await.unwrap();
        let result = storage.create_message(msg2).await;

        assert!(matches!(result, Err(StorageError::DuplicateNonce)));
    }

    #[tokio::test]
    async fn test_system_message_idempotency_key() {
        let storage = InMemoryStorage::new();
        let key = "txdigest:3:member_joined".to_string();
        let a = Message::new_system(
            "group_1".into(),
            "0xmember".into(),
            SystemType::MemberJoined,
            None,
            key.clone(),
            Utc::now(),
        );
        let b = Message::new_system(
            "group_1".into(),
            "0xmember".into(),
            SystemType::MemberJoined,
            None,
            key,
            Utc::now(),
        );
        let created = storage.create_message(a).await.unwrap();
        assert_eq!(created.order, Some(1));
        let dup = storage.create_message(b).await;
        assert!(matches!(dup, Err(StorageError::DuplicateIdempotencyKey)));
    }

    #[tokio::test]
    async fn test_get_message() {
        let storage = InMemoryStorage::new();
        let msg = Message::new(
            "group_1".to_string(),
            "0xabc".to_string(),
            vec![1],
            unique_nonce(0),
            0,
            vec![],
            vec![0u8; 64],
            vec![0u8; 33],
        );
        let msg_id = msg.id;

        storage.create_message(msg).await.unwrap();
        let fetched = storage.get_message(msg_id).await.unwrap();

        assert_eq!(fetched.id, msg_id);
    }

    #[tokio::test]
    async fn test_get_message_not_found() {
        let storage = InMemoryStorage::new();
        let result = storage.get_message(Uuid::new_v4()).await;

        assert!(matches!(result, Err(StorageError::NotFound(_))));
    }

    #[tokio::test]
    async fn test_get_messages_by_group() {
        let storage = InMemoryStorage::new();

        for i in 0..5 {
            let msg = Message::new(
                "group_1".to_string(),
                format!("0x{}", i),
                vec![i as u8],
                unique_nonce(i as u8),
                0,
                vec![],
                vec![0u8; 64],
                vec![0u8; 33],
            );
            storage.create_message(msg).await.unwrap();
        }

        for i in 0..3 {
            let msg = Message::new(
                "group_2".to_string(),
                format!("0x{}", i),
                vec![i as u8],
                unique_nonce(10 + i as u8),
                0,
                vec![],
                vec![0u8; 64],
                vec![0u8; 33],
            );
            storage.create_message(msg).await.unwrap();
        }

        let group1_messages = storage
            .get_messages_by_group("group_1", None, None, 10)
            .await
            .unwrap();
        let group2_messages = storage
            .get_messages_by_group("group_2", None, None, 10)
            .await
            .unwrap();

        assert_eq!(group1_messages.len(), 5);
        assert_eq!(group2_messages.len(), 3);
    }

    #[tokio::test]
    async fn test_get_messages_by_group_pagination_after() {
        let storage = InMemoryStorage::new();

        for i in 0..5 {
            let msg = Message::new(
                "group_1".to_string(),
                format!("0x{}", i),
                vec![i],
                unique_nonce(i),
                0,
                vec![],
                vec![0u8; 64],
                vec![0u8; 33],
            );
            storage.create_message(msg).await.unwrap();
        }

        // Get messages after order 2
        let messages = storage
            .get_messages_by_group("group_1", Some(2), None, 10)
            .await
            .unwrap();

        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].order, Some(3));
        assert_eq!(messages[1].order, Some(4));
        assert_eq!(messages[2].order, Some(5));
    }

    #[tokio::test]
    async fn test_get_messages_by_group_pagination_before() {
        let storage = InMemoryStorage::new();

        for i in 0..5 {
            let msg = Message::new(
                "group_1".to_string(),
                format!("0x{}", i),
                vec![i],
                unique_nonce(i),
                0,
                vec![],
                vec![0u8; 64],
                vec![0u8; 33],
            );
            storage.create_message(msg).await.unwrap();
        }

        // Get messages before order 4
        let messages = storage
            .get_messages_by_group("group_1", None, Some(4), 10)
            .await
            .unwrap();

        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].order, Some(1));
        assert_eq!(messages[1].order, Some(2));
        assert_eq!(messages[2].order, Some(3));
    }

    #[tokio::test]
    async fn test_delete_message_sets_status() {
        let storage = InMemoryStorage::new();
        let msg = Message::new(
            "group_1".to_string(),
            "0xabc".to_string(),
            vec![1],
            unique_nonce(0),
            0,
            vec![],
            vec![0u8; 64],
            vec![0u8; 33],
        );
        let msg_id = msg.id;

        storage.create_message(msg).await.unwrap();
        let deleted = storage.delete_message(msg_id).await.unwrap();

        assert_eq!(deleted.sync_status, SyncStatus::DeletePending);
    }

    #[tokio::test]
    async fn test_update_sync_status() {
        let storage = InMemoryStorage::new();
        let msg = Message::new(
            "group_1".to_string(),
            "0xabc".to_string(),
            vec![1],
            unique_nonce(0),
            0,
            vec![],
            vec![0u8; 64],
            vec![0u8; 33],
        );
        let msg_id = msg.id;

        storage.create_message(msg).await.unwrap();
        let updated = storage
            .update_sync_status(msg_id, SyncStatus::Synced, Some("quilt_123".to_string()))
            .await
            .unwrap();

        assert_eq!(updated.sync_status, SyncStatus::Synced);
        assert_eq!(updated.quilt_patch_id, Some("quilt_123".to_string()));
    }

    #[tokio::test]
    async fn test_get_messages_by_sync_status() {
        let storage = InMemoryStorage::new();

        // Create 3 messages (all SYNC_PENDING by default)
        for i in 0..3 {
            let msg = Message::new(
                "group_1".to_string(),
                format!("0x{}", i),
                vec![i],
                unique_nonce(i),
                0,
                vec![],
                vec![0u8; 64],
                vec![0u8; 33],
            );
            storage.create_message(msg).await.unwrap();
        }

        let pending = storage
            .get_messages_by_sync_status(SyncStatus::SyncPending, 10)
            .await
            .unwrap();

        assert_eq!(pending.len(), 3);
    }

    fn sample_attachment(id: &str) -> Attachment {
        Attachment {
            storage_id: format!("patch-{}", id),
            nonce: vec![0xaa; 12],
            encrypted_metadata: vec![0xca, 0xfe],
            metadata_nonce: vec![0xdd; 12],
        }
    }

    #[tokio::test]
    async fn test_create_message_with_attachments() {
        let storage = InMemoryStorage::new();
        let attachments = vec![sample_attachment("1"), sample_attachment("2")];

        let msg = Message::new(
            "group_1".to_string(),
            "0xabc".to_string(),
            vec![1, 2, 3],
            unique_nonce(50),
            0,
            attachments.clone(),
            vec![0u8; 64],
            vec![0u8; 33],
        );
        let msg_id = msg.id;

        storage.create_message(msg).await.unwrap();
        let fetched = storage.get_message(msg_id).await.unwrap();

        assert_eq!(fetched.attachments.len(), 2);
        assert_eq!(fetched.attachments, attachments);
    }

    fn archive_patch(notification_mode: Option<&str>) -> ConversationPreferencesPatch {
        ConversationPreferencesPatch {
            notification_mode: notification_mode.map(str::to_string),
            receipt_mode: None,
            hide_online_presence: None,
            archived: Some(true),
        }
    }

    #[tokio::test]
    async fn new_message_unarchives_except_for_the_sender_and_muted_members() {
        let storage = InMemoryStorage::new();
        for (wallet, mode) in [("0xalice", None), ("0xbob", None), ("0xcarol", Some("none"))] {
            storage
                .upsert_conversation_preferences("g1", wallet, archive_patch(mode))
                .await
                .unwrap();
        }
        storage
            .upsert_conversation_preferences("g2", "0xbob", archive_patch(None))
            .await
            .unwrap();

        let unarchived = storage.unarchive_for_new_message("g1", "0xALICE").await.unwrap();
        assert_eq!(unarchived, vec!["0xbob".to_string()]);

        assert!(storage.get_conversation_preferences("g1", "0xalice").await.unwrap().unwrap().archived);
        assert!(!storage.get_conversation_preferences("g1", "0xbob").await.unwrap().unwrap().archived);
        assert!(storage.get_conversation_preferences("g1", "0xcarol").await.unwrap().unwrap().archived);
        assert_eq!(storage.list_archived_groups("0xbob").await.unwrap(), vec!["g2".to_string()]);
        assert_eq!(storage.list_archived_groups("0xalice").await.unwrap(), vec!["g1".to_string()]);
    }

    #[tokio::test]
    async fn conversation_preferences_partial_merge_and_version() {
        let storage = InMemoryStorage::new();
        assert!(storage
            .get_conversation_preferences("g1", "0xalice")
            .await
            .unwrap()
            .is_none());

        let first = storage
            .upsert_conversation_preferences(
                "g1",
                "0xalice",
                ConversationPreferencesPatch {
                    notification_mode: Some("none".to_string()),
                    receipt_mode: None,
                    hide_online_presence: None,
                    archived: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(first.notification_mode, "none");
        assert_eq!(first.receipt_mode, "full");
        assert!(!first.hide_online_presence);
        assert_eq!(first.version, 1);

        let second = storage
            .upsert_conversation_preferences(
                "g1",
                "0xalice",
                ConversationPreferencesPatch {
                    notification_mode: None,
                    receipt_mode: Some("delivered_only".to_string()),
                    hide_online_presence: Some(true),
                    archived: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(second.notification_mode, "none");
        assert_eq!(second.receipt_mode, "delivered_only");
        assert!(second.hide_online_presence);
        assert_eq!(second.version, 2);

        let modes = storage
            .list_notification_modes("g1", &["0xalice".into(), "0xbob".into()])
            .await
            .unwrap();
        assert_eq!(modes.get("0xalice").map(String::as_str), Some("none"));
        assert!(!modes.contains_key("0xbob"));
    }

    #[tokio::test]
    async fn global_presence_hide_applies_in_every_group() {
        let storage = InMemoryStorage::new();
        let wallets = vec!["0xA".to_string(), "0xb".to_string()];
        assert!(storage.list_hidden_presence("g1", &wallets).await.unwrap().is_empty());

        let hide = crate::models::WalletPrivacyPrefs {
            hide_online_presence: true,
            hide_read_receipts: false,
        };
        storage.set_wallet_privacy_prefs("0xa", hide).await.unwrap();
        assert_eq!(storage.get_wallet_privacy_prefs("0xA").await.unwrap(), hide);
        for group in ["g1", "g2"] {
            let hidden = storage.list_hidden_presence(group, &wallets).await.unwrap();
            assert_eq!(hidden, std::collections::HashSet::from(["0xA".to_string()]));
        }

        storage
            .set_wallet_privacy_prefs("0xa", crate::models::WalletPrivacyPrefs::default())
            .await
            .unwrap();
        assert!(!storage.get_wallet_privacy_prefs("0xa").await.unwrap().hide_online_presence);
        assert!(storage.list_hidden_presence("g1", &wallets).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_update_message_replaces_attachments() {
        let storage = InMemoryStorage::new();

        let msg = Message::new(
            "group_1".to_string(),
            "0xabc".to_string(),
            vec![1],
            unique_nonce(60),
            0,
            vec![sample_attachment("original")],
            vec![0u8; 64],
            vec![0u8; 33],
        );
        let msg_id = msg.id;
        storage.create_message(msg).await.unwrap();

        let new_attachments = vec![sample_attachment("a"), sample_attachment("b")];
        let updated = storage
            .update_message(
                msg_id,
                vec![2],
                unique_nonce(61),
                1,
                new_attachments.clone(),
                vec![0u8; 64],
                1,
                vec![0u8; 33],
            )
            .await
            .unwrap();

        assert_eq!(updated.attachments, new_attachments);
        assert_eq!(updated.sync_status, SyncStatus::UpdatePending);

        // Verify via separate get
        let fetched = storage.get_message(msg_id).await.unwrap();
        assert_eq!(fetched.attachments, new_attachments);
    }
    fn transfer_message(nonce_seed: u8, digest: &str) -> Message {
        use crate::models::MessageKind;
        Message::with_attribution(
            "group_1".to_string(),
            "0xabc".to_string(),
            vec![1, 2, 3],
            unique_nonce(nonce_seed),
            0,
            vec![],
            vec![0u8; 64],
            vec![0u8; 33],
            crate::models::MessageAttribution::human_message(),
            MessageKind::TokenTransfer,
            Some(format!("transfer:0xabc:{digest}")),
        )
        .with_metadata(serde_json::json!({
            "version": 1,
            "digest": digest,
            "asset_kind": "native",
            "status": "pending",
            "to": "0xdef",
        }))
    }

    #[tokio::test]
    async fn trusted_metadata_update_is_compare_and_set() {
        let storage = InMemoryStorage::new();
        let created = storage
            .create_message(transfer_message(70, "digest1"))
            .await
            .unwrap();

        let applied = storage
            .update_message_metadata_trusted(
                created.id,
                serde_json::json!({"status": "success"}),
                &["pending"],
            )
            .await
            .unwrap()
            .expect("pending -> success applies");
        let meta = applied.metadata.unwrap();
        assert_eq!(meta["status"], "success");
        assert_eq!(meta["digest"], "digest1", "merge keeps other keys");

        // Already resolved: guard fails, nothing changes.
        let second = storage
            .update_message_metadata_trusted(
                created.id,
                serde_json::json!({"status": "failed"}),
                &["pending"],
            )
            .await
            .unwrap();
        assert!(second.is_none());
        let fetched = storage.get_message(created.id).await.unwrap();
        assert_eq!(fetched.metadata.unwrap()["status"], "success");
        assert!(!fetched.is_edited, "status updates are not user edits");
    }

    #[tokio::test]
    async fn trusted_metadata_update_ignores_non_payment_kinds() {
        let storage = InMemoryStorage::new();
        let text = storage
            .create_message(sample_message("group_1", 71))
            .await
            .unwrap();
        let res = storage
            .update_message_metadata_trusted(
                text.id,
                serde_json::json!({"status": "success"}),
                &["pending"],
            )
            .await
            .unwrap();
        assert!(res.is_none());
    }

    #[tokio::test]
    async fn lists_transfers_by_digest_and_pending() {
        let storage = InMemoryStorage::new();
        let a = storage
            .create_message(transfer_message(72, "digestA"))
            .await
            .unwrap();
        storage
            .create_message(transfer_message(73, "digestB"))
            .await
            .unwrap();

        let by_digest = storage.list_token_transfers_by_digest("digestA").await.unwrap();
        assert_eq!(by_digest.len(), 1);
        assert_eq!(by_digest[0].id, a.id);

        let cutoff = Utc::now() + chrono::Duration::seconds(5);
        assert_eq!(
            storage.list_pending_token_transfers(cutoff, 10).await.unwrap().len(),
            2
        );
        storage
            .update_message_metadata_trusted(
                a.id,
                serde_json::json!({"status": "success"}),
                &["pending"],
            )
            .await
            .unwrap();
        assert_eq!(
            storage.list_pending_token_transfers(cutoff, 10).await.unwrap().len(),
            1
        );
    }
}
