//! Public groups: discovery, plain-text history, signed posting and a read-only live feed.
//!
//! Reads are open to signed-out visitors (rate-limited per IP). Posting needs `MessagingSender`
//! and an ML-DSA-65 signature over the v3 canonical payload; there is no classical fallback.
//! Signatures are verified here at ingest and served only by the signature endpoint, never with
//! history or live frames.

use std::time::{Duration, Instant};

use axum::{
    extract::{
        ws::{Message as WsMessage, WebSocket, WebSocketUpgrade},
        Path, Query, State,
    },
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use base64::Engine;
use blake2::{digest::consts::U32, Blake2b, Digest};
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tracing::debug;
use uuid::Uuid;

use crate::auth::schemes::SignatureScheme;
use crate::auth::signature::verify_signature;
use crate::auth::{AuthContext, MessagingPermission};
use crate::models::public_group::{
    MAX_EMOJIS_PER_REACTOR, POSTING_ADMINS_ONLY, RESTRICTION_BANNED, RESTRICTION_MUTED,
};
use crate::models::{
    valid_reaction_emoji, PublicAttachment, PublicAttachmentRef, PublicGroup, PublicMessage,
    PublicMessageSignature, PublicReactionSummary,
};
use crate::services::public_groups::DiscoverySort;
use crate::services::account_age::AccountAge;
use crate::services::public_limits::{
    IpBucket, Limited, LINK_MIN_ACCOUNT_AGE, MAX_MENTIONS, NEW_ACCOUNT_AGE,
};
use crate::services::public_moderation::{PublicAttachmentScan, PublicScanJob};
use crate::services::public_push::{split_addressed, PushMode};
use crate::services::realtime::{PublicFrame, RealtimeEvent};
use crate::state::AppState;

use super::messages::error::ApiError;

pub const PUBLIC_SIGNATURE_VERSION: i16 = 3;
pub const MAX_TEXT_CHARS: usize = 4000;
pub const MAX_ATTACHMENTS: usize = 4;
const CANONICAL_PREFIX: &str = "myso-public-msg:v3";
const MAX_CLOCK_SKEW_MS: i64 = 5 * 60 * 1000;
const PAGE_MAX: i64 = 50;
const DISCOVERY_PAGE_DEFAULT: usize = 20;
const MEMBERS_PAGE_MAX: usize = 100;
const NONCE_HEX_LEN: std::ops::RangeInclusive<usize> = 32..=64;
const ALLOWED_KINDS: [&str; 3] = ["text", "post", "poll"];
/// Discovery and history are cached at the CDN this long, so a busy group page doesn't reach
/// the relayer once per visitor.
const CDN_CACHE: &str = "public, max-age=5";
const WS_IDLE: Duration = Duration::from_secs(15 * 60);

type Blake2b256 = Blake2b<U32>;

fn blake2b256(bytes: &[u8]) -> [u8; 32] {
    Blake2b256::digest(bytes).into()
}

/// Messages reference their signer key by `blake2b256(0x07 || public key)`.
pub fn signer_key_id(public_key: &[u8]) -> Vec<u8> {
    let mut input = Vec::with_capacity(1 + public_key.len());
    input.push(SignatureScheme::MlDsa65.flag());
    input.extend_from_slice(public_key);
    blake2b256(&input).to_vec()
}

/// Fields bound by a public message signature.
pub struct CanonicalFields<'a> {
    pub group_id: &'a str,
    pub kind: &'a str,
    pub text: &'a str,
    pub shared_post_address: Option<&'a str>,
    pub reply_to: Option<Uuid>,
    pub mentions: &'a [String],
    pub attachments: &'a [PublicAttachmentRef],
    pub nonce: &'a str,
    pub created_at_ms: i64,
}

/// `myso-public-msg:v3:{group_id}:{kind}:{blake2b256(text) hex}:{shared_post_address}:
/// {reply_to}:{mentions}:{attachments}:{nonce}:{created_at_ms}`, signed as a MySo personal
/// message. Absent fields are empty; mentions are lowercase, sorted, deduplicated and
/// comma-joined; attachments are `id;mime_type;size;hash` in message order, comma-joined.
pub fn canonical_v3(fields: &CanonicalFields<'_>) -> String {
    let attachments: Vec<String> = fields
        .attachments
        .iter()
        .map(|a| format!("{};{};{};{}", a.id, a.mime_type, a.size, a.hash))
        .collect();
    format!(
        "{CANONICAL_PREFIX}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
        fields.group_id,
        fields.kind,
        hex::encode(blake2b256(fields.text.as_bytes())),
        fields.shared_post_address.unwrap_or(""),
        fields.reply_to.map(|id| id.to_string()).unwrap_or_default(),
        fields.mentions.join(","),
        attachments.join(","),
        fields.nonce,
        fields.created_at_ms,
    )
}

/// `0x` + 64 lowercase hex, left-padded.
fn normalize_address(raw: &str) -> Option<String> {
    let hex = raw.trim();
    let hex = hex.strip_prefix("0x").or_else(|| hex.strip_prefix("0X")).unwrap_or(hex);
    if hex.is_empty() || hex.len() > 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("0x{:0>64}", hex.to_ascii_lowercase()))
}

/// The host of a word that looks like a link: a scheme (`https://…`), `www.…`, or a bare
/// domain whose last label is 2–24 letters (`example.com/path`).
fn link_host(word: &str) -> Option<String> {
    let word = word
        .trim_matches(|c: char| !c.is_alphanumeric() && c != '/')
        .to_ascii_lowercase();
    if word.contains('@') {
        return None;
    }
    let (rest, explicit) = match word.split_once("://") {
        Some((_, rest)) => (rest, true),
        None => (word.as_str(), word.starts_with("www.")),
    };
    let host = rest
        .split(|c: char| !(c.is_alphanumeric() || c == '.' || c == '-'))
        .next()?
        .trim_end_matches('.');
    let host = host.strip_prefix("www.").unwrap_or(host);
    let tld = host.rsplit('.').next()?;
    let looks_like_domain = host.contains('.')
        && (2..=24).contains(&tld.len())
        && tld.chars().all(|c| c.is_ascii_alphabetic());
    (explicit && !host.is_empty() || looks_like_domain).then(|| host.to_string())
}

/// The first linked host not on the group's allowlist (subdomains of allowed domains pass).
fn first_disallowed_link(text: &str, allowlist: &[String]) -> Option<String> {
    text.split_whitespace().filter_map(link_host).find(|host| {
        !allowlist
            .iter()
            .any(|allowed| host == allowed || host.ends_with(&format!(".{allowed}")))
    })
}

fn limited(l: Limited) -> ApiError {
    ApiError::TooManyRequests {
        code: l.code,
        retry_after_secs: l.retry_after_secs,
    }
}

/// The client address as seen by the edge proxy: the last `X-Forwarded-For` hop (the one the
/// proxy appended; earlier entries are client-controlled), else `X-Real-IP`.
pub fn client_ip(headers: &HeaderMap) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit(',').next())
        .or_else(|| headers.get("x-real-ip").and_then(|v| v.to_str().ok()))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

fn cached<T: Serialize>(body: T) -> Response {
    (
        [(header::CACHE_CONTROL, HeaderValue::from_static(CDN_CACHE))],
        Json(body),
    )
        .into_response()
}

// === Wire types ===

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PublicMessageResponse {
    pub id: Uuid,
    pub group_id: String,
    pub order: i64,
    pub sender: String,
    pub kind: String,
    /// `None` once deleted.
    pub text: Option<String>,
    pub shared_post_address: Option<String>,
    pub reply_to: Option<Uuid>,
    pub mentions: Vec<String>,
    /// Download each from `GET /v1/public-attachments/{id}`.
    pub attachments: Vec<PublicAttachmentRef>,
    pub nonce: String,
    pub client_created_at_ms: i64,
    pub created_at: DateTime<Utc>,
    /// Hex `blake2b256(0x07 || public key)`; fetch the signature to verify.
    pub key_id: String,
    pub deleted: bool,
    /// Hidden pending review after member reports; content is withheld like a deletion.
    pub hidden: bool,
    /// Filled by history (with the viewer first among reactors) and reaction frames.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<PublicReactionSummary>,
}

