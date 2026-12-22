//! Public groups: open-join groups with plain-text, ML-DSA-65-signed messages.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const JOIN_MODE_OPEN: i16 = 0;
pub const POSTING_ALL_MEMBERS: i16 = 0;
pub const POSTING_ADMINS_ONLY: i16 = 1;

/// Relayer-written history lines for chain membership changes. Never posted by clients, never
/// pushed, and never counted as unread or as discovery activity.
pub const PUBLIC_KIND_MEMBER_JOINED: &str = "member_joined";
pub const PUBLIC_KIND_MEMBER_LEFT: &str = "member_left";
pub const PUBLIC_KIND_MEMBER_REMOVED: &str = "member_removed";
pub const PUBLIC_SYSTEM_KINDS: [&str; 3] = [
    PUBLIC_KIND_MEMBER_JOINED,
    PUBLIC_KIND_MEMBER_LEFT,
    PUBLIC_KIND_MEMBER_REMOVED,
];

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

impl PublicMessage {
    pub fn is_system(&self) -> bool {
        PUBLIC_SYSTEM_KINDS.contains(&self.kind.as_str())
    }

    /// A membership line: `sender` is the member, `nonce` the chain event key (idempotent).
    pub fn system(
        group_id: &str,
        member: &str,
        kind: &str,
        event_key: &str,
        at: DateTime<Utc>,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            group_id: group_id.to_string(),
            seq: 0,
            sender: member.to_ascii_lowercase(),
            kind: kind.to_string(),
            text: String::new(),
            shared_post_address: None,
            reply_to: None,
            mentions: Vec::new(),
            nonce: format!("{event_key}:{kind}"),
            client_created_at_ms: at.timestamp_millis(),
            key_id: Vec::new(),
            created_at: at,
            deleted_at: None,
            deleted_by: None,
            hidden_at: None,
            attachments: Vec::new(),
        }
    }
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
    /// Pixel size the uploader reported (photos and videos); not covered by the signature.
    pub width: Option<i32>,
    pub height: Option<i32>,
}

impl PublicAttachment {
    pub fn to_ref(&self) -> PublicAttachmentRef {
        PublicAttachmentRef {
            id: self.id,
            mime_type: self.mime_type.clone(),
            size: self.size,
            hash: self.hash.clone(),
            width: self.width,
            height: self.height,
        }
    }
}

/// Reactors listed per emoji on a message; the count covers everyone.
pub const REACTORS_SHOWN: usize = 20;
/// Different emojis one member can put on one message.
pub const MAX_EMOJIS_PER_REACTOR: i64 = 3;
pub const MAX_EMOJI_BYTES: usize = 64;

/// One emoji's reactions on a message: total count and the most recent reactors
/// (the viewer first when they reacted).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PublicReactionSummary {
    pub emoji: String,
    pub count: i64,
    pub reactors: Vec<String>,
}

/// A single emoji (or emoji sequence): no letters, digits-only text, spaces or control characters.
pub fn valid_reaction_emoji(emoji: &str) -> bool {
    !emoji.is_empty()
        && emoji.len() <= MAX_EMOJI_BYTES
        && !emoji.chars().any(|c| c.is_whitespace() || c.is_control() || c.is_ascii_alphabetic())
        && emoji.chars().any(|c| !c.is_ascii())
}

/// What a message carries (and signs) about each attachment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PublicAttachmentRef {
    pub id: Uuid,
    pub mime_type: String,
    pub size: i64,
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<i32>,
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

// === Media ===

/// Host of GIFs picked in the app; they're sent as a link in the message text.
pub const GIPHY_MEDIA_PREFIX: &str = "https://media.giphy.com/media/";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PublicMediaKind {
    Image,
    Gif,
    Video,
}

impl PublicMediaKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "image" => Some(Self::Image),
            "gif" => Some(Self::Gif),
            "video" => Some(Self::Video),
            _ => None,
        }
    }

    pub fn of_mime(mime: &str) -> Option<Self> {
        if mime.eq_ignore_ascii_case("image/gif") {
            Some(Self::Gif)
        } else if mime.starts_with("image/") {
            Some(Self::Image)
        } else if mime.starts_with("video/") {
            Some(Self::Video)
        } else {
            None
        }
    }
}

/// One photo, GIF or video in a message: an uploaded attachment, or a GIF link in the text.
#[derive(Debug, Clone, PartialEq)]
pub struct PublicMediaPiece {
    pub kind: PublicMediaKind,
    pub attachment: Option<PublicAttachmentRef>,
    pub gif_url: Option<String>,
}

/// The first GIPHY link in a message's text.
pub fn gif_url_in(text: &str) -> Option<String> {
    let start = text.find(GIPHY_MEDIA_PREFIX)?;
    let url: String = text[start..].chars().take_while(|c| !c.is_whitespace()).collect();
    (url.len() > GIPHY_MEDIA_PREFIX.len()).then_some(url)
}

/// Media in a message, in order, limited to `kinds` (all kinds when empty).
pub fn media_pieces(message: &PublicMessage, kinds: &[PublicMediaKind]) -> Vec<PublicMediaPiece> {
    let wanted = |k: PublicMediaKind| kinds.is_empty() || kinds.contains(&k);
    let mut pieces: Vec<PublicMediaPiece> = message
        .attachments
        .iter()
        .filter_map(|a| {
            let kind = PublicMediaKind::of_mime(&a.mime_type)?;
            wanted(kind).then(|| PublicMediaPiece {
                kind,
                attachment: Some(a.clone()),
                gif_url: None,
            })
        })
        .collect();
    if wanted(PublicMediaKind::Gif) {
        if let Some(url) = gif_url_in(&message.text) {
            pieces.push(PublicMediaPiece {
                kind: PublicMediaKind::Gif,
                attachment: None,
                gif_url: Some(url),
            });
        }
    }
    pieces
}
