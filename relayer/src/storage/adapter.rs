//! Storage adapter trait defining the interface for message storage.
//!
//! # Overview
//!
//! The `StorageAdapter` trait abstracts storage operations, allowing developers
//! to choose their preferred storage backend:
//!
//! - **InMemoryStorage**: For temporary storage of messages and attachments
//! - **PostgresStorage**: For persistent storage of messages and attachments
//!
//! # How It Works
//!
//! 1. **Define the trait**: Common interface for all storage operations (CRUD, sync status)
//! 2. **Implement per backend**: Each backend implements the trait with its own logic (InMemoryStorage, PostgresStorage)
//! 3. **Define the storage adapter**: Developer chooses which implementation to use via configuration
//! 4. **Handlers use trait**: HTTP handlers work with `dyn StorageAdapter`, unaware of the backend implementation
//!
//! # Usage
//!
//! ```ignore
//! use std::sync::Arc;
//! use messaging_relayer::storage::{StorageAdapter, InMemoryStorage};
//!
//! #[tokio::main]
//! async fn main() {
//!     // Option 1: In-memory temporary storage
//!     let storage: Arc<dyn StorageAdapter> = Arc::new(InMemoryStorage::new());
//!
//!     // Option 2: PostgreSQL for persistent storage
//!     // let storage: Arc<dyn StorageAdapter> = Arc::new(
//!     //     PostgresStorage::new("postgres://localhost/messaging").await.unwrap()
//!     // );
//!
//!     // Pass to app state, handlers don't know which backend is used
//!     let app_state = AppState { storage };
//!     
//!     // Build router with shared state (app_state)
//!     let app = Router::new()
//!         .route("/messages", post(create_message).get(get_messages))
//!         .with_state(app_state);
//! }
//!
//! // Handlers use the trait, not concrete types
//! async fn create_message(
//!     State(state): State<AppState>,
//!     Json(req): Json<CreateMessageRequest>,
//! ) -> Result<Json<MessageResponse>, ApiError> {
//!     let message = Message::new(req.channel_id, req.sender, req.encrypted_msg, req.nonce, req.key_version, req.attachments);
//!     let created = state.storage.create_message(message).await?;
//!     Ok(Json(created.into()))
//! }
//! ```

use async_trait::async_trait;
use std::collections::HashMap;
use thiserror::Error;
use uuid::Uuid;

use crate::models::{
    Attachment, EncryptedBlobRecord, GroupActivity, Message, PaidEscrowRecord, PushTokenRecord,
    ReceiptStateResponse, SyncStatus,
};

/// Outcome of a compare-and-set write to the encrypted user read-state blob.
#[derive(Debug, Clone)]
pub enum PutUserReadStateResult {
    /// Blob stored; carries the server-assigned (monotonic) version.
    Stored { blob_version: u64 },
    /// `expected_version` did not match; carries the current record so the
    /// caller can merge and retry without another GET.
    Conflict { current: EncryptedBlobRecord },
}

/// Errors that can occur during storage operations.
#[derive(Debug, Error)]
pub enum StorageError {
    #[error("Message not found: {0}")]
    NotFound(Uuid),

    #[error("Group not found: {0}")]
    #[allow(dead_code)]
    GroupNotFound(String),

    #[error("Duplicate message ID: {0}")]
    DuplicateId(Uuid),

    #[error("Duplicate nonce: a message with this nonce already exists")]
    DuplicateNonce,

    #[error("Duplicate idempotency key: system message already ingested")]
    DuplicateIdempotencyKey,

    #[error("Storage operation failed: {0}")]
    OperationFailed(String),
}

/// Result type alias for storage operations.
pub type StorageResult<T> = Result<T, StorageError>;

/// Optional filter excluding escrows past `created_at_ms + payment_expiration_ms`.
#[derive(Debug, Clone, Copy)]
pub struct PaidEscrowValidityFilter {
    pub now_ms: i64,
    pub payment_expiration_ms: u64,
}

impl PaidEscrowValidityFilter {
    pub fn is_valid(&self, created_at_ms: i64) -> bool {
        created_at_ms.saturating_add(self.payment_expiration_ms as i64) > self.now_ms
    }
}