impl From<PublicMessage> for PublicMessageResponse {
    fn from(m: PublicMessage) -> Self {
        let hidden = m.hidden_at.is_some() && m.deleted_at.is_none();
        let withheld = m.deleted_at.is_some() || hidden;
        let deleted = m.deleted_at.is_some();
        Self {
            id: m.id,
            group_id: m.group_id,
            order: m.seq,
            sender: m.sender,
            kind: m.kind,
            text: (!withheld).then_some(m.text),
            shared_post_address: if withheld { None } else { m.shared_post_address },
            reply_to: m.reply_to,
            mentions: if withheld { vec![] } else { m.mentions },
            attachments: if withheld { vec![] } else { m.attachments },
            nonce: m.nonce,
            client_created_at_ms: m.client_created_at_ms,
            created_at: m.created_at,
            key_id: hex::encode(m.key_id),
            deleted,
            hidden,
            reactions: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct PublicGroupResponse {
    pub group_id: String,
    pub name: String,
    pub handle: Option<String>,
    pub avatar_url: Option<String>,
    pub rules: Option<String>,
    pub creator: String,
    pub join_open: bool,
    pub slow_mode_secs: i32,
    pub announcements_only: bool,
    pub member_cap: i64,
    pub member_count: i64,
    pub staff: Vec<String>,
    /// The moderators among `staff`; the others are admins.
    pub moderators: Vec<String>,
    pub latest_order: i64,
    pub last_message_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    /// Staff took the group down: its messages are no longer served and it takes no posts.
    pub taken_down: bool,
}

impl From<PublicGroup> for PublicGroupResponse {
    fn from(g: PublicGroup) -> Self {
        Self {
            taken_down: g.is_taken_down(),
            join_open: g.join_mode == crate::models::public_group::JOIN_MODE_OPEN,
            announcements_only: g.posting_mode == POSTING_ADMINS_ONLY,
            group_id: g.group_id,
            name: g.name,
            handle: g.handle,
            avatar_url: g.avatar_url,
            rules: g.rules,
            creator: g.creator,
            slow_mode_secs: g.slow_mode_secs,
            member_cap: g.member_cap,
            member_count: g.member_count,
            staff: g.staff,
            moderators: g.moderators,
            latest_order: g.last_order,
            last_message_at: g.last_message_at,
            created_at: g.created_at,
        }
    }
}

// === Posting ===

#[derive(Debug, Deserialize)]
pub struct CreatePublicMessageRequest {
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub shared_post_address: Option<String>,
    #[serde(default)]
    pub reply_to: Option<Uuid>,
    #[serde(default)]
    pub mentions: Vec<String>,
    /// Ids from `POST /v1/public-attachments`, in display order.
    #[serde(default)]
    pub attachments: Vec<Uuid>,
    pub nonce: String,
    pub created_at_ms: i64,
    /// Base64 ML-DSA-65 signature (3,309 bytes) over [`canonical_v3`].
    pub message_signature: String,
    pub signature_version: i16,
}

/// Validated request, ready to verify and store.
#[derive(Debug, PartialEq)]
struct ValidatedPost {
    kind: String,
    text: String,
    shared_post_address: Option<String>,
    mentions: Vec<String>,
    nonce: String,
}

fn validate_post(req: &CreatePublicMessageRequest, now_ms: i64) -> Result<ValidatedPost, ApiError> {
    if req.signature_version != PUBLIC_SIGNATURE_VERSION {
        return Err(ApiError::BadRequest(format!(
            "public groups accept signature_version {PUBLIC_SIGNATURE_VERSION} only"
        )));
    }
    let kind = req.kind.as_deref().unwrap_or("text").to_string();
    if !ALLOWED_KINDS.contains(&kind.as_str()) {
        return Err(ApiError::BadRequest(format!(
            "kind must be one of {}",
            ALLOWED_KINDS.join(", ")
        )));
    }
    let chars = req.text.chars().count();
    if chars > MAX_TEXT_CHARS {
        return Err(ApiError::BadRequest(format!(
            "text is {chars} characters; the limit is {MAX_TEXT_CHARS}"
        )));
    }
    let shared_post_address = match (kind.as_str(), req.shared_post_address.as_deref()) {
        ("post", Some(raw)) => Some(normalize_address(raw).ok_or_else(|| {
            ApiError::BadRequest("shared_post_address must be 0x + up to 64 hex".into())
        })?),
        ("post", None) => {
            return Err(ApiError::BadRequest(
                "shared_post_address is required when kind is post".into(),
            ))
        }
        (_, Some(_)) => {
            return Err(ApiError::BadRequest(
                "shared_post_address is only valid when kind is post".into(),
            ))
        }
        (_, None) => None,
    };
    if req.attachments.len() > MAX_ATTACHMENTS {
        return Err(ApiError::BadRequest(format!(
            "at most {MAX_ATTACHMENTS} attachments per message"
        )));
    }
    if shared_post_address.is_none() && req.attachments.is_empty() && req.text.trim().is_empty() {
        return Err(ApiError::BadRequest("text must not be empty".into()));
    }
    let mut mentions = req
        .mentions
        .iter()
        .map(|m| normalize_address(m).ok_or_else(|| ApiError::BadRequest(format!("invalid mention {m}"))))
        .collect::<Result<Vec<_>, _>>()?;
    mentions.sort();
    mentions.dedup();
    if mentions.len() > MAX_MENTIONS {
        return Err(ApiError::BadRequest(format!(
            "at most {MAX_MENTIONS} mentions per message"
        )));
    }
    let nonce = req.nonce.trim().to_ascii_lowercase();
    if !NONCE_HEX_LEN.contains(&nonce.len()) || !nonce.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(ApiError::BadRequest("nonce must be 32–64 hex characters".into()));
    }
    if (req.created_at_ms - now_ms).abs() > MAX_CLOCK_SKEW_MS {
        return Err(ApiError::BadRequest(
            "created_at_ms is more than 5 minutes from the relayer clock".into(),
        ));
    }
    Ok(ValidatedPost {
        kind,
        text: req.text.clone(),
        shared_post_address,
        mentions,
        nonce,
    })
}

fn group_removed() -> ApiError {
    ApiError::ForbiddenWithCode {
        code: "GROUP_REMOVED",
        message: "This group was removed for breaking the rules".into(),
    }
}

/// Rejects posts from wallets muted or banned from public groups.
async fn check_restriction(state: &AppState, wallet: &str) -> Result<(), ApiError> {
    let Some(restriction) = state.public_groups.store().get_restriction(wallet).await? else {
        return Ok(());
    };
    let now = Utc::now();
    if !restriction.is_active(now) {
        return Ok(());
    }
    if restriction.kind == RESTRICTION_BANNED {
        return Err(ApiError::ForbiddenWithCode {
            code: "PUBLIC_BANNED",
            message: "You can no longer post in public groups because of repeated rule violations"
                .into(),
        });
    }
    let remaining = restriction.until.map(|until| until - now).unwrap_or_default();
    Err(ApiError::ForbiddenWithCode {
        code: "PUBLIC_MUTED",
        message: format!(
            "You're muted in public groups. You can post again in {}",
            short_duration(remaining)
        ),
    })
}

/// "23h", "45m", or "1m" at the least.
pub fn short_duration(d: chrono::Duration) -> String {
    let minutes = d.num_minutes().max(1);
    if minutes >= 60 {
        format!("{}h", (minutes + 59) / 60)
    } else {
        format!("{minutes}m")
    }
}

fn submit_scan(state: &AppState, message: &PublicMessage) {
    if !state.public_moderation.is_active() {
        return;
    }
    let link_hosts: Vec<String> = message.text.split_whitespace().filter_map(link_host).collect();
    state.public_moderation.submit(PublicScanJob {
        message_id: message.id,
        group_id: message.group_id.clone(),
        sender: message.sender.clone(),
        kind: message.kind.clone(),
        text: message.text.clone(),
        attachments: message
            .attachments
            .iter()
            .map(|a| PublicAttachmentScan {
                id: a.id,
                mime_type: a.mime_type.clone(),
            })
            .collect(),
        link_hosts,
        created_at: message.created_at.to_rfc3339(),
    });
}

fn group_of(auth: &AuthContext) -> String {
    auth.authorized_group.clone().unwrap_or_default()
}

/// POST /v1/public-messages
pub async fn create_public_message(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(req): Json<CreatePublicMessageRequest>,
) -> Result<(StatusCode, Json<PublicMessageResponse>), ApiError> {
    let group_id = group_of(&auth);
    let sender = auth.sender_address.clone();
    let group = state
        .public_groups
        .get(&group_id)
        .ok_or_else(|| ApiError::NotFound(format!("Public group not found: {group_id}")))?;
    if group.is_taken_down() {
        return Err(group_removed());
    }
    check_restriction(&state, &sender).await?;

    if !state
        .membership_store
        .has_permission(&group_id, &sender, MessagingPermission::MessagingSender)
    {
        return Err(ApiError::ForbiddenWithCode {
            code: "NOT_ALLOWED_TO_POST",
            message: "Join the group to post (muted and banned members can't post)".into(),
        });
    }
    if auth.zklogin || auth.scheme != SignatureScheme::MlDsa65 {
        return Err(ApiError::ForbiddenWithCode {
            code: "PQ_SIGNATURE_REQUIRED",
            message: "Public-group messages must be signed with an ML-DSA-65 key; recover your \
                      phrase key to post"
                .into(),
        });
    }

    let post = validate_post(&req, Utc::now().timestamp_millis())?;
    let is_staff = group.is_staff(&sender);
    if group.posting_mode == POSTING_ADMINS_ONLY && !is_staff {
        return Err(ApiError::ForbiddenWithCode {
            code: "ANNOUNCEMENTS_ONLY",
            message: "Only admins and moderators can post in this group".into(),
        });
    }
    let reply_author = match req.reply_to {
        Some(reply_to) => {
            let parent = state
                .public_groups
                .store()
                .get_message(reply_to)
                .await?
                .filter(|p| p.group_id.eq_ignore_ascii_case(&group_id) && !p.is_system())
                .ok_or_else(|| {
                    ApiError::BadRequest("reply_to is not a message in this group".into())
                })?;
            Some(parent.sender)
        }
        None => None,
    };

    let attachments = resolve_attachments(&state, &group_id, &sender, &req.attachments).await?;
    let signature = base64::engine::general_purpose::STANDARD
        .decode(req.message_signature.trim())
        .map_err(|_| ApiError::BadRequest("message_signature must be base64".into()))?;
    let canonical = canonical_v3(&CanonicalFields {
        group_id: &group_id,
        kind: &post.kind,
        text: &post.text,
        shared_post_address: post.shared_post_address.as_deref(),
        reply_to: req.reply_to,
        mentions: &post.mentions,
        attachments: &attachments,
        nonce: &post.nonce,
        created_at_ms: req.created_at_ms,
    });
    verify_signature(canonical.as_bytes(), &signature, &auth.public_key, SignatureScheme::MlDsa65)
        .map_err(|e| ApiError::BadRequest(format!("Message signature verification failed: {e}")))?;

    // New-account rules; staff are exempt. Unknown age (not configured / lookup failed) skips.
    if !is_staff {
        if let AccountAge::Known(age) = state
            .account_age
            .age(&sender, Utc::now().timestamp_millis())
            .await
        {
            if age < LINK_MIN_ACCOUNT_AGE {
                if let Some(host) = first_disallowed_link(&post.text, &group.link_allowlist) {
                    return Err(ApiError::ForbiddenWithCode {
                        code: "LINKS_NOT_ALLOWED_YET",
                        message: format!(
                            "New accounts can't post links to {host} in this group yet"
                        ),
                    });
                }
            }
            if age < NEW_ACCOUNT_AGE {
                state
                    .public_limits
                    .check_new_account(&sender)
                    .await
                    .map_err(limited)?;
            }
        }
    }

    let text_hash = hex::encode(blake2b256(post.text.as_bytes()));
    let slow_mode = u32::try_from(group.slow_mode_secs).unwrap_or(0);
    state
        .public_limits
        .check_post(&sender, &group_id, &text_hash, slow_mode, is_staff)
        .await
        .map_err(limited)?;

    let message = PublicMessage {
        id: Uuid::new_v4(),
        group_id: group_id.clone(),
        seq: 0,
        sender,
        kind: post.kind,
        text: post.text,
        shared_post_address: post.shared_post_address,
        reply_to: req.reply_to,
        mentions: post.mentions,
        nonce: post.nonce,
        client_created_at_ms: req.created_at_ms,
        key_id: signer_key_id(&auth.public_key),
        created_at: Utc::now(),
        deleted_at: None,
        deleted_by: None,
        hidden_at: None,
        attachments,
    };
    let signature = PublicMessageSignature {
        signature,
        public_key: auth.public_key.clone(),
        multisig_public_key: auth.multisig.as_ref().map(|m| m.multisig_public_key.clone()),
        member_index: auth.multisig.as_ref().map(|m| i16::from(m.member_index)),
    };
    let inserted = state
        .public_groups
        .store()
        .insert_message(message, signature)
        .await?;
    if !inserted.created {
        return Ok((StatusCode::OK, Json(inserted.message.into())));
    }

    let stored = inserted.message;
    state
        .public_groups
        .note_message(&group_id, stored.seq, stored.created_at, &stored.sender);
    submit_scan(&state, &stored);
    let wire = PublicMessageResponse::from(stored);
    // Postgres fans out through NOTIFY (every instance, this one included).
    if state.realtime_enabled && state.inline_realtime_publish {
        state
            .realtime_hub
            .publish_public_message(&group_id, PublicFrame::Created, wire.clone());
    }
    let announcement = group.posting_mode == POSTING_ADMINS_ONLY && is_staff;
    spawn_public_push(&state, wire.clone(), reply_author, announcement);
    Ok((StatusCode::CREATED, Json(wire)))
}

/// Who a public message pushes: everyone for an announcement; otherwise the mentioned members,
/// the replied-to author, and members who set the group to `all`. Members who set `none` are
/// dropped later by the push service; the default (`mentions`) needs nothing stored.
pub async fn public_push_recipients(
    state: &AppState,
    message: &PublicMessageResponse,
    reply_author: Option<&str>,
    announcement: bool,
) -> Vec<String> {
    push_recipients(
        state,
        &message.group_id,
        &message.sender,
        &message.mentions,
        reply_author,
        announcement,
    )
    .await
}

async fn push_recipients(
    state: &AppState,
    group_id: &str,
    sender: &str,
    mentions: &[String],
    reply_author: Option<&str>,
    announcement: bool,
) -> Vec<String> {
    let is_member = |wallet: &str| {
        state
            .membership_store
            .has_permission(group_id, wallet, MessagingPermission::MessagingReader)
    };
    let members = state.membership_store.list_member_addresses(group_id);
    let mut targets: std::collections::BTreeSet<String> = if announcement {
        members.into_iter().collect()
    } else {
        let mut addressed: std::collections::BTreeSet<String> = mentions.iter().cloned().collect();
        addressed.extend(reply_author.map(str::to_ascii_lowercase));
        match state
            .storage
            .list_notification_modes(group_id, &members)
            .await
        {
            // Members without a stored preference get every message.
            Ok(modes) => members
                .into_iter()
                .filter(|wallet| match modes.get(wallet).map(String::as_str) {
                    Some("none") => false,
                    Some("mentions") => addressed.contains(&wallet.to_ascii_lowercase()),
                    _ => true,
                })
                .collect(),
            Err(e) => {
                tracing::warn!("public push: notification modes for {group_id}: {e}");
                addressed
            }
        }
    };
    targets.remove(&sender.to_ascii_lowercase());
    targets.into_iter().filter(|w| is_member(w)).collect()
}

/// Wallets `viewer` blocked, left out of what that viewer is shown. Fails open (nothing hidden)
/// when the social server can't be read.
async fn viewer_blocked(state: &AppState, viewer: Option<&str>) -> Vec<String> {
    let Some(viewer) = viewer else { return Vec::new() };
    match state.block_check.blocked_by(viewer).await {
        Ok(list) => list,
        Err(e) => {
            tracing::warn!("public groups: blocked list for {viewer} unavailable: {e}");
            Vec::new()
        }
    }
}

/// Most recipients one push checks against the block list; past it (only very large
/// announcements) the push goes out unfiltered rather than making thousands of lookups.
const PUSH_BLOCK_CHECK_MAX: usize = 500;
/// Block lookups in flight at once for one push.
const PUSH_BLOCK_CHECK_CONCURRENCY: usize = 16;

/// Drops recipients who blocked `sender` or whom `sender` blocked. Fails open: a lookup error
/// keeps the recipient, so a block-service outage never silences a group.
async fn drop_blocked_recipients(state: &AppState, sender: &str, recipients: Vec<String>) -> Vec<String> {
    use futures_util::stream::{self, StreamExt};
    if !state.block_check.is_enabled() || recipients.is_empty() || recipients.len() > PUSH_BLOCK_CHECK_MAX {
        return recipients;
    }
    let sender = sender.to_ascii_lowercase();
    stream::iter(recipients)
        .map(|recipient| {
            let state = state.clone();
            let sender = sender.clone();
            async move {
                match state.block_check.check_either_blocked(&sender, &recipient).await {
                    Ok(true) => None,
                    Ok(false) => Some(recipient),
                    Err(e) => {
                        tracing::warn!("public push: block check {sender}/{recipient} failed: {e}");
                        Some(recipient)
                    }
                }
            }
        })
        .buffer_unordered(PUSH_BLOCK_CHECK_CONCURRENCY)
        .filter_map(|kept| async move { kept })
        .collect()
        .await
}

fn spawn_public_push(
    state: &AppState,
    message: PublicMessageResponse,
    reply_author: Option<String>,
    announcement: bool,
) {
    if !state.push_service.is_enabled() {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        let recipients =
            public_push_recipients(&state, &message, reply_author.as_deref(), announcement).await;
        let decision = state
            .public_push
            .record(&message.group_id, recipients.len())
            .await;
        if decision.flush > 0 {
            send_public_digest(&state, &message.group_id, decision.flush).await;
        }
        // Announcements always push each member; otherwise a bundled group only pushes the
        // members this message mentions or replies to, and the rest wait for the digest.
        let recipients = match decision.mode {
            PushMode::Bundled if !announcement => {
                split_addressed(recipients, &message.mentions, reply_author.as_deref()).0
            }
            _ => recipients,
        };
        let recipients = drop_blocked_recipients(&state, &message.sender, recipients).await;
        if recipients.is_empty() {
            return;
        }
        let wire = serde_json::to_value(&message).ok();
        let attribution = crate::models::MessageAttribution::human_message();
        let member_count = recipients.len();
        state
            .push_service
            .push_to_recipients(
                &state.storage,
                &state.notification_push,
                state.push_service.visible_alerts(),
                &crate::services::push::PushMessage {
                    group_id: &message.group_id,
                    message_id: message.id,
                    sender: &message.sender,
                    attribution: &attribution,
                    message_kind: PUBLIC_PUSH_KIND,
                    message_wire: wire.as_ref(),
                },
                recipients,
                member_count,
            )
            .await;
    });
}

/// One "N new messages" push to each member who wants every message.
pub async fn send_public_digest(state: &AppState, group_id: &str, count: u32) {
    let recipients = push_recipients(state, group_id, "", &[], None, false).await;
    if recipients.is_empty() {
        return;
    }
    let group_name = state
        .public_groups
        .get(group_id)
        .map(|g| g.name)
        .unwrap_or_default();
    let wire = serde_json::json!({ "group_id": group_id, "group_name": group_name, "count": count });
    let attribution = crate::models::MessageAttribution::human_message();
    let member_count = recipients.len();
    state
        .push_service
        .push_to_recipients(
            &state.storage,
            &state.notification_push,
            state.push_service.visible_alerts(),
            &crate::services::push::PushMessage {
                group_id,
                message_id: Uuid::new_v4(),
                sender: "",
                attribution: &attribution,
                message_kind: PUBLIC_DIGEST_PUSH_KIND,
                message_wire: Some(&wire),
            },
            recipients,
            member_count,
        )
        .await;
}

/// Sends digests for bundled groups as their interval comes due.
pub async fn run_public_digests(state: AppState) {
    let mut tick = tokio::time::interval(DIGEST_TICK);
    loop {
        tick.tick().await;
        for digest in state.public_push.take_due().await {
            send_public_digest(&state, &digest.group_id, digest.count).await;
        }
    }
}

pub const PUBLIC_DIGEST_PUSH_KIND: &str = "public_digest";
const DIGEST_TICK: Duration = Duration::from_secs(5);
pub const PUBLIC_PUSH_KIND: &str = "public";

pub const PUBLIC_REACTION_PUSH_KIND: &str = "public_reaction";
/// Characters of the reacted-to message quoted in the author's push.
const REACTION_PUSH_QUOTE_CHARS: usize = 80;

#[derive(Debug, Deserialize)]
pub struct ReactPublicMessageRequest {
    pub message_id: Uuid,
    pub emoji: String,
    pub add: bool,
}

#[derive(Debug, Serialize)]
pub struct ReactPublicMessageResponse {
    pub message_id: Uuid,
    pub reactions: Vec<PublicReactionSummary>,
}

/// POST /v1/public-messages/react — members add or remove an emoji on a visible message.
/// Only the message's author is pushed, and at most once per reactor and message in ten minutes.
pub async fn react_public_message(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(req): Json<ReactPublicMessageRequest>,
) -> Result<Json<ReactPublicMessageResponse>, ApiError> {
    let group_id = group_of(&auth);
    let reactor = auth.sender_address.to_ascii_lowercase();
    let group = state
        .public_groups
        .get(&group_id)
        .ok_or_else(|| ApiError::NotFound(format!("Public group not found: {group_id}")))?;
    if group.is_taken_down() {
        return Err(group_removed());
    }
    check_restriction(&state, &reactor).await?;
    if !state
        .membership_store
        .has_permission(&group_id, &reactor, MessagingPermission::MessagingSender)
    {
        return Err(ApiError::ForbiddenWithCode {
            code: "NOT_ALLOWED_TO_REACT",
            message: "Join the group to react (muted and banned members can't react)".into(),
        });
    }
    let emoji = req.emoji.trim();
    if !valid_reaction_emoji(emoji) {
        return Err(ApiError::BadRequest("emoji must be a single emoji".into()));
    }
    let store = state.public_groups.store();
    let message = store
        .get_message(req.message_id)
        .await?
        .filter(|m| m.group_id.eq_ignore_ascii_case(&group_id) && !m.is_system())
        .filter(|m| m.deleted_at.is_none() && m.hidden_at.is_none())
        .ok_or_else(|| ApiError::NotFound(format!("Message not found: {}", req.message_id)))?;
    state
        .public_limits
        .check_reaction(&reactor)
        .await
        .map_err(limited)?;
    if req.add && store.count_reactions_by(message.id, &reactor).await? >= MAX_EMOJIS_PER_REACTOR {
        let mine = store.reaction_summaries(&[message.id], Some(&reactor), &[]).await?;
        let already = mine.get(&message.id).is_some_and(|list| {
            list.iter()
                .any(|s| s.emoji == emoji && s.reactors.first() == Some(&reactor))
        });
        if !already {
            return Err(ApiError::ForbiddenWithCode {
                code: "TOO_MANY_REACTIONS",
                message: format!("You can add up to {MAX_EMOJIS_PER_REACTOR} reactions to a message"),
            });
        }
    }
    let changed = store.set_reaction(&message, &reactor, emoji, req.add).await?;
    let hidden = viewer_blocked(&state, Some(&reactor)).await;
    let reactions = store
        .reaction_summaries(&[message.id], Some(&reactor), &hidden)
        .await?
        .remove(&message.id)
        .unwrap_or_default();
    if changed && state.realtime_enabled && state.inline_realtime_publish {
        let mut wire = PublicMessageResponse::from(message.clone());
        wire.reactions = store
            .reaction_summaries(&[message.id], None, &[])
            .await?
            .remove(&message.id)
            .unwrap_or_default();
        state
            .realtime_hub
            .publish_public_message(&group_id, PublicFrame::Reacted, wire);
    }
    if changed && req.add && !message.sender.eq_ignore_ascii_case(&reactor) {
        spawn_reaction_push(&state, message, reactor, emoji.to_string(), group.name.clone());
    }
    Ok(Json(ReactPublicMessageResponse {
        message_id: req.message_id,
        reactions,
    }))
}

fn reaction_quote(message: &PublicMessage) -> String {
    let text = message.text.trim();
    if text.is_empty() || crate::models::gif_url_in(text).is_some() {
        return match message.attachments.first().map(|a| a.mime_type.as_str()) {
            Some(m) if m.starts_with("video/") => "a video".into(),
            Some(_) => "a photo".into(),
            None if !text.is_empty() => "a GIF".into(),
            None => "your message".into(),
        };
    }
    let mut quote: String = text.chars().take(REACTION_PUSH_QUOTE_CHARS).collect();
    if text.chars().count() > REACTION_PUSH_QUOTE_CHARS {
        quote.push('…');
    }
    format!("\u{201C}{quote}\u{201D}")
}

fn spawn_reaction_push(
    state: &AppState,
    message: PublicMessage,
    reactor: String,
    emoji: String,
    group_name: String,
) {
    if !state.push_service.is_enabled() {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        let author = message.sender.to_ascii_lowercase();
        if !state
            .membership_store
            .has_permission(&message.group_id, &author, MessagingPermission::MessagingReader)
        {
            return;
        }
        match state
            .storage
            .list_notification_modes(&message.group_id, std::slice::from_ref(&author))
            .await
        {
            Ok(modes) if modes.get(&author).map(String::as_str) == Some("none") => return,
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("reaction push: notification mode for {author}: {e}");
                return;
            }
        }
        if drop_blocked_recipients(&state, &reactor, vec![author.clone()])
            .await
            .is_empty()
        {
            return;
        }
        if !state
            .public_limits
            .take_reaction_push(&message.id.to_string(), &reactor)
            .await
        {
            return;
        }
        let name = state
            .account_age
            .display_name(&reactor)
            .await
            .unwrap_or_else(|| "Someone".into());
        let quote = reaction_quote(&message);
        let body = if quote == "your message" {
            format!("{name} reacted {emoji} to your message")
        } else if quote.starts_with('\u{201C}') {
            format!("{name} reacted {emoji} to {quote}")
        } else {
            format!("{name} reacted {emoji} to your {}", quote.trim_start_matches("a "))
        };
        let wire = serde_json::json!({
            "group_id": message.group_id,
            "group_name": group_name,
            "message_id": message.id,
            "reactor": reactor,
            "emoji": emoji,
            "text": body,
        });
        let attribution = crate::models::MessageAttribution::human_message();
        state
            .push_service
            .push_to_recipients(
                &state.storage,
                &state.notification_push,
                state.push_service.visible_alerts(),
                &crate::services::push::PushMessage {
                    group_id: &message.group_id,
                    message_id: Uuid::new_v4(),
                    sender: &reactor,
                    attribution: &attribution,
                    message_kind: PUBLIC_REACTION_PUSH_KIND,
                    message_wire: Some(&wire),
                },
                vec![author],
                1,
            )
            .await;
    });
}

