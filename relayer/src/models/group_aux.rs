//! Off-chain mirror of group-level features (pins, receipts, reaction activity) for `/v1` APIs.
//! This is complementary to the on-chain `MessageLog` and is relayer-local.

use serde::{Deserialize, Serialize};

/// Reactions a member should see as inbox activity (same audience as reaction pushes:
/// reactions by others on the member's messages, or by an author on their own message).
#[derive(Debug, Clone, Default, Serialize)]
pub struct ReactionActivity {
    /// Qualifying reactions created after the member's `reactions_after` watermark.
    pub unread_count: i64,
    /// Newest qualifying reaction, only when it is newer than the group's latest message
    /// (it is the conversation's most recent activity → inbox subtitle).
    pub latest: Option<LatestReaction>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LatestReaction {
    pub member: String,
    pub emoji: String,
    pub chain_seq: i64,
    /// Reacted-to message, so clients can quote its (client-decrypted) text.
    pub message_id: uuid::Uuid,
    pub message_kind: String,
    pub message_sender: String,
    pub created_at_ms: i64,
}

/// One member's peer-visible delivery/read watermarks in a group.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemberReceipt {
    pub member: String,
    pub delivered_upto: u64,
    pub read_upto: u64,
}

/// `GET /v1/groups/:id/receipts` — all members' watermarks (membership-gated).
#[derive(Debug, Clone, Serialize)]
pub struct GroupReceiptsResponse {
    pub members: Vec<MemberReceipt>,
}

/// Legacy single-member shape (kept for tests / transitional callers).
#[derive(Debug, Clone, Serialize)]
pub struct ReceiptStateResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivered_upto: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_upto: Option<u64>,
}

/// Per-member conversation preferences (`GET/PUT /v1/groups/:id/prefs`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConversationPreferences {
    pub notification_mode: String,
    pub receipt_mode: String,
    /// When true, peers must not see this wallet as Online in this group.
    pub hide_online_presence: bool,
    /// Hidden from this member's inbox only; other members are unaffected.
    #[serde(default)]
    pub archived: bool,
    pub version: i32,
}

impl ConversationPreferences {
    pub fn defaults() -> Self {
        Self {
            notification_mode: "all".to_string(),
            receipt_mode: "full".to_string(),
            hide_online_presence: false,
            archived: false,
            version: 1,
        }
    }
}

/// Partial patch for `PUT /v1/groups/:id/prefs` (omitted fields preserved).
#[derive(Debug, Clone, Default)]
pub struct ConversationPreferencesPatch {
    pub notification_mode: Option<String>,
    pub receipt_mode: Option<String>,
    pub hide_online_presence: Option<bool>,
    pub archived: Option<bool>,
}

/// Aggregate message activity for a group: the highest assigned order and the
/// count of non-deleted messages after a client-supplied watermark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupActivity {
    /// Highest `order` assigned in the group (0 when empty). Includes
    /// soft-deleted messages — order assignment is monotonic.
    pub latest_order: i64,
    /// Count of non-deleted messages with `order > after_order`.
    pub unread_count: i64,
    /// Unix ms of the newest non-commit row (messages, system rows, reactions and other events).
    pub latest_activity_ms: Option<i64>,
}

/// Account-wide privacy switches (every chat, on top of each chat's own preferences).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalletPrivacyPrefs {
    pub hide_online_presence: bool,
    pub hide_read_receipts: bool,
}
