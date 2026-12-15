//! Public groups: open-join groups with plain-text, ML-DSA-65-signed messages.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const JOIN_MODE_OPEN: i16 = 0;
pub const POSTING_ALL_MEMBERS: i16 = 0;
pub const POSTING_ADMINS_ONLY: i16 = 1;

/// Chain-mirrored public group. Settings come from `public_group::PublicGroupConfigUpdated`;
/// `staff` is the creator, `PermissionsAdmin` holders and moderators.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PublicGroup {
    pub group_id: String,
    pub uuid: String,
    pub creator: String,
    pub name: String,
    pub handle: Option<String>,
    pub avatar_url: Option<String>,
    pub rules: Option<String>,
    pub join_mode: i16,
    pub slow_mode_secs: i32,
    pub posting_mode: i16,
    pub member_cap: i64,
    pub member_count: i64,
    pub staff: Vec<String>,
    /// The moderators among `staff`; the rest of `staff` are admins (creator included).
    pub moderators: Vec<String>,
    /// Domains new accounts may link to (`link_allowlist` metadata, comma-separated).
    pub link_allowlist: Vec<String>,
    pub hidden: bool,
    /// Set when staff take the group down: it leaves discovery and stops taking posts.
    #[serde(default)]
    pub taken_down_at: Option<DateTime<Utc>>,
    pub last_order: i64,
    pub last_message_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

impl PublicGroup {
    pub fn new(group_id: String, uuid: String, creator: String, name: String, now: DateTime<Utc>) -> Self {
        Self {
            group_id,
            uuid,
            staff: vec![creator.clone()],
            creator,
            name,
            handle: None,
            avatar_url: None,
            rules: None,
            join_mode: JOIN_MODE_OPEN,
            slow_mode_secs: 0,
            posting_mode: POSTING_ALL_MEMBERS,
            member_cap: 0,
            member_count: 0,
            moderators: vec![],
            link_allowlist: vec![],
            hidden: false,
            taken_down_at: None,
            last_order: 0,
            last_message_at: None,
            created_at: now,
        }
    }

    pub fn is_taken_down(&self) -> bool {
        self.taken_down_at.is_some()
    }

    pub fn is_staff(&self, wallet: &str) -> bool {
        self.staff.iter().any(|s| s.eq_ignore_ascii_case(wallet))
    }

    pub fn is_moderator(&self, wallet: &str) -> bool {
        self.moderators.iter().any(|s| s.eq_ignore_ascii_case(wallet))
    }

    /// `PermissionsAdmin` holders: staff who aren't (only) moderators.
    pub fn is_admin(&self, wallet: &str) -> bool {
        self.is_staff(wallet) && !self.is_moderator(wallet)
    }
}

/// A stored public message. `seq` is the per-group order.
#[derive(Debug, Clone, PartialEq)]
pub struct PublicMessage {
    pub id: Uuid,
    pub group_id: String,
    pub seq: i64,
    pub sender: String,
    pub kind: String,
    pub text: String,
    pub shared_post_address: Option<String>,
    pub reply_to: Option<Uuid>,
    pub mentions: Vec<String>,
    pub nonce: String,
    pub client_created_at_ms: i64,
    pub key_id: Vec<u8>,
    pub created_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub deleted_by: Option<String>,
    /// Hidden after enough member reports, until a review dismisses them.
    pub hidden_at: Option<DateTime<Utc>>,
    pub attachments: Vec<PublicAttachmentRef>,
}

/// An uploaded public attachment. `message_id` is set once a message posts it.
#[derive(Debug, Clone, PartialEq)]
pub struct PublicAttachment {
    pub id: Uuid,
    pub group_id: String,
    pub uploader: String,
    pub mime_type: String,
    pub size: i64,
    /// Hex blake2b-256 of the bytes.
    pub hash: String,
    pub message_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

impl PublicAttachment {
    pub fn to_ref(&self) -> PublicAttachmentRef {
        PublicAttachmentRef {
            id: self.id,
            mime_type: self.mime_type.clone(),
            size: self.size,
            hash: self.hash.clone(),
        }
    }
}

/// What a message carries (and signs) about each attachment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PublicAttachmentRef {
    pub id: Uuid,
    pub mime_type: String,
    pub size: i64,
    pub hash: String,
}

pub const REPORT_OPEN: &str = "open";
pub const REPORT_DISMISSED: &str = "dismissed";
pub const REPORT_ACTIONED: &str = "actioned";

pub const RESTRICTION_MUTED: &str = "muted";
pub const RESTRICTION_BANNED: &str = "banned";

/// A wallet's moderation limit on posting in any public group. A mute ends at `until`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PublicRestriction {
    pub wallet: String,
    pub kind: String,
    pub until: Option<DateTime<Utc>>,
    pub reason: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl PublicRestriction {
    pub fn is_active(&self, now: DateTime<Utc>) -> bool {
        match self.kind.as_str() {
            RESTRICTION_BANNED => true,
            RESTRICTION_MUTED => self.until.is_some_and(|until| until > now),
            _ => false,
        }
    }
}

/// A message hidden by automatic moderation, kept for the group staff's daily digest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PublicRemoval {
    pub message_id: Uuid,
    pub group_id: String,
    pub sender: String,
    pub poster_label: Option<String>,
    pub rule: String,
    pub removed_at: DateTime<Utc>,
}

/// A member's report on a public group (`message_id` none) or one of its messages.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PublicReport {
    pub id: Uuid,
    pub group_id: String,
    pub message_id: Option<Uuid>,
    pub reporter: String,
    pub reason: String,
    pub note: Option<String>,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
}

/// The ML-DSA-65 signature for one message, served only on request.
#[derive(Debug, Clone, PartialEq)]
pub struct PublicMessageSignature {
    pub signature: Vec<u8>,
    pub public_key: Vec<u8>,
    /// Set for a multisig (social account) sender: BCS `MultiSigPublicKey`, which hashes to the
    /// sender address, and the index of the ML-DSA-65 member that signed.
    pub multisig_public_key: Option<Vec<u8>>,
    pub member_index: Option<i16>,
}