#[derive(Debug, Deserialize)]
pub struct DeletePublicMessageRequest {
    pub message_id: Uuid,
}

/// POST /v1/public-messages/delete — the author, or staff / `MessagingDeleter` holders.
pub async fn delete_public_message(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(req): Json<DeletePublicMessageRequest>,
) -> Result<Json<PublicMessageResponse>, ApiError> {
    let group_id = group_of(&auth);
    let group = state
        .public_groups
        .get(&group_id)
        .ok_or_else(|| ApiError::NotFound(format!("Public group not found: {group_id}")))?;
    let store = state.public_groups.store();
    let message = store
        .get_message(req.message_id)
        .await?
        .filter(|m| m.group_id.eq_ignore_ascii_case(&group_id) && !m.is_system())
        .ok_or_else(|| ApiError::NotFound(format!("Message not found: {}", req.message_id)))?;

    let sender = &auth.sender_address;
    let allowed = message.sender.eq_ignore_ascii_case(sender)
        || group.is_staff(sender)
        || state
            .membership_store
            .has_permission(&group_id, sender, MessagingPermission::MessagingDeleter);
    if !allowed {
        return Err(ApiError::Forbidden(
            "Only the author or a moderator can delete this message".into(),
        ));
    }
    let deleted = store
        .delete_message(req.message_id, sender)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("Message not found: {}", req.message_id)))?;
    let wire = PublicMessageResponse::from(deleted);
    if state.realtime_enabled && state.inline_realtime_publish {
        state
            .realtime_hub
            .publish_public_message(&group_id, PublicFrame::Withheld, wire.clone());
    }
    Ok(Json(wire))
}

// === Attachments ===

const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// Uploads not posted by a message within this long are no longer served.
const UNPOSTED_ATTACHMENT_TTL: chrono::Duration = chrono::Duration::hours(1);
/// Attachment ids are immutable, so caches can keep them for good.
const ATTACHMENT_CACHE: &str = "public, max-age=31536000, immutable";

fn attachment_key(group_id: &str, id: &Uuid) -> String {
    format!("public-attachments/{}/{id}", group_id.to_ascii_lowercase())
}

/// Checks the declared type against the file's leading bytes, so nothing but an image or video
/// is ever served from the relayer's origin. Returns the size cap for the type.
fn sniff_media(mime_type: &str, bytes: &[u8]) -> Result<usize, ApiError> {
    let video_cap = super::attachments::max_attachment_bytes();
    let (matches, cap) = match mime_type {
        "image/jpeg" => (bytes.starts_with(&[0xFF, 0xD8, 0xFF]), MAX_IMAGE_BYTES),
        "image/png" => (bytes.starts_with(b"\x89PNG\r\n\x1a\n"), MAX_IMAGE_BYTES),
        "image/gif" => (
            bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
            MAX_IMAGE_BYTES,
        ),
        "image/webp" => (
            bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
            MAX_IMAGE_BYTES,
        ),
        "video/mp4" | "video/quicktime" => (bytes.len() >= 12 && &bytes[4..8] == b"ftyp", video_cap),
        _ => {
            return Err(ApiError::BadRequest(
                "mime_type must be image/jpeg, image/png, image/gif, image/webp, video/mp4 or \
                 video/quicktime"
                    .into(),
            ))
        }
    };
    if !matches {
        return Err(ApiError::BadRequest(format!("file is not {mime_type}")));
    }
    Ok(cap)
}