#[async_trait]
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub trait StorageAdapter: Send + Sync {
    /// Checks status of the storage backend.
    /// - **InMemoryStorage**: Always returns `Ok(())`
    /// - **PostgresStorage**: Executes `SELECT 1` to verify connection
    async fn health_check(&self) -> StorageResult<()>;

    /// Creates a new message and assigns the next order number for the group.
    /// The storage layer is responsible for:
    /// 1. Determining the next order value for the group
    /// 2. Setting `message.order` before storing
    /// Returns the message with the assigned order.
    async fn create_message(&self, message: Message) -> StorageResult<Message>;

    /// Retrieves a message by its unique ID from the group.
    /// Returns `StorageError::NotFound` if the message doesn't exist.
    async fn get_message(&self, id: Uuid) -> StorageResult<Message>;

    /// Looks up a message by client/system `idempotency_key`, if present.
    async fn get_message_by_idempotency_key(
        &self,
        idempotency_key: &str,
    ) -> StorageResult<Option<Message>>;

    /// Retrieves messages for a group with bidirectional pagination.
    /// # Pagination
    /// - `after_order`: Get messages with `order > value` (scroll down to newer messages)
    /// - `before_order`: Get messages with `order < value` (scroll up to older messages)
    /// - If both are `None`, returns the most recent messages
    /// - If both are `Some`, `after_order` takes precedence
    /// Results are always ordered by `order` ascending.
    ///
    /// # Example
    ///
    /// ```ignore
    /// // Get first page (newest messages - Initial Load)
    /// let messages = storage.get_messages_by_group("group_123", None, None, 50).await?;
    ///
    /// // Scroll down (get messages after order 100 - Load More)
    /// let newer = storage.get_messages_by_group("group_123", Some(100), None, 50).await?;
    ///
    /// // Scroll up (get messages before order 50 - Load Previous)
    /// let older = storage.get_messages_by_group("group_123", None, Some(50), 50).await?;
    /// ```
    async fn get_messages_by_group(
        &self,
        group_id: &str,
        after_order: Option<i64>,
        before_order: Option<i64>,
        limit: usize,
    ) -> StorageResult<Vec<Message>>;

    /// Updates a message's content, nonce, key version, and attachments.
    /// Sets `sync_status` to `UPDATE_PENDING` and updates `updated_at` timestamp.
    /// Returns the updated message.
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
    ) -> StorageResult<Message>;

    /// Trusted relayer-only mutator for payment-kind cleartext `metadata`
    /// (`token_transfer` / `request_payment`). Merges the top-level keys of `patch` into
    /// `metadata` **iff** the current `metadata.status` is one of `allowed_from_status`
    /// (compare-and-set, atomic in Postgres). Does not touch ciphertext, signature or
    /// `is_edited`. Returns `Some(updated)` when applied, `None` when the guard failed.
    /// Postgres also emits a `message.edited` event so connected clients re-fetch.
    async fn update_message_metadata_trusted(
        &self,
        id: Uuid,
        patch: serde_json::Value,
        allowed_from_status: &[&str],
    ) -> StorageResult<Option<Message>>;

    /// `token_transfer` rows whose `metadata.digest` equals `digest` (usually one per sender).
    async fn list_token_transfers_by_digest(&self, digest: &str) -> StorageResult<Vec<Message>>;

    /// `token_transfer` rows still `pending` and created before `older_than`
    /// (oldest first). Drives the confirmation sweeper.
    async fn list_pending_token_transfers(
        &self,
        older_than: chrono::DateTime<chrono::Utc>,
        limit: usize,
    ) -> StorageResult<Vec<Message>>;

    /// Marks a message for deletion (soft delete).
    /// Sets `sync_status` to `DELETE_PENDING` and updates `updated_at` timestamp.
    /// The message remains in storage until the File Storage sync job processes it.
    /// Returns the updated message with `DELETE_PENDING` status.
    async fn delete_message(&self, id: Uuid) -> StorageResult<Message>;

    /// Updates the sync status and optionally the quilt_patch_id.
    /// Used by the File Storage background sync job to track message backup state.
    /// Returns the updated message.
    async fn update_sync_status(
        &self,
        id: Uuid,
        status: SyncStatus,
        quilt_patch_id: Option<String>,
    ) -> StorageResult<Message>;

    /// Retrieves messages with a given sync status.
    /// Used by the File Storage sync job to find messages pending backup.
    ///
    /// # Example
    /// ```ignore
    /// // Find messages waiting to be synced to File Storage
    /// let pending = storage.get_messages_by_sync_status(SyncStatus::SyncPending, 100).await?;
    /// for msg in pending {
    ///     // Upload to File Storage...
    ///     storage.update_sync_status(msg.id, SyncStatus::Synced, Some(quilt_id)).await?;
    /// }
    /// ```
    async fn get_messages_by_sync_status(
        &self,
        status: SyncStatus,
        limit: usize,
    ) -> StorageResult<Vec<Message>>;

    // === Paid DM escrow index (synced from on-chain PaidMessageSent events) ===

    /// Upserts an escrow row keyed by `(group_id, seq)` — checkpoint replay safe.
    async fn record_paid_escrow(&self, escrow: PaidEscrowRecord) -> StorageResult<()>;

    /// True when `payer` escrowed at least `min_amount` MYSO to `recipient` in this group.
    /// Pass `min_amount = 0` for existence: the contract already enforced the
    /// recipient's minimum when the escrow was opened.
    async fn has_paid_escrow(
        &self,
        group_id: &str,
        payer: &str,
        recipient: &str,
        min_amount: i64,
        validity: Option<PaidEscrowValidityFilter>,
    ) -> StorageResult<bool>;

    /// Latest (highest `seq`) escrowed amount from `payer` to `recipient` in this
    /// group, if any. Backs the paid-DM gate's reply exemption and the
    /// "reply to claim" amount surfaced by the advisory endpoint.
    async fn latest_paid_escrow_amount(
        &self,
        group_id: &str,
        payer: &str,
        recipient: &str,
        validity: Option<PaidEscrowValidityFilter>,
    ) -> StorageResult<Option<i64>>;

    /// True when `sender` has at least one stored non-system, non-commit message in the group.
    /// Backs the paid-DM gate's "first outbound message from this sender" check —
    /// deliberately per-sender, NOT total conversation message count.
    async fn has_message_from(&self, group_id: &str, sender: &str) -> StorageResult<bool>;

    /// Aggregate activity for a group: highest assigned order plus the exact
    /// count of non-deleted messages with `order > after_order` that `viewer`
    /// did not send. Backs the
    /// batch `/v1/users/unread-counts` endpoint (one cheap aggregate per group
    /// instead of paging message bodies).
    async fn get_group_activity(
        &self,
        group_id: &str,
        after_order: i64,
        viewer: &str,
    ) -> StorageResult<GroupActivity>;

    // === /v1 group feature mirror (off-chain; complements on-chain MessageLog) ===

    /// Inbox reaction activity for `viewer` in a group: unread qualifying reactions since
    /// `after` and the newest one when it postdates the latest message. Storage without
    /// reaction timestamps reports none.
    async fn get_reaction_activity(
        &self,
        _group_id: &str,
        _viewer: &str,
        _after: chrono::DateTime<chrono::Utc>,
    ) -> StorageResult<crate::models::ReactionActivity> {
        Ok(crate::models::ReactionActivity::default())
    }

    /// Records that encrypted `event` row `event_id` (at `event_order`, by `sender`) was pushed
    /// to `wallets`. Backs v2 reaction unread counts and inbox activity; the relayer never
    /// learns what the event was.
    async fn record_event_notifications(
        &self,
        _group_id: &str,
        _event_id: Uuid,
        _event_order: i64,
        _sender: &str,
        _wallets: &[String],
    ) -> StorageResult<()> {
        Ok(())
    }

    async fn set_pin_for_seq(&self, group_id: &str, chain_seq: i64, on: bool) -> StorageResult<()>;

    async fn list_pins(&self, group_id: &str) -> StorageResult<Vec<i64>>;

    /// Advance a member's delivery/read watermarks (monotonic max, clamped to
    /// group tip). Returns the absolute new state when anything advanced.
    async fn advance_member_receipts(
        &self,
        group_id: &str,
        member: &str,
        delivered_upto: Option<u64>,
        read_upto: Option<u64>,
    ) -> StorageResult<Option<crate::models::MemberReceipt>>;

    /// All members with stored receipt rows for the group.
    async fn list_group_receipts(
        &self,
        group_id: &str,
    ) -> StorageResult<Vec<crate::models::MemberReceipt>>;

    async fn get_receipt_state(
        &self,
        group_id: &str,
        member: &str,
    ) -> StorageResult<ReceiptStateResponse>;

    /// Caller's prefs row, if any (missing = defaults at the handler).
    async fn get_conversation_preferences(
        &self,
        group_id: &str,
        wallet: &str,
    ) -> StorageResult<Option<crate::models::ConversationPreferences>>;

    /// Partial upsert: omitted patch fields keep prior (or default) values; bumps `version`.
    async fn upsert_conversation_preferences(
        &self,
        group_id: &str,
        wallet: &str,
        patch: crate::models::ConversationPreferencesPatch,
    ) -> StorageResult<crate::models::ConversationPreferences>;

    /// Groups this wallet archived for itself.
    async fn list_archived_groups(&self, wallet: &str) -> StorageResult<Vec<String>>;

    /// A new message from `sender` brings the group back for every other member who archived
    /// it, except members who muted it (`notification_mode = 'none'`). Returns those wallets.
    async fn unarchive_for_new_message(
        &self,
        group_id: &str,
        sender: &str,
    ) -> StorageResult<Vec<String>>;

    /// Wallets that set `notification_mode = mode` for a group (public groups use it to find
    /// members who asked for every message).
    async fn list_wallets_with_notification_mode(
        &self,
        group_id: &str,
        mode: &str,
    ) -> StorageResult<Vec<String>>;

    /// Account-wide privacy switches (missing → everything shown).
    async fn get_wallet_privacy_prefs(
        &self,
        wallet: &str,
    ) -> StorageResult<crate::models::WalletPrivacyPrefs>;

    async fn set_wallet_privacy_prefs(
        &self,
        wallet: &str,
        prefs: crate::models::WalletPrivacyPrefs,
    ) -> StorageResult<()>;

    /// Wallets in a group that hide their online status, per chat or account-wide (batched;
    /// missing → shown).
    async fn list_hidden_presence(
        &self,
        group_id: &str,
        wallets: &[String],
    ) -> StorageResult<std::collections::HashSet<String>>;

    /// Batched `notification_mode` for wallets in a group (missing keys → treat as `all`).
    async fn list_notification_modes(
        &self,
        group_id: &str,
        wallets: &[String],
    ) -> StorageResult<std::collections::HashMap<String, String>>;

    // === Encrypted user read-state (opaque blob) ===

    async fn get_user_read_state(&self, wallet: &str)
        -> StorageResult<Option<EncryptedBlobRecord>>;

    /// Stores the encrypted read-state blob with server-assigned versioning.
    ///
    /// The stored `blob_version` is always `previous + 1` (or 1 for the first
    /// write) — client-proposed versions are ignored. When `expected_version`
    /// is `Some`, the write only succeeds if it matches the current stored
    /// version (compare-and-set); on mismatch the current record is returned
    /// as [`PutUserReadStateResult::Conflict`]. `None` preserves the legacy
    /// last-writer-wins behavior for older clients.
    async fn put_user_read_state(
        &self,
        wallet: &str,
        encrypted_blob: Vec<u8>,
        expected_version: Option<u64>,
    ) -> StorageResult<PutUserReadStateResult>;

    // === Push device tokens ===

    async fn upsert_push_token(&self, record: PushTokenRecord) -> StorageResult<()>;

    async fn delete_push_token(&self, wallet: &str, token: &str) -> StorageResult<()>;

    async fn list_push_tokens_for_wallet(
        &self,
        wallet: &str,
    ) -> StorageResult<Vec<PushTokenRecord>>;

    /// Batch presence lookup for push fan-out. Postgres overrides with `WHERE wallet = ANY($1)`.
    async fn get_presence_last_seen_for_wallets(
        &self,
        wallets: &[String],
    ) -> StorageResult<HashMap<String, chrono::DateTime<chrono::Utc>>> {
        let mut out = HashMap::new();
        for wallet in wallets {
            if let Ok(Some(last_seen)) = self.get_presence_last_seen(wallet).await {
                out.insert(wallet.clone(), last_seen);
            }
        }
        Ok(out)
    }

    /// Batch push-token lookup for push fan-out. Postgres overrides with `WHERE wallet = ANY($1)`.
    async fn list_push_tokens_for_wallets(
        &self,
        wallets: &[String],
    ) -> StorageResult<HashMap<String, Vec<PushTokenRecord>>> {
        let mut out = HashMap::new();
        for wallet in wallets {
            let tokens = self.list_push_tokens_for_wallet(wallet).await?;
            if !tokens.is_empty() {
                out.insert(wallet.clone(), tokens);
            }
        }
        Ok(out)
    }

    // === Presence (last seen) ===

    async fn update_presence(&self, wallet: &str) -> StorageResult<()>;

    /// Clears last-seen after explicit logout / confirmed WS offline.
    async fn clear_presence(&self, wallet: &str) -> StorageResult<()>;

    async fn get_presence_last_seen(
        &self,
        wallet: &str,
    ) -> StorageResult<Option<chrono::DateTime<chrono::Utc>>>;

    /// Last time the wallet was active. Survives `clear_presence` (that only resets push gating).
    async fn get_last_active(
        &self,
        wallet: &str,
    ) -> StorageResult<Option<chrono::DateTime<chrono::Utc>>> {
        self.get_presence_last_seen(wallet).await
    }

    /// Postgres pool for cross-instance NOTIFY when this backend uses Postgres.
    fn postgres_pool(&self) -> Option<&sqlx::PgPool> {
        None
    }

    // === Cross-instance realtime signal (ephemeral events) ===

    /// Stores a metadata-only conversation report. Does not persist message content.
    async fn insert_conversation_report(
        &self,
        report: crate::models::ConversationReport,
    ) -> StorageResult<()>;

    /// Broadcasts a pre-serialized realtime payload to all relayer instances.
    /// Postgres: `pg_notify` on the message-events channel (each instance's
    /// listener fans out). In-memory: no-op — single-instance deployments
    /// publish inline instead. Never persisted.
    async fn notify_realtime_event(&self, payload_json: &str) -> StorageResult<()>;
}