#[derive(Debug, Deserialize)]
pub struct UploadPublicAttachmentRequest {
    pub mime_type: String,
    /// Base64 (standard) file bytes.
    pub data: String,
    /// Pixel size of a photo or video, so viewers can size its bubble before it loads.
    pub width: Option<i32>,
    pub height: Option<i32>,
}

/// Largest side a reported media size may claim.
const MEDIA_DIMENSION_MAX: i32 = 16_384;

/// Both sides in range, or neither: a half or absurd size is dropped rather than rejected.
fn media_dimensions(width: Option<i32>, height: Option<i32>) -> (Option<i32>, Option<i32>) {
    match (width, height) {
        (Some(w), Some(h)) if (1..=MEDIA_DIMENSION_MAX).contains(&w) && (1..=MEDIA_DIMENSION_MAX).contains(&h) => {
            (Some(w), Some(h))
        }
        _ => (None, None),
    }
}

/// POST /v1/public-attachments (signed `{group_id, sender_address, timestamp, mime_type, data}`)
pub async fn upload_public_attachment(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(req): Json<UploadPublicAttachmentRequest>,
) -> Result<(StatusCode, Json<PublicAttachmentRef>), ApiError> {
    let group_id = group_of(&auth);
    let group = state
        .public_groups
        .get(&group_id)
        .ok_or_else(|| ApiError::NotFound(format!("Public group not found: {group_id}")))?;
    if !state.membership_store.has_permission(
        &group.group_id,
        &auth.sender_address,
        MessagingPermission::MessagingSender,
    ) {
        return Err(ApiError::ForbiddenWithCode {
            code: "NOT_ALLOWED_TO_POST",
            message: "Join the group to upload".into(),
        });
    }
    let object_store = state
        .attachment_store
        .as_ref()
        .ok_or_else(|| ApiError::Internal("attachment storage is not configured".into()))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(req.data.trim())
        .map_err(|_| ApiError::BadRequest("data must be base64".into()))?;
    if bytes.is_empty() {
        return Err(ApiError::BadRequest("attachment is empty".into()));
    }
    let mime_type = req.mime_type.trim().to_ascii_lowercase();
    let cap = sniff_media(&mime_type, &bytes)?;
    if bytes.len() > cap {
        return Err(ApiError::PayloadTooLarge(format!("{mime_type} is limited to {cap} bytes")));
    }
    let (width, height) = if mime_type.starts_with("image/") || mime_type.starts_with("video/") {
        media_dimensions(req.width, req.height)
    } else {
        (None, None)
    };
    let attachment = PublicAttachment {
        width,
        height,
        id: Uuid::new_v4(),
        group_id: group.group_id.clone(),
        uploader: auth.sender_address.clone(),
        mime_type,
        size: i64::try_from(bytes.len()).unwrap_or(i64::MAX),
        hash: hex::encode(blake2b256(&bytes)),
        message_id: None,
        created_at: Utc::now(),
    };
    object_store
        .put_object(&attachment_key(&group.group_id, &attachment.id), bytes)
        .await
        .map_err(|e| {
            tracing::warn!("public attachment upload failed group={}: {e}", group.group_id);
            ApiError::Internal("attachment upload failed".into())
        })?;
    state
        .public_groups
        .store()
        .insert_attachment(attachment.clone())
        .await?;
    Ok((StatusCode::CREATED, Json(attachment.to_ref())))
}

/// The sender's own, not-yet-posted uploads to this group, in request order.
async fn resolve_attachments(
    state: &AppState,
    group_id: &str,
    sender: &str,
    ids: &[Uuid],
) -> Result<Vec<PublicAttachmentRef>, ApiError> {
    let mut refs = Vec::with_capacity(ids.len());
    for id in ids {
        let attachment = state
            .public_groups
            .store()
            .get_attachment(*id)
            .await?
            .filter(|a| {
                a.group_id.eq_ignore_ascii_case(group_id)
                    && a.uploader.eq_ignore_ascii_case(sender)
                    && a.message_id.is_none()
            })
            .ok_or_else(|| {
                ApiError::BadRequest(format!("attachment {id} isn't an unposted upload of yours"))
            })?;
        if refs.iter().any(|r: &PublicAttachmentRef| r.id == attachment.id) {
            return Err(ApiError::BadRequest(format!("attachment {id} is listed twice")));
        }
        refs.push(attachment.to_ref());
    }
    Ok(refs)
}

/// GET /v1/public-attachments/:id — served while its message is visible (or, before posting,
/// for an hour).
pub async fn download_public_attachment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    check_ip(&state, &headers, IpBucket::History).await?;
    let not_found = || ApiError::NotFound(format!("Attachment not found: {id}"));
    let store = state.public_groups.store();
    let attachment = store.get_attachment(id).await?.ok_or_else(not_found)?;
    let visible = match attachment.message_id {
        Some(message_id) => store
            .get_message(message_id)
            .await?
            .is_some_and(|m| m.deleted_at.is_none() && m.hidden_at.is_none()),
        None => Utc::now() - attachment.created_at < UNPOSTED_ATTACHMENT_TTL,
    };
    if !visible {
        return Err(not_found());
    }
    let object_store = state
        .attachment_store
        .as_ref()
        .ok_or_else(|| ApiError::Internal("attachment storage is not configured".into()))?;
    let content_type = HeaderValue::from_str(&attachment.mime_type)
        .map_err(|_| ApiError::Internal("bad stored mime type".into()))?;
    let size = u64::try_from(attachment.size).unwrap_or(0);
    let key = attachment_key(&attachment.group_id, &id);
    let read_failed = |e| {
        tracing::warn!("public attachment read failed id={id}: {e}");
        not_found()
    };
    let common = [
        (header::CONTENT_TYPE, content_type),
        (header::CACHE_CONTROL, HeaderValue::from_static(ATTACHMENT_CACHE)),
        (header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
        (header::CONTENT_DISPOSITION, HeaderValue::from_static("inline")),
        (header::ACCEPT_RANGES, HeaderValue::from_static("bytes")),
    ];
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(|v| parse_byte_range(v, size));
    match range {
        None => {
            let bytes = object_store.get_object(&key).await.map_err(read_failed)?;
            Ok((StatusCode::OK, common, bytes).into_response())
        }
        Some(None) => Ok((
            StatusCode::RANGE_NOT_SATISFIABLE,
            [
                (header::CONTENT_RANGE, HeaderValue::from_str(&format!("bytes */{size}")).unwrap()),
                (header::ACCEPT_RANGES, HeaderValue::from_static("bytes")),
            ],
        )
            .into_response()),
        Some(Some((start, end))) => {
            let bytes = object_store
                .get_object_range(&key, start, end)
                .await
                .map_err(read_failed)?;
            let content_range = HeaderValue::from_str(&format!("bytes {start}-{end}/{size}"))
                .map_err(|_| ApiError::Internal("bad content range".into()))?;
            Ok((
                StatusCode::PARTIAL_CONTENT,
                common,
                [(header::CONTENT_RANGE, content_range)],
                bytes,
            )
                .into_response())
        }
    }
}

/// A single `bytes=` range against an object of `size` bytes, as inclusive `(start, end)`.
/// `None` when it can't be satisfied.
fn parse_byte_range(value: &str, size: u64) -> Option<(u64, u64)> {
    let spec = value.trim().strip_prefix("bytes=")?.trim();
    if spec.contains(',') || size == 0 {
        return None;
    }
    let (first, last) = spec.split_once('-')?;
    let (first, last) = (first.trim(), last.trim());
    let (start, end) = if first.is_empty() {
        let suffix: u64 = last.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        (size.saturating_sub(suffix), size - 1)
    } else {
        let start: u64 = first.parse().ok()?;
        let end = if last.is_empty() { size - 1 } else { last.parse::<u64>().ok()?.min(size - 1) };
        (start, end)
    };
    (start <= end && start < size).then_some((start, end))
}

// === Reports ===

/// Distinct members reporting a message before it's hidden pending review.
pub const MESSAGE_HIDE_REPORTERS: i64 = 3;
/// Open reports on a group (any target) before it leaves discovery pending review...
pub const GROUP_HIDE_REPORTS: i64 = 10;
/// ...or reports from more than this share of its members (basis points: 100 = 1%).
pub const GROUP_HIDE_REPORTER_BPS: i64 = 100;
const REPORT_REASONS: [&str; 5] = ["spam", "harassment", "scam", "illegal", "other"];
const REPORT_NOTE_MAX_CHARS: usize = 200;

#[derive(Debug, Deserialize)]
pub struct ReportPublicRequest {
    /// Absent to report the group itself.
    #[serde(default)]
    pub message_id: Option<Uuid>,
    pub reason: String,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ReportPublicResponse {
    /// False when this member had already reported the target.
    pub recorded: bool,
    pub message_hidden: bool,
    pub group_hidden: bool,
}

/// Whether a group's open reports cross the discovery-hiding thresholds.
pub fn group_should_hide(open_reports: i64, reporters: i64, member_count: i64) -> bool {
    open_reports >= GROUP_HIDE_REPORTS
        || (member_count > 0 && reporters * 10_000 > member_count * GROUP_HIDE_REPORTER_BPS)
}

/// POST /v1/public-messages/report — members only; one report per member and target.
pub async fn report_public(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(req): Json<ReportPublicRequest>,
) -> Result<Json<ReportPublicResponse>, ApiError> {
    let group_id = group_of(&auth);
    let group = state
        .public_groups
        .get(&group_id)
        .ok_or_else(|| ApiError::NotFound(format!("Public group not found: {group_id}")))?;
    let reporter = auth.sender_address.clone();
    if !state
        .membership_store
        .has_permission(&group_id, &reporter, MessagingPermission::MessagingReader)
    {
        return Err(ApiError::Forbidden("Join the group to report it".into()));
    }
    let reason = req.reason.trim().to_ascii_lowercase();
    if !REPORT_REASONS.contains(&reason.as_str()) {
        return Err(ApiError::BadRequest(format!(
            "reason must be one of {}",
            REPORT_REASONS.join(", ")
        )));
    }
    let note = req
        .note
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string);
    if note
        .as_deref()
        .is_some_and(|n| n.chars().count() > REPORT_NOTE_MAX_CHARS)
    {
        return Err(ApiError::BadRequest(format!(
            "note is limited to {REPORT_NOTE_MAX_CHARS} characters"
        )));
    }
    let store = state.public_groups.store();
    if let Some(message_id) = req.message_id {
        let message = store
            .get_message(message_id)
            .await?
            .filter(|m| m.group_id.eq_ignore_ascii_case(&group_id) && !m.is_system())
            .ok_or_else(|| ApiError::NotFound(format!("Message not found: {message_id}")))?;
        if message.sender.eq_ignore_ascii_case(&reporter) {
            return Err(ApiError::BadRequest("You can't report your own message".into()));
        }
    }

    let recorded = store
        .insert_report(crate::models::PublicReport {
            id: Uuid::new_v4(),
            group_id: group.group_id.clone(),
            message_id: req.message_id,
            reporter,
            reason,
            note,
            status: crate::models::public_group::REPORT_OPEN.to_string(),
            created_at: Utc::now(),
            resolved_at: None,
        })
        .await?;

    let mut message_hidden = false;
    if let Some(message_id) = req.message_id {
        if store.count_open_message_reporters(message_id).await? >= MESSAGE_HIDE_REPORTERS {
            if let Some(hidden) = store.set_message_hidden(message_id, true).await? {
                message_hidden = true;
                publish_withheld(&state, hidden);
            }
        }
    }
    let (open_reports, reporters) = store.count_open_group_reports(&group.group_id).await?;
    let group_hidden = group.hidden
        || (group_should_hide(open_reports, reporters, group.member_count)
            && state.public_groups.set_hidden(&group.group_id, true).await);
    Ok(Json(ReportPublicResponse {
        recorded,
        message_hidden,
        group_hidden,
    }))
}

/// Withheld (hidden or deleted) messages reach open threads as a `public_message.deleted`
/// frame so clients replace the content.
fn publish_withheld(state: &AppState, message: PublicMessage) {
    // Postgres stores fan out through NOTIFY.
    if state.realtime_enabled && state.inline_realtime_publish {
        let group_id = message.group_id.clone();
        state
            .realtime_hub
            .publish_public_message(&group_id, PublicFrame::Withheld, message.into());
    }
}

// === Review queue (internal) ===

#[derive(Debug, Deserialize)]
pub struct ReportQueueQuery {
    pub status: Option<String>,
    pub limit: Option<i64>,
}

/// GET /internal/public-reports?status=open&limit=
pub async fn list_public_reports(
    State(state): State<AppState>,
    Query(q): Query<ReportQueueQuery>,
) -> Result<Json<Vec<crate::models::PublicReport>>, ApiError> {
    let status = q
        .status
        .unwrap_or_else(|| crate::models::public_group::REPORT_OPEN.to_string());
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    Ok(Json(
        state.public_groups.store().list_reports(&status, limit).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct ResolveReportsRequest {
    pub group_id: String,
    /// Absent for reports on the group itself.
    #[serde(default)]
    pub message_id: Option<Uuid>,
    /// `dismiss` (unhide) or `remove` (delete the message / keep the group hidden).
    pub action: String,
}

#[derive(Debug, Serialize)]
pub struct ResolveReportsResponse {
    pub closed: u64,
}

/// Operator account recorded as `deleted_by` when a review removes a message.
pub const REVIEW_ACTOR: &str = "relayer-review";

/// POST /internal/public-reports/resolve — closes every open report on the target.
pub async fn resolve_public_reports(
    State(state): State<AppState>,
    Json(req): Json<ResolveReportsRequest>,
) -> Result<Json<ResolveReportsResponse>, ApiError> {
    let group = state
        .public_groups
        .get(&req.group_id)
        .ok_or_else(|| ApiError::NotFound(format!("Public group not found: {}", req.group_id)))?;
    let store = state.public_groups.store();
    let dismiss = match req.action.as_str() {
        "dismiss" => true,
        "remove" => false,
        _ => return Err(ApiError::BadRequest("action must be dismiss or remove".into())),
    };
    let status = if dismiss {
        crate::models::public_group::REPORT_DISMISSED
    } else {
        crate::models::public_group::REPORT_ACTIONED
    };
    let closed = store
        .resolve_reports(&group.group_id, req.message_id, status)
        .await?;

    match (req.message_id, dismiss) {
        (Some(message_id), true) => {
            if let Some(message) = store.set_message_hidden(message_id, false).await? {
                if message.deleted_at.is_none()
                    && state.realtime_enabled
                    && state.inline_realtime_publish
                {
                    let group_id = message.group_id.clone();
                    state
                        .realtime_hub
                        .publish_public_message(&group_id, PublicFrame::Restored, message.into());
                }
            }
        }
        (Some(message_id), false) => {
            if let Some(message) = store.delete_message(message_id, REVIEW_ACTOR).await? {
                publish_withheld(&state, message);
            }
        }
        (None, hide) => {
            state.public_groups.set_hidden(&group.group_id, !hide).await;
        }
    }
    // Dismissing one target may bring the group back under the thresholds.
    if dismiss && req.message_id.is_some() {
        let (open, reporters) = store.count_open_group_reports(&group.group_id).await?;
        if !group_should_hide(open, reporters, group.member_count) {
            state.public_groups.set_hidden(&group.group_id, false).await;
        }
    }
    Ok(Json(ResolveReportsResponse { closed }))
}

// === Automatic moderation (internal, called by dripdrop-backend) ===

#[derive(Debug, Deserialize)]
pub struct ModerationHideRequest {
    pub message_id: Uuid,
    pub hidden: bool,
    /// The rule broken, for the group staff's digest. Required when hiding.
    #[serde(default)]
    pub rule: Option<String>,
    /// "Full Name @handle" of the poster, for the digest.
    #[serde(default)]
    pub poster_label: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ModerationHideResponse {
    pub group_id: String,
    pub sender: String,
    pub hidden: bool,
}

/// POST /internal/public-messages/hide — hides or restores a message after an automatic scan.
pub async fn moderation_hide_message(
    State(state): State<AppState>,
    Json(req): Json<ModerationHideRequest>,
) -> Result<Json<ModerationHideResponse>, ApiError> {
    let store = state.public_groups.store();
    let message = store
        .set_message_hidden(req.message_id, req.hidden)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("Message not found: {}", req.message_id)))?;
    if req.hidden {
        let rule = req
            .rule
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .unwrap_or("rules")
            .to_string();
        store
            .record_removal(crate::models::PublicRemoval {
                message_id: message.id,
                group_id: message.group_id.clone(),
                sender: message.sender.clone(),
                poster_label: req.poster_label.clone().filter(|l| !l.trim().is_empty()),
                rule,
                removed_at: Utc::now(),
            })
            .await?;
    } else {
        store.forget_removal(message.id).await?;
    }
    let response = ModerationHideResponse {
        group_id: message.group_id.clone(),
        sender: message.sender.clone(),
        hidden: message.hidden_at.is_some(),
    };
    if req.hidden {
        publish_withheld(&state, message);
    } else if message.deleted_at.is_none()
        && state.realtime_enabled
        && state.inline_realtime_publish
    {
        let group_id = message.group_id.clone();
        state
            .realtime_hub
            .publish_public_message(&group_id, PublicFrame::Restored, message.into());
    }
    Ok(Json(response))
}

#[derive(Debug, Deserialize)]
pub struct ModerationRestrictionRequest {
    pub wallet: String,
    /// `muted`, `banned` or `none` to lift.
    pub kind: String,
    /// When a mute ends.
    #[serde(default)]
    pub until: Option<DateTime<Utc>>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ModerationRestrictionResponse {
    pub wallet: String,
    pub kind: String,
    pub until: Option<DateTime<Utc>>,
}

/// POST /internal/public-restrictions — mutes, bans or lifts a wallet in every public group.
pub async fn moderation_set_restriction(
    State(state): State<AppState>,
    Json(req): Json<ModerationRestrictionRequest>,
) -> Result<Json<ModerationRestrictionResponse>, ApiError> {
    let wallet = req.wallet.trim().to_ascii_lowercase();
    if wallet.is_empty() {
        return Err(ApiError::BadRequest("wallet is required".into()));
    }
    let store = state.public_groups.store();
    let (kind, until) = match req.kind.as_str() {
        "none" => {
            store.clear_restriction(&wallet).await?;
            ("none", None)
        }
        RESTRICTION_MUTED => {
            let until = req
                .until
                .filter(|u| *u > Utc::now())
                .ok_or_else(|| ApiError::BadRequest("a mute needs an until in the future".into()))?;
            (RESTRICTION_MUTED, Some(until))
        }
        RESTRICTION_BANNED => (RESTRICTION_BANNED, None),
        _ => return Err(ApiError::BadRequest("kind must be muted, banned or none".into())),
    };
    if kind != "none" {
        // A ban is never shortened to a mute by a later violation.
        let existing = store.get_restriction(&wallet).await?;
        let banned = existing
            .as_ref()
            .is_some_and(|r| r.kind == RESTRICTION_BANNED);
        if !(banned && kind == RESTRICTION_MUTED) {
            store
                .set_restriction(crate::models::PublicRestriction {
                    wallet: wallet.clone(),
                    kind: kind.to_string(),
                    until,
                    reason: req.reason.clone(),
                    created_at: Utc::now(),
                })
                .await?;
        }
    }
    let current = store.get_restriction(&wallet).await?;
    Ok(Json(ModerationRestrictionResponse {
        wallet,
        kind: current
            .as_ref()
            .map(|r| r.kind.clone())
            .unwrap_or_else(|| "none".into()),
        until: current.and_then(|r| r.until),
    }))
}

#[derive(Debug, Deserialize)]
pub struct ModerationTakedownRequest {
    pub group_id: String,
    pub taken_down: bool,
}

/// POST /internal/public-groups/takedown — staff take a group down or restore it.
pub async fn moderation_takedown_group(
    State(state): State<AppState>,
    Json(req): Json<ModerationTakedownRequest>,
) -> Result<Json<PublicGroupResponse>, ApiError> {
    if !state
        .public_groups
        .set_taken_down(&req.group_id, req.taken_down)
        .await
    {
        return Err(ApiError::NotFound(format!(
            "Public group not found: {}",
            req.group_id
        )));
    }
    Ok(Json(PublicGroupResponse::from(visible_group(
        &state,
        &req.group_id,
    )?)))
}

pub const PUBLIC_MODERATION_DIGEST_PUSH_KIND: &str = "public_moderation_digest";
/// The hour (UTC) the daily removal digest goes out.
pub const MODERATION_DIGEST_HOUR_UTC: u32 = 17;
const MODERATION_DIGEST_TICK: Duration = Duration::from_secs(10 * 60);
const DIGEST_SUMMARY_ENTRIES: usize = 3;

/// One line for a group's removals: count, then rule and poster, never the content.
pub fn moderation_digest_summary(removals: &[crate::models::PublicRemoval]) -> String {
    let mut entries: Vec<(String, String, usize)> = Vec::new();
    for removal in removals {
        let poster = removal
            .poster_label
            .clone()
            .unwrap_or_else(|| short_wallet(&removal.sender));
        match entries
            .iter_mut()
            .find(|(rule, who, _)| *rule == removal.rule && *who == poster)
        {
            Some(entry) => entry.2 += 1,
            None => entries.push((removal.rule.clone(), poster, 1)),
        }
    }
    let count = removals.len();
    let head = if count == 1 {
        "1 message removed".to_string()
    } else {
        format!("{count} messages removed")
    };
    let mut parts: Vec<String> = entries
        .iter()
        .take(DIGEST_SUMMARY_ENTRIES)
        .map(|(rule, poster, n)| {
            if *n > 1 {
                format!("{rule} by {poster} ({n})")
            } else {
                format!("{rule} by {poster}")
            }
        })
        .collect();
    if entries.len() > DIGEST_SUMMARY_ENTRIES {
        parts.push(format!("{} more", entries.len() - DIGEST_SUMMARY_ENTRIES));
    }
    format!("{head}: {}", parts.join(", "))
}

fn short_wallet(wallet: &str) -> String {
    if wallet.len() > 10 {
        format!("{}…{}", &wallet[..6], &wallet[wallet.len() - 4..])
    } else {
        wallet.to_string()
    }
}

/// Once a day, tells each group's admins and moderators what automatic moderation removed.
pub async fn run_moderation_digests(state: AppState) {
    use chrono::Timelike;
    let mut tick = tokio::time::interval(MODERATION_DIGEST_TICK);
    loop {
        tick.tick().await;
        if Utc::now().hour() != MODERATION_DIGEST_HOUR_UTC {
            continue;
        }
        let removals = match state.public_groups.store().take_undigested_removals().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!("moderation digest: load failed: {e}");
                continue;
            }
        };
        let mut by_group: std::collections::BTreeMap<String, Vec<crate::models::PublicRemoval>> =
            std::collections::BTreeMap::new();
        for removal in removals {
            by_group
                .entry(removal.group_id.to_ascii_lowercase())
                .or_default()
                .push(removal);
        }
        for (group_id, removals) in by_group {
            send_moderation_digest(&state, &group_id, &removals).await;
        }
    }
}

async fn send_moderation_digest(
    state: &AppState,
    group_id: &str,
    removals: &[crate::models::PublicRemoval],
) {
    let Some(group) = state.public_groups.get(group_id) else {
        return;
    };
    let recipients = group.staff.clone();
    if recipients.is_empty() || removals.is_empty() {
        return;
    }
    let wire = serde_json::json!({
        "group_id": group.group_id,
        "group_name": group.name,
        "count": removals.len(),
        "summary": moderation_digest_summary(removals),
    });
    let attribution = crate::models::MessageAttribution::human_message();
    let member_count = recipients.len();
    state
        .push_service
        .push_to_recipients(
            &state.storage,
            &state.notification_push,
            state.push_service.visible_alerts(),
            &crate::services::push::PushMessage {
                group_id: &group.group_id,
                message_id: Uuid::new_v4(),
                sender: "",
                attribution: &attribution,
                message_kind: PUBLIC_MODERATION_DIGEST_PUSH_KIND,
                message_wire: Some(&wire),
            },
            recipients,
            member_count,
        )
        .await;
}

// === Signed-out reads ===

async fn check_ip(state: &AppState, headers: &HeaderMap, bucket: IpBucket) -> Result<(), ApiError> {
    state
        .public_limits
        .check_ip(&client_ip(headers), bucket)
        .await
        .map_err(limited)
}

/// Like `visible_group`, but a taken-down group's messages are no longer served.
fn readable_group(state: &AppState, group_id: &str) -> Result<PublicGroup, ApiError> {
    let group = visible_group(state, group_id)?;
    if group.is_taken_down() {
        return Err(group_removed());
    }
    Ok(group)
}

/// Reported groups only leave discovery (`hidden`); their own pages, links and feed still work.
fn visible_group(state: &AppState, group_id: &str) -> Result<PublicGroup, ApiError> {
    state
        .public_groups
        .get(group_id)
        .ok_or_else(|| ApiError::NotFound(format!("Public group not found: {group_id}")))
}

#[derive(Debug, Deserialize)]
pub struct DiscoveryQuery {
    pub query: Option<String>,
    pub sort: Option<String>,
    pub cursor: Option<usize>,
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct DiscoveryResponse {
    pub groups: Vec<PublicGroupResponse>,
    pub next_cursor: Option<usize>,
}

/// GET /v1/public-groups?query=&sort=trending|members|new&cursor=&limit=
pub async fn list_public_groups(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<DiscoveryQuery>,
) -> Result<Response, ApiError> {
    check_ip(&state, &headers, IpBucket::Discovery).await?;
    let sort = DiscoverySort::parse(q.sort.as_deref())
        .ok_or_else(|| ApiError::BadRequest("sort must be trending, members or new".into()))?;
    let limit = q.limit.unwrap_or(DISCOVERY_PAGE_DEFAULT).clamp(1, PAGE_MAX as usize);
    let (groups, next_cursor) =
        state
            .public_groups
            .list(q.query.as_deref(), sort, q.cursor.unwrap_or(0), limit);
    Ok(cached(DiscoveryResponse {
        groups: groups.into_iter().map(Into::into).collect(),
        next_cursor,
    }))
}

/// Most connections one suggestions request ranks against.
const SUGGESTED_CONNECTIONS_MAX: usize = 200;
const SUGGESTED_DEFAULT: usize = 10;

#[derive(Debug, Deserialize)]
pub struct SuggestedQuery {
    /// Groups this wallet already belongs to are left out.
    pub viewer: Option<String>,
    /// Wallets the viewer is connected to (follows), most relevant first.
    #[serde(default)]
    pub connections: Vec<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct SuggestedGroupResponse {
    #[serde(flatten)]
    pub group: PublicGroupResponse,
    /// How many of the given connections are members.
    pub mutual_count: usize,
}

#[derive(Debug, Serialize)]
pub struct SuggestedResponse {
    pub groups: Vec<SuggestedGroupResponse>,
}

/// POST /v1/public-groups/suggested `{viewer, connections, limit}` — public groups the viewer's
/// connections are in, most connections first.
pub async fn suggested_public_groups(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(q): Json<SuggestedQuery>,
) -> Result<Json<SuggestedResponse>, ApiError> {
    check_ip(&state, &headers, IpBucket::Discovery).await?;
    let viewer = q.viewer.as_deref().and_then(normalize_address);
    let connections: Vec<String> = q
        .connections
        .iter()
        .filter_map(|c| normalize_address(c))
        .take(SUGGESTED_CONNECTIONS_MAX)
        .collect();
    let limit = q.limit.unwrap_or(SUGGESTED_DEFAULT).clamp(1, PAGE_MAX as usize);
    let membership = state.membership_store.clone();
    let groups = state.public_groups.suggested(
        viewer.as_deref(),
        &connections,
        |wallet| membership.groups_for_member(wallet),
        limit,
    );
    Ok(Json(SuggestedResponse {
        groups: groups
            .into_iter()
            .map(|(group, mutual_count)| SuggestedGroupResponse {
                group: group.into(),
                mutual_count,
            })
            .collect(),
    }))
}

/// GET /v1/public-groups/:group_id
pub async fn get_public_group(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(group_id): Path<String>,
) -> Result<Response, ApiError> {
    check_ip(&state, &headers, IpBucket::Discovery).await?;
    Ok(cached(PublicGroupResponse::from(visible_group(&state, &group_id)?)))
}

/// GET /v1/public-groups/by-handle/:handle
pub async fn get_public_group_by_handle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(handle): Path<String>,
) -> Result<Response, ApiError> {
    check_ip(&state, &headers, IpBucket::Discovery).await?;
    let group = state
        .public_groups
        .by_handle(&handle)
        .ok_or_else(|| ApiError::NotFound(format!("No public group @{handle}")))?;
    Ok(cached(PublicGroupResponse::from(group)))
}

#[derive(Debug, Deserialize)]
pub struct HistoryQuery {
    pub before_order: Option<i64>,
    pub after_order: Option<i64>,
    pub limit: Option<i64>,
    /// Wallet listed first among each emoji's reactors when it reacted, so it can see its own.
    pub viewer: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct HistoryResponse {
    pub messages: Vec<PublicMessageResponse>,
    pub has_more: bool,
}

/// GET /v1/public-groups/:group_id/messages?before_order=&after_order=&limit=
pub async fn get_public_messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(group_id): Path<String>,
    Query(q): Query<HistoryQuery>,
) -> Result<Response, ApiError> {
    check_ip(&state, &headers, IpBucket::History).await?;
    let group = readable_group(&state, &group_id)?;
    if q.before_order.is_some() && q.after_order.is_some() {
        return Err(ApiError::BadRequest(
            "use before_order or after_order, not both".into(),
        ));
    }
    let limit = q.limit.unwrap_or(PAGE_MAX).clamp(1, PAGE_MAX);
    // One extra row tells whether another page exists.
    let mut rows = state
        .public_groups
        .store()
        .list_messages(&group.group_id, q.before_order, q.after_order, limit + 1)
        .await?;
    let has_more = rows.len() as i64 > limit;
    if has_more {
        if q.after_order.is_some() {
            rows.pop();
        } else {
            rows.remove(0);
        }
    }
    let ids: Vec<Uuid> = rows
        .iter()
        .filter(|m| m.deleted_at.is_none() && m.hidden_at.is_none())
        .map(|m| m.id)
        .collect();
    let viewer = q
        .viewer
        .as_deref()
        .map(str::trim)
        .filter(|v| v.starts_with("0x") && v.len() <= 66);
    let hidden = viewer_blocked(&state, viewer).await;
    let mut reactions = state
        .public_groups
        .store()
        .reaction_summaries(&ids, viewer, &hidden)
        .await?;
    let messages = rows
        .into_iter()
        .map(|m| {
            let mut wire = PublicMessageResponse::from(m);
            wire.reactions = reactions.remove(&wire.id).unwrap_or_default();
            wire
        })
        .collect();
    Ok(cached(HistoryResponse { messages, has_more }))
}

#[derive(Debug, Deserialize)]
pub struct MediaQuery {
    /// `image`, `gif`, `video`, or comma-separated; every kind when absent or `all`.
    pub kind: Option<String>,
    pub before_order: Option<i64>,
    pub limit: Option<i64>,
}

/// Most messages one media page reads (a message can carry several pieces).
const MEDIA_PAGE_MAX: i64 = 60;

#[derive(Debug, Serialize)]
pub struct MediaItem {
    pub message_id: Uuid,
    pub order: i64,
    pub sender: String,
    pub created_at: DateTime<Utc>,
    pub kind: crate::models::PublicMediaKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachment: Option<crate::models::PublicAttachmentRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gif_url: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct MediaResponse {
    pub items: Vec<MediaItem>,
    pub has_more: bool,
    /// Pass as `before_order` for the next (older) page.
    pub next_before_order: Option<i64>,
}

/// GET /v1/public-groups/:group_id/media?kind=&before_order=&limit= — photos, GIFs and videos
/// from visible messages, newest first.
pub async fn get_public_media(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(group_id): Path<String>,
    Query(q): Query<MediaQuery>,
) -> Result<Response, ApiError> {
    check_ip(&state, &headers, IpBucket::History).await?;
    let group = readable_group(&state, &group_id)?;
    let mut kinds = Vec::new();
    if let Some(raw) = q.kind.as_deref().filter(|k| !k.is_empty() && *k != "all") {
        for part in raw.split(',') {
            let kind = crate::models::PublicMediaKind::parse(part.trim())
                .ok_or_else(|| ApiError::BadRequest("kind must be image, gif, video or all".into()))?;
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
    }
    let limit = q.limit.unwrap_or(MEDIA_PAGE_MAX).clamp(1, MEDIA_PAGE_MAX);
    let mut rows = state
        .public_groups
        .store()
        .list_media_messages(&group.group_id, &kinds, q.before_order, limit + 1)
        .await?;
    let has_more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    let next_before_order = has_more.then(|| rows.last().map(|m| m.seq)).flatten();
    let items = rows
        .iter()
        .flat_map(|m| {
            crate::models::media_pieces(m, &kinds).into_iter().map(|piece| MediaItem {
                message_id: m.id,
                order: m.seq,
                sender: m.sender.clone(),
                created_at: m.created_at,
                kind: piece.kind,
                attachment: piece.attachment,
                gif_url: piece.gif_url,
            })
        })
        .collect();
    Ok(cached(MediaResponse {
        items,
        has_more,
        next_before_order,
    }))
}

#[derive(Debug, Deserialize)]
pub struct MembersQuery {
    pub cursor: Option<String>,
    pub limit: Option<usize>,
    /// `staff` lists admins and moderators only.
    pub role: Option<String>,
    /// Comma-separated addresses: returns only those that are members (member search).
    pub addresses: Option<String>,
}

/// Most addresses one `addresses` member lookup may name.
const MEMBERS_LOOKUP_MAX: usize = 50;

#[derive(Debug, Serialize)]
pub struct MembersResponse {
    pub members: Vec<String>,
    pub next_cursor: Option<String>,
    /// RFC 3339 join time per listed member, when known.
    #[serde(skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub joined_at: std::collections::HashMap<String, String>,
}

async fn join_times(
    state: &AppState,
    group_id: &str,
    members: &[String],
) -> std::collections::HashMap<String, String> {
    match state.public_groups.store().member_joined_at(group_id, members).await {
        Ok(times) => times.into_iter().map(|(m, at)| (m, at.to_rfc3339())).collect(),
        Err(e) => {
            tracing::warn!("public members join times for {group_id}: {e}");
            std::collections::HashMap::new()
        }
    }
}

/// GET /v1/public-groups/:group_id/members?cursor=&limit=&role=staff
pub async fn get_public_members(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(group_id): Path<String>,
    Query(q): Query<MembersQuery>,
) -> Result<Response, ApiError> {
    check_ip(&state, &headers, IpBucket::Discovery).await?;
    let group = visible_group(&state, &group_id)?;
    if let Some(raw) = q.addresses.as_deref() {
        let wanted: Vec<String> = raw
            .split(',')
            .filter_map(|a| normalize_address(a.trim()))
            .collect();
        if wanted.len() > MEMBERS_LOOKUP_MAX {
            return Err(ApiError::BadRequest(format!(
                "at most {MEMBERS_LOOKUP_MAX} addresses"
            )));
        }
        let mut members: Vec<String> = wanted
            .into_iter()
            .filter(|m| {
                state
                    .membership_store
                    .has_permission(&group.group_id, m, MessagingPermission::MessagingReader)
            })
            .collect();
        members.sort();
        members.dedup();
        let joined_at = join_times(&state, &group.group_id, &members).await;
        return Ok(cached(MembersResponse {
            members,
            next_cursor: None,
            joined_at,
        }));
    }
    let mut members: Vec<String> = match q.role.as_deref() {
        Some("staff") => group.staff.clone(),
        None => state
            .membership_store
            .list_member_addresses(&group.group_id)
            .into_iter()
            .filter(|m| {
                state
                    .membership_store
                    .has_permission(&group.group_id, m, MessagingPermission::MessagingReader)
            })
            .collect(),
        Some(_) => return Err(ApiError::BadRequest("role must be staff".into())),
    };
    members.sort();
    let limit = q.limit.unwrap_or(MEMBERS_PAGE_MAX).clamp(1, MEMBERS_PAGE_MAX);
    let start = q
        .cursor
        .as_deref()
        .map_or(0, |c| members.partition_point(|m| m.as_str() <= c));
    let page: Vec<String> = members.iter().skip(start).take(limit).cloned().collect();
    let next_cursor = (start + page.len() < members.len())
        .then(|| page.last().cloned())
        .flatten();
    let joined_at = join_times(&state, &group.group_id, &page).await;
    Ok(cached(MembersResponse {
        members: page,
        next_cursor,
        joined_at,
    }))
}

/// GET /v1/users/public-groups (wallet-signed) — public groups the wallet has joined, most
/// recently active first.
pub async fn list_joined_public_groups(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> Json<Vec<PublicGroupResponse>> {
    let mut groups: Vec<PublicGroup> = state
        .membership_store
        .groups_for_member(&auth.sender_address)
        .into_iter()
        .filter_map(|group_id| state.public_groups.get(&group_id))
        .filter(|g| {
            state.membership_store.has_permission(
                &g.group_id,
                &auth.sender_address,
                MessagingPermission::MessagingReader,
            )
        })
        .collect();
    groups.sort_by(|a, b| b.last_message_at.cmp(&a.last_message_at));
    groups.dedup_by(|a, b| a.group_id == b.group_id);
    Json(groups.into_iter().map(Into::into).collect())
}

#[derive(Debug, Serialize)]
pub struct MembershipResponse {
    pub member: bool,
    pub can_post: bool,
    /// Joined but without `MessagingSender` (muted on chain).
    pub muted: bool,
    pub staff: bool,
    /// Holds `PermissionsAdmin`: can appoint moderators and change settings.
    pub admin: bool,
    pub moderator: bool,
    pub can_delete: bool,
}

/// GET /v1/public-groups/:group_id/members/:address — one wallet's standing, so clients don't
/// page through the member list to find themselves.
pub async fn get_public_membership(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((group_id, address)): Path<(String, String)>,
) -> Result<Json<MembershipResponse>, ApiError> {
    check_ip(&state, &headers, IpBucket::Discovery).await?;
    let group = visible_group(&state, &group_id)?;
    let address = normalize_address(&address)
        .ok_or_else(|| ApiError::BadRequest("address must be 0x + up to 64 hex".into()))?;
    let has = |p| state.membership_store.has_permission(&group.group_id, &address, p);
    let member = has(MessagingPermission::MessagingReader);
    let can_post = has(MessagingPermission::MessagingSender);
    let staff = group.is_staff(&address);
    Ok(Json(MembershipResponse {
        member,
        can_post,
        muted: member && !can_post,
        staff,
        admin: group.is_admin(&address),
        moderator: group.is_moderator(&address),
        can_delete: staff || has(MessagingPermission::MessagingDeleter),
    }))
}

#[derive(Debug, Deserialize)]
pub struct AddressedQuery {
    pub after_order: Option<i64>,
}

/// Counted no further: clients show 99+.
const ADDRESSED_COUNT_CAP: i64 = 100;

/// GET /v1/public-groups/:group_id/addressed/:address?after_order= — unread messages that
/// mention or reply to the wallet, for members who only want those.
pub async fn get_public_addressed_count(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((group_id, address)): Path<(String, String)>,
    Query(q): Query<AddressedQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_ip(&state, &headers, IpBucket::Discovery).await?;
    let group = visible_group(&state, &group_id)?;
    let address = normalize_address(&address)
        .ok_or_else(|| ApiError::BadRequest("address must be 0x + up to 64 hex".into()))?;
    let hidden = viewer_blocked(&state, Some(&address)).await;
    let count = state
        .public_groups
        .store()
        .count_addressed_after(
            &group.group_id,
            &address,
            q.after_order.unwrap_or(0),
            ADDRESSED_COUNT_CAP,
            &hidden,
        )
        .await?;
    Ok(Json(serde_json::json!({ "group_id": group.group_id, "count": count })))
}

/// Counted no further: clients show 99+.
const UNREAD_COUNT_CAP: i64 = 100;

/// GET /v1/public-groups/:group_id/unread/:address?after_order= — messages from others after the
/// wallet's read position, without membership lines (joins never badge).
pub async fn get_public_unread_count(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((group_id, address)): Path<(String, String)>,
    Query(q): Query<AddressedQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_ip(&state, &headers, IpBucket::Discovery).await?;
    let group = visible_group(&state, &group_id)?;
    let address = normalize_address(&address)
        .ok_or_else(|| ApiError::BadRequest("address must be 0x + up to 64 hex".into()))?;
    let hidden = viewer_blocked(&state, Some(&address)).await;
    let count = state
        .public_groups
        .store()
        .count_unread_after(
            &group.group_id,
            &address,
            q.after_order.unwrap_or(0),
            UNREAD_COUNT_CAP,
            &hidden,
        )
        .await?;
    Ok(Json(serde_json::json!({ "group_id": group.group_id, "count": count })))
}

/// GET /v1/public-groups/:group_id/online-count — members who are online and share their presence.
pub async fn get_public_online_count(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(group_id): Path<String>,
) -> Result<Response, ApiError> {
    check_ip(&state, &headers, IpBucket::Discovery).await?;
    let group = visible_group(&state, &group_id)?;
    let live: Vec<String> = state
        .membership_store
        .list_member_addresses(&group.group_id)
        .into_iter()
        .filter(|member| state.presence_registry.is_online(member))
        .collect();
    let hidden = state
        .storage
        .list_hidden_presence(&group.group_id, &live)
        .await
        .unwrap_or_default();
    let online = live.iter().filter(|member| !hidden.contains(*member)).count();
    Ok(cached(serde_json::json!({ "group_id": group.group_id, "online": online })))
}

#[derive(Debug, Deserialize)]
pub struct OnlineMembersQuery {
    /// Comma-separated addresses to check (the member rows on screen).
    pub addresses: String,
}

#[derive(Debug, Serialize)]
pub struct OnlineMembersResponse {
    pub group_id: String,
    pub online: Vec<String>,
}

/// GET /v1/public-groups/:group_id/online-members?addresses=a,b
///
/// Which of the named members are online, by the same rules as `online-count`: members only,
/// and anyone hiding their presence in this group is left out.
pub async fn get_public_online_members(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(group_id): Path<String>,
    Query(q): Query<OnlineMembersQuery>,
) -> Result<Response, ApiError> {
    check_ip(&state, &headers, IpBucket::Discovery).await?;
    let group = visible_group(&state, &group_id)?;
    let mut wanted: Vec<String> = q
        .addresses
        .split(',')
        .filter_map(|a| normalize_address(a.trim()))
        .collect();
    wanted.sort();
    wanted.dedup();
    if wanted.len() > MEMBERS_LOOKUP_MAX {
        return Err(ApiError::BadRequest(format!(
            "at most {MEMBERS_LOOKUP_MAX} addresses"
        )));
    }
    let live: Vec<String> = wanted
        .into_iter()
        .filter(|m| {
            state.presence_registry.is_online(m)
                && state
                    .membership_store
                    .has_permission(&group.group_id, m, MessagingPermission::MessagingReader)
        })
        .collect();
    let hidden = state
        .storage
        .list_hidden_presence(&group.group_id, &live)
        .await
        .unwrap_or_default();
    let online = live.into_iter().filter(|m| !hidden.contains(m)).collect();
    Ok(Json(OnlineMembersResponse {
        group_id: group.group_id,
        online,
    })
    .into_response())
}

#[derive(Debug, Serialize)]
pub struct SignatureResponse {
    pub message_id: Uuid,
    pub group_id: String,
    pub sender: String,
    pub signature_version: i16,
    /// The exact signed string; clients should rebuild it from the message and compare.
    pub canonical: String,
    pub scheme: &'static str,
    /// Base64 ML-DSA-65 public key (1,952 bytes).
    pub public_key: String,
    /// Base64 signature (3,309 bytes), over `canonical` as a MySo personal message.
    pub signature: String,
    /// Social accounts: base64 BCS `MultiSigPublicKey` (hashes to `sender`) and the signing
    /// member's index. Absent when the key itself derives `sender`.
    pub multisig_public_key: Option<String>,
    pub member_index: Option<i16>,
}

/// GET /v1/public-messages/:message_id/signature
pub async fn get_public_signature(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(message_id): Path<Uuid>,
) -> Result<Json<SignatureResponse>, ApiError> {
    check_ip(&state, &headers, IpBucket::Signature).await?;
    let store = state.public_groups.store();
    let not_found = || ApiError::NotFound(format!("Message not found: {message_id}"));
    let message = store
        .get_message(message_id)
        .await?
        .filter(|m| m.deleted_at.is_none() && m.hidden_at.is_none())
        .ok_or_else(not_found)?;
    let signature = store.get_signature(message_id).await?.ok_or_else(not_found)?;
    let b64 = base64::engine::general_purpose::STANDARD;
    let canonical = canonical_v3(&CanonicalFields {
        group_id: &message.group_id,
        kind: &message.kind,
        text: &message.text,
        shared_post_address: message.shared_post_address.as_deref(),
        reply_to: message.reply_to,
        mentions: &message.mentions,
        attachments: &message.attachments,
        nonce: &message.nonce,
        created_at_ms: message.client_created_at_ms,
    });
    Ok(Json(SignatureResponse {
        message_id,
        group_id: message.group_id,
        sender: message.sender,
        signature_version: PUBLIC_SIGNATURE_VERSION,
        canonical,
        scheme: "ML-DSA-65",
        public_key: b64.encode(&signature.public_key),
        signature: b64.encode(&signature.signature),
        multisig_public_key: signature.multisig_public_key.map(|k| b64.encode(k)),
        member_index: signature.member_index,
    }))
}

// === Live feed ===

#[derive(Debug, Deserialize)]
pub struct PublicWsQuery {
    pub after_order: Option<i64>,
}

/// GET /v1/public-groups/:group_id/ws — read-only live frames, no auth. Slow readers are told to
/// resync from history and disconnected rather than holding the group back.
pub async fn public_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(group_id): Path<String>,
    Query(q): Query<PublicWsQuery>,
) -> Result<impl IntoResponse, ApiError> {
    if !state.realtime_enabled {
        return Err(ApiError::NotFound("Realtime disabled".into()));
    }
    check_ip(&state, &headers, IpBucket::Reconnect).await?;
    let group = readable_group(&state, &group_id)?;
    let permit = state
        .public_limits
        .acquire_ws(&client_ip(&headers))
        .await
        .ok_or(ApiError::TooManyRequests {
            code: "TOO_MANY_CONNECTIONS",
            retry_after_secs: 30,
        })?;
    let ping_interval = Duration::from_secs(state.ws_ping_interval_secs);
    let after_order = q.after_order.unwrap_or(0);
    Ok(ws.on_upgrade(move |socket| async move {
        let _permit = permit;
        run_public_socket(socket, state, group.group_id, after_order, ping_interval).await;
    }))
}

/// Frames written per flush at most, so one reader can't monopolize a worker thread.
const WS_BATCH: usize = 64;

/// The text to send for a hub event, or `None` (not a public frame, or a duplicate).
fn public_frame_text(event: &RealtimeEvent, after_order: &mut i64) -> Option<String> {
    let RealtimeEvent::PublicMessage(frame) = event else {
        return None;
    };
    if frame.event_type == crate::services::realtime::PUBLIC_MESSAGE_CREATED_EVENT_TYPE {
        if frame.message.order <= *after_order {
            return None;
        }
        *after_order = frame.message.order;
    }
    Some(frame.json.clone())
}

async fn send_resync(
    tx: &mut futures_util::stream::SplitSink<WebSocket, WsMessage>,
    after_order: i64,
) {
    let resync = serde_json::json!({ "type": "resync", "after_order": after_order }).to_string();
    let _ = tx.send(WsMessage::Text(resync)).await;
}

async fn run_public_socket(
    socket: WebSocket,
    state: AppState,
    group_id: String,
    mut after_order: i64,
    ping_interval: Duration,
) {
    let (mut tx, mut rx) = socket.split();
    let mut hub_rx = state.realtime_hub.subscribe_public(&group_id);
    let mut ping_tick = tokio::time::interval(ping_interval);
    let mut last_client_frame = Instant::now();
    let liveness_window = ping_interval * 2 + Duration::from_secs(5);
    let mut last_client_text = Instant::now();

    loop {
        tokio::select! {
            event = hub_rx.recv() => match event {
                Ok(first) => {
                    // Write everything already queued, then flush once: one syscall per batch
                    // instead of per frame when a busy group outpaces the socket.
                    let mut next = Some(first);
                    let mut queued = 0usize;
                    let mut lagged = None;
                    while let Some(event) = next.take() {
                        if let Some(text) = public_frame_text(&event, &mut after_order) {
                            if tx.feed(WsMessage::Text(text)).await.is_err() {
                                return;
                            }
                            queued += 1;
                        }
                        if queued >= WS_BATCH {
                            break;
                        }
                        match hub_rx.try_recv() {
                            Ok(event) => next = Some(event),
                            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(skipped)) => {
                                lagged = Some(skipped);
                            }
                            Err(_) => {}
                        }
                    }
                    if tx.flush().await.is_err() {
                        break;
                    }
                    if let Some(skipped) = lagged {
                        debug!("public ws reader lagged by {skipped}; asking it to resync");
                        send_resync(&mut tx, after_order).await;
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    debug!("public ws reader lagged by {skipped}; asking it to resync");
                    send_resync(&mut tx, after_order).await;
                    break;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
            msg = rx.next() => {
                if matches!(msg, Some(Ok(_))) {
                    last_client_frame = Instant::now();
                }
                match msg {
                    Some(Ok(WsMessage::Text(text))) => {
                        last_client_text = Instant::now();
                        if serde_json::from_str::<serde_json::Value>(&text)
                            .ok()
                            .and_then(|v| v.get("type").and_then(|t| t.as_str()).map(str::to_string))
                            .as_deref()
                            == Some("ping")
                        {
                            let _ = tx.send(WsMessage::Text(r#"{"type":"pong"}"#.into())).await;
                        }
                    }
                    Some(Ok(WsMessage::Ping(payload))) => {
                        let _ = tx.send(WsMessage::Pong(payload)).await;
                    }
                    Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
            _ = ping_tick.tick() => {
                if last_client_frame.elapsed() > liveness_window
                    || last_client_text.elapsed() > WS_IDLE
                {
                    break;
                }
                if tx.send(WsMessage::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn byte_ranges_parse_like_avplayer_asks() {
        assert_eq!(parse_byte_range("bytes=0-1", 100), Some((0, 1)));
        assert_eq!(parse_byte_range("bytes=10-", 100), Some((10, 99)));
        assert_eq!(parse_byte_range("bytes=-20", 100), Some((80, 99)));
        assert_eq!(parse_byte_range("bytes=50-500", 100), Some((50, 99)));
        assert_eq!(parse_byte_range("bytes=100-", 100), None);
        assert_eq!(parse_byte_range("bytes=5-2", 100), None);
        assert_eq!(parse_byte_range("bytes=0-1,5-6", 100), None);
        assert_eq!(parse_byte_range("items=0-1", 100), None);
    }

    #[tokio::test]
    async fn memory_store_serves_ranges() {
        use crate::archive::r2::{MemoryObjectStore, ObjectStore};
        let store = MemoryObjectStore::new();
        store.put_object("k", (0u8..10).collect()).await.unwrap();
        assert_eq!(store.get_object_range("k", 2, 4).await.unwrap(), vec![2, 3, 4]);
        assert_eq!(store.get_object_range("k", 8, 50).await.unwrap(), vec![8, 9]);
    }

    use super::*;

    #[tokio::test]
    async fn pushes_skip_recipients_with_a_block_and_fail_open() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/blocklist/check/either/0xaaa/0xsender"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "blocked": true })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/blocklist/check/either/0xbbb/0xsender"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "blocked": false })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/blocklist/check/either/0xccc/0xsender"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let config = crate::config::Config {
            social_server_url: Some(server.uri()),
            block_check_enabled: true,
            ..crate::config::Config::default()
        };
        let (sync_tx, _rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let state = AppState::new_for_tests(
            crate::storage::create_storage(crate::storage::StorageType::InMemory),
            sync_tx,
            std::sync::Arc::new(crate::auth::InMemoryMembershipStore::new()),
            crate::services::block_check::BlockCheckService::from_config(&config),
            crate::services::push::PushService::from_config(&config),
        );

        let mut kept = drop_blocked_recipients(
            &state,
            "0xSENDER",
            vec!["0xaaa".into(), "0xbbb".into(), "0xccc".into()],
        )
        .await;
        kept.sort();
        assert_eq!(kept, vec!["0xbbb".to_string(), "0xccc".to_string()]);
    }

    fn request(text: &str) -> CreatePublicMessageRequest {
        CreatePublicMessageRequest {
            kind: None,
            text: text.to_string(),
            shared_post_address: None,
            reply_to: None,
            mentions: vec![],
            attachments: vec![],
            nonce: "ab".repeat(16),
            created_at_ms: 1_000_000,
            message_signature: String::new(),
            signature_version: PUBLIC_SIGNATURE_VERSION,
        }
    }

    #[test]
    fn canonical_hashes_text_and_binds_every_field() {
        let mentions = vec!["0x01".to_string(), "0x02".to_string()];
        let reply = Uuid::nil();
        let fields = CanonicalFields {
            group_id: "0xg",
            kind: "post",
            text: "hello",
            shared_post_address: Some("0xp"),
            reply_to: Some(reply),
            mentions: &mentions,
            attachments: &[],
            nonce: "n",
            created_at_ms: 42,
        };
        let canonical = canonical_v3(&fields);
        assert_eq!(
            canonical,
            format!(
                "myso-public-msg:v3:0xg:post:{}:0xp:{reply}:0x01,0x02::n:42",
                hex::encode(blake2b256(b"hello"))
            )
        );
        let long = "x".repeat(4000);
        let short_len = canonical_v3(&CanonicalFields { text: "x", ..fields }).len();
        assert_eq!(canonical_v3(&CanonicalFields { text: &long, ..fields }).len(), short_len);
    }

    /// Shared with the TS SDK (`test/unit/public-groups.test.ts`): both must produce exactly this.
    #[test]
    fn canonical_cross_language_vector() {
        let mentions = vec![format!("0x{:0>64}", "1")];
        let attachments = vec![PublicAttachmentRef {
            id: Uuid::parse_str("00000000-0000-0000-0000-000000000002").unwrap(),
            mime_type: "image/png".into(),
            size: 10,
            hash: "ef".into(),
            width: None,
            height: None,
        }];
        let group = format!("0x{}", "ab".repeat(32));
        let post = format!("0x{}", "cd".repeat(32));
        let nonce = "aa".repeat(16);
        let canonical = canonical_v3(&CanonicalFields {
            group_id: &group,
            kind: "post",
            text: "hello",
            shared_post_address: Some(&post),
            reply_to: Some(Uuid::parse_str("00000000-0000-0000-0000-000000000001").unwrap()),
            mentions: &mentions,
            attachments: &attachments,
            nonce: &nonce,
            created_at_ms: 1_700_000_000_000,
        });
        assert_eq!(
            canonical,
            format!(
                "myso-public-msg:v3:0x{ab}:post:324dcf027dd4a30a932c441f365a25e86b173defa4b8e58948253471b81b72cf:0x{cd}:00000000-0000-0000-0000-000000000001:0x{one}:00000000-0000-0000-0000-000000000002;image/png;10;ef:{aa}:1700000000000",
                ab = "ab".repeat(32),
                cd = "cd".repeat(32),
                one = format!("{:0>64}", "1"),
                aa = "aa".repeat(16),
            )
        );
    }

    #[test]
    fn validation_rules() {
        let now = 1_000_000;
        assert!(validate_post(&request("hi"), now).is_ok());

        let mut r = request("hi");
        r.signature_version = 2;
        assert!(validate_post(&r, now).is_err());

        assert!(validate_post(&request(""), now).is_err());
        assert!(validate_post(&request(&"x".repeat(MAX_TEXT_CHARS + 1)), now).is_err());
        assert!(validate_post(&request(&"é".repeat(MAX_TEXT_CHARS)), now).is_ok());

        let mut r = request("hi");
        r.kind = Some("token_transfer".into());
        assert!(validate_post(&r, now).is_err(), "payment kinds are not allowed");

        let mut r = request("");
        r.kind = Some("post".into());
        assert!(validate_post(&r, now).is_err(), "post needs an address");
        r.shared_post_address = Some("0xABC".into());
        let ok = validate_post(&r, now).unwrap();
        assert_eq!(ok.shared_post_address.unwrap(), format!("0x{:0>64}", "abc"));

        let mut r = request("hi");
        r.shared_post_address = Some("0x1".into());
        assert!(validate_post(&r, now).is_err());

        let mut r = request("hi");
        r.mentions = (1..=6).map(|i| format!("0x{i}")).collect();
        assert!(validate_post(&r, now).is_err());
        r.mentions = vec!["0x2".into(), "0X2".into(), "0x1".into()];
        let ok = validate_post(&r, now).unwrap();
        assert_eq!(ok.mentions, vec![format!("0x{:0>64}", "1"), format!("0x{:0>64}", "2")]);

        let mut r = request("hi");
        r.nonce = "short".into();
        assert!(validate_post(&r, now).is_err());

        let mut r = request("hi");
        r.created_at_ms = now + MAX_CLOCK_SKEW_MS + 1;
        assert!(validate_post(&r, now).is_err());
    }

    #[test]
    fn link_detection_and_allowlist() {
        assert_eq!(link_host("https://Evil.example/x?y=1"), Some("evil.example".into()));
        assert_eq!(link_host("(www.example.com)."), Some("example.com".into()));
        assert_eq!(link_host("docs.rs/serde"), Some("docs.rs".into()));
        assert_eq!(link_host("e.g."), None);
        assert_eq!(link_host("3.14"), None);
        assert_eq!(link_host("me@example.com"), None);
        assert_eq!(link_host("hello"), None);

        let allow = vec!["example.com".to_string()];
        assert_eq!(first_disallowed_link("see https://blog.example.com/a", &allow), None);
        assert_eq!(
            first_disallowed_link("see example.com and scam.xyz", &allow),
            Some("scam.xyz".into())
        );
        assert_eq!(first_disallowed_link("no links here, e.g. 3.14", &[]), None);
    }

    #[test]
    fn media_sniffing() {
        assert!(sniff_media("image/png", b"\x89PNG\r\n\x1a\nrest").is_ok());
        assert!(sniff_media("image/png", b"<html>").is_err());
        assert!(sniff_media("image/jpeg", &[0xFF, 0xD8, 0xFF, 0xE0]).is_ok());
        assert!(sniff_media("image/webp", b"RIFF\0\0\0\0WEBPVP8 ").is_ok());
        assert!(sniff_media("video/mp4", b"\0\0\0\x18ftypmp42").is_ok());
        assert!(sniff_media("text/html", b"<html>").is_err());
        assert_eq!(sniff_media("image/gif", b"GIF89a..").unwrap(), MAX_IMAGE_BYTES);
    }

    #[test]
    fn canonical_binds_attachments_in_order() {
        let a = PublicAttachmentRef {
            id: Uuid::nil(),
            mime_type: "image/png".into(),
            size: 10,
            hash: "ab".into(),
            width: Some(1080),
            height: Some(1920),
        };
        let b = PublicAttachmentRef { size: 11, ..a.clone() };
        let fields = |attachments| CanonicalFields {
            group_id: "0xg",
            kind: "text",
            text: "",
            shared_post_address: None,
            reply_to: None,
            mentions: &[],
            attachments,
            nonce: "n",
            created_at_ms: 1,
        };
        let one = [a.clone(), b.clone()];
        let other = [b, a];
        let ab = canonical_v3(&fields(&one));
        assert!(ab.contains(&format!("{};image/png;10;ab,{};image/png;11;ab", Uuid::nil(), Uuid::nil())));
        assert_ne!(ab, canonical_v3(&fields(&other)));
        let unsized_refs = [
            PublicAttachmentRef { width: None, height: None, ..one[0].clone() },
            PublicAttachmentRef { width: None, height: None, ..one[1].clone() },
        ];
        assert_eq!(ab, canonical_v3(&fields(&unsized_refs)));
    }

    #[test]
    fn media_dimensions_need_both_sides_in_range() {
        assert_eq!(media_dimensions(Some(1080), Some(1920)), (Some(1080), Some(1920)));
        assert_eq!(media_dimensions(Some(1080), None), (None, None));
        assert_eq!(media_dimensions(Some(0), Some(10)), (None, None));
        assert_eq!(media_dimensions(Some(MEDIA_DIMENSION_MAX + 1), Some(10)), (None, None));
    }

    #[test]
    fn attachment_refs_without_size_keep_the_old_json() {
        let r = PublicAttachmentRef {
            id: Uuid::nil(),
            mime_type: "image/png".into(),
            size: 10,
            hash: "ab".into(),
            width: None,
            height: None,
        };
        let json = serde_json::to_value(&r).unwrap();
        assert!(json.get("width").is_none());
        let old: PublicAttachmentRef = serde_json::from_str(&format!(
            r#"{{"id":"{}","mime_type":"image/png","size":10,"hash":"ab"}}"#,
            Uuid::nil()
        ))
        .unwrap();
        assert_eq!(old, r);
    }

    #[test]
    fn group_hide_thresholds() {
        assert!(!group_should_hide(9, 1, 10_000));
        assert!(group_should_hide(10, 1, 10_000));
        // More than 1% of members reported.
        assert!(group_should_hide(3, 3, 200));
        assert!(!group_should_hide(2, 2, 200));
        assert!(!group_should_hide(0, 0, 0));
    }

    #[test]
    fn client_ip_uses_the_proxy_appended_hop() {
        let mut headers = HeaderMap::new();
        assert_eq!(client_ip(&headers), "unknown");
        headers.insert("x-real-ip", HeaderValue::from_static("9.9.9.9"));
        assert_eq!(client_ip(&headers), "9.9.9.9");
        headers.insert("x-forwarded-for", HeaderValue::from_static("1.1.1.1, 2.2.2.2"));
        assert_eq!(client_ip(&headers), "2.2.2.2");
    }

    #[test]
    fn deleted_messages_hide_content() {
        let message = PublicMessage {
            id: Uuid::new_v4(),
            group_id: "0xg".into(),
            seq: 3,
            sender: "0xa".into(),
            kind: "text".into(),
            text: "secret".into(),
            shared_post_address: None,
            reply_to: None,
            mentions: vec!["0xb".into()],
            nonce: "n".into(),
            client_created_at_ms: 0,
            key_id: vec![1, 2],
            created_at: Utc::now(),
            deleted_at: Some(Utc::now()),
            deleted_by: Some("0xmod".into()),
            hidden_at: None,
            attachments: vec![],
        };
        let wire = PublicMessageResponse::from(message);
        assert!(wire.deleted);
        assert!(wire.text.is_none() && wire.mentions.is_empty());
        assert_eq!(wire.order, 3);
        assert_eq!(wire.key_id, "0102");
    }
}
