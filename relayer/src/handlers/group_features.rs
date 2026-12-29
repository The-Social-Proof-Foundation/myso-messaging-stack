//! `/v1/groups/...` endpoints: off-chain mirrors for pins and
//! receipts, plus ephemeral typing/presence (never persisted).

use axum::extract::{Path, State};
use axum::Extension;
use axum::Json;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::auth::AuthContext;
use crate::handlers::messages::error::ApiError;
use crate::models::{
    ConversationPreferences, ConversationPreferencesPatch, GroupReceiptsResponse,
};
use crate::services::realtime::{ReceiptUpdatedEvent, TypingEvent};
use crate::state::AppState;

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub struct PostPinBody {
    pub chain_seq: i64,
    #[serde(default = "default_true")]
    pub pin: bool,
}

#[derive(Debug, Deserialize)]
pub struct PostReceiptBody {
    #[serde(default)]
    pub delivered_upto: Option<u64>,
    #[serde(default)]
    pub read_upto: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct PutPrefsBody {
    pub notification_mode: Option<String>,
    pub receipt_mode: Option<String>,
    pub hide_online_presence: Option<bool>,
    pub archived: Option<bool>,
}

/// `mentions` only exists for public groups: the relayer can't read mentions in encrypted ones.
fn validate_notification_mode(mode: &str, is_public: bool) -> Result<(), ApiError> {
    match (mode, is_public) {
        ("all" | "none", _) | ("mentions", true) => Ok(()),
        (_, true) => Err(ApiError::BadRequest(
            "notification_mode must be 'all', 'mentions' or 'none'".to_string(),
        )),
        (_, false) => Err(ApiError::BadRequest(
            "notification_mode must be 'all' or 'none'".to_string(),
        )),
    }
}

fn validate_receipt_mode(mode: &str) -> Result<(), ApiError> {
    match mode {
        "full" | "delivered_only" | "none" => Ok(()),
        _ => Err(ApiError::BadRequest(
            "receipt_mode must be 'full', 'delivered_only', or 'none'".to_string(),
        )),
    }
}

fn ensure_group(auth: &AuthContext, group_id: &str) -> Result<(), ApiError> {
    if auth.authorized_group.as_deref() != Some(group_id) {
        return Err(ApiError::Forbidden(
            "Not authorized for this group".to_string(),
        ));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct PostTypingBody {
    /// `true` -> broadcast `typing.start`, `false` -> `typing.stop`.
    pub typing: bool,
}

/// Ephemeral typing indicator — broadcast only, zero storage writes.
///
/// `typing.start` is rate-limited per (wallet, group); `typing.stop` always
/// passes so a stop is never dropped. The event's TTL (`expires_at`) is the
/// recovery mechanism when a stop never arrives.
/// Per-member features that grow with members² and are off for public groups.
fn reject_public(state: &AppState, group_id: &str, feature: &str) -> Result<(), ApiError> {
    if state.public_groups.is_public(group_id) {
        return Err(ApiError::BadRequest(format!(
            "{feature} are not available in public groups"
        )));
    }
    Ok(())
}

pub async fn post_typing(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<PostTypingBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_group(&auth, &group_id)?;

    // Typing to thousands of readers costs more than it's worth; public groups don't show it.
    if !state.realtime_enabled || state.public_groups.is_public(&group_id) {
        return Ok(Json(serde_json::json!({ "ok": true, "broadcast": false })));
    }

    if body.typing
        && !state
            .typing_rate
            .allow_start(&auth.sender_address, &group_id)
    {
        return Ok(Json(serde_json::json!({ "ok": true, "broadcast": false })));
    }

    let event = if body.typing {
        TypingEvent::start(group_id.clone(), auth.sender_address.clone())
    } else {
        TypingEvent::stop(group_id.clone(), auth.sender_address.clone())
    };

    if state.inline_realtime_publish {
        state.realtime_hub.publish_typing(&group_id, event);
    } else {
        // Postgres mode: one NOTIFY; every instance (including this one)
        // delivers via its LISTEN worker.
        match serde_json::to_string(&event) {
            Ok(payload) => {
                if let Err(err) = state.storage.notify_realtime_event(&payload).await {
                    warn!("typing notify failed for group {}: {}", group_id, err);
                }
            }
            Err(err) => warn!("typing event serialize failed: {}", err),
        }
    }

    Ok(Json(serde_json::json!({ "ok": true, "broadcast": true })))
}

#[derive(Debug, Serialize)]
pub struct PresenceEntry {
    pub member: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
    pub online: bool,
}

/// Presence snapshot for initial render. `online` comes from the live
/// WebSocket registry on this instance; `last_seen` is storage-backed for
/// “last online …” labels. Live transitions also arrive as `presence.updated`
/// on the group WebSocket.
pub async fn get_group_presence(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Json<Vec<PresenceEntry>>, ApiError> {
    ensure_group(&auth, &group_id)?;
    reject_public(&state, &group_id, "per-member presence")?;

    let mut entries = Vec::new();
    for member in state.membership_store.list_member_addresses(&group_id) {
        let hide = state
            .storage
            .get_conversation_preferences(&group_id, &member)
            .await
            .map_err(ApiError::from)?
            .unwrap_or_else(ConversationPreferences::defaults)
            .hide_online_presence
            || crate::services::presence_sync::hides_presence_globally(&state, &member).await;
        if hide {
            entries.push(PresenceEntry {
                member,
                last_seen: None,
                online: false,
            });
            continue;
        }
        // Durable last-active: `presence` is cleared the moment a wallet goes offline (push gating).
        let last_seen = state
            .storage
            .get_last_active(&member)
            .await
            .map_err(ApiError::from)?;
        let online = state.presence_registry.is_online(&member);
        entries.push(PresenceEntry {
            member,
            last_seen: last_seen.map(|t| t.to_rfc3339()),
            online,
        });
    }

    Ok(Json(entries))
}

pub async fn set_pin(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<PostPinBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_group(&auth, &group_id)?;
    state
        .storage
        .set_pin_for_seq(&group_id, body.chain_seq, body.pin)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn list_pins(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Json<Vec<i64>>, ApiError> {
    ensure_group(&auth, &group_id)?;
    let pins = state
        .storage
        .list_pins(&group_id)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(pins))
}

pub async fn post_receipts(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<PostReceiptBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_group(&auth, &group_id)?;
    let member = auth.sender_address.as_str();
    let prefs = state
        .storage
        .get_conversation_preferences(&group_id, member)
        .await
        .map_err(ApiError::from)?
        .unwrap_or_else(ConversationPreferences::defaults);
    let (delivered_upto, mut read_upto) = match prefs.receipt_mode.as_str() {
        "none" => (None, None),
        "delivered_only" => (body.delivered_upto, None),
        _ => (body.delivered_upto, body.read_upto),
    };
    // Account-wide "no read receipts" works like `delivered_only` in every private chat. Public
    // groups keep the member's own watermark (never fanned out) so their unread counts still work.
    if read_upto.is_some() && !state.public_groups.is_public(&group_id) {
        let hides_reads = state
            .storage
            .get_wallet_privacy_prefs(member)
            .await
            .map_err(ApiError::from)?
            .hide_read_receipts;
        if hides_reads {
            read_upto = None;
        }
    }
    let updated = state
        .storage
        .advance_member_receipts(&group_id, member, delivered_upto, read_upto)
        .await
        .map_err(ApiError::from)?;

    if let Some(receipt) = updated {
        // Public groups keep each member's own watermark (for unread counts) but never fan
        // receipts out to the other members.
        if state.realtime_enabled
            && state.inline_realtime_publish
            && !state.public_groups.is_public(&group_id)
        {
            state.realtime_hub.publish_receipt(
                &group_id,
                ReceiptUpdatedEvent::new(group_id.clone(), &receipt),
            );
        }
        return Ok(Json(serde_json::json!({
            "ok": true,
            "member": receipt.member,
            "delivered_upto": receipt.delivered_upto,
            "read_upto": receipt.read_upto,
        })));
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn get_receipts(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Json<GroupReceiptsResponse>, ApiError> {
    ensure_group(&auth, &group_id)?;
    reject_public(&state, &group_id, "read receipts")?;
    let members = state
        .storage
        .list_group_receipts(&group_id)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(GroupReceiptsResponse { members }))
}

pub async fn get_prefs(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Json<ConversationPreferences>, ApiError> {
    ensure_group(&auth, &group_id)?;
    let prefs = state
        .storage
        .get_conversation_preferences(&group_id, auth.sender_address.as_str())
        .await
        .map_err(ApiError::from)?
        .unwrap_or_else(ConversationPreferences::defaults);
    Ok(Json(prefs))
}

/// GET /v1/users/archived-groups — groups the caller archived for itself.
pub async fn list_archived_groups(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Json<ArchivedGroupsResponse>, ApiError> {
    let group_ids = state
        .storage
        .list_archived_groups(auth.sender_address.as_str())
        .await
        .map_err(ApiError::from)?;
    Ok(Json(ArchivedGroupsResponse { group_ids }))
}

#[derive(Debug, serde::Serialize)]
pub struct ArchivedGroupsResponse {
    pub group_ids: Vec<String>,
}

pub async fn put_prefs(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<PutPrefsBody>,
) -> Result<Json<ConversationPreferences>, ApiError> {
    ensure_group(&auth, &group_id)?;
    if body.notification_mode.is_none()
        && body.receipt_mode.is_none()
        && body.hide_online_presence.is_none()
        && body.archived.is_none()
    {
        return Err(ApiError::BadRequest(
            "at least one of notification_mode, receipt_mode, hide_online_presence, or archived is required"
                .to_string(),
        ));
    }
    if let Some(ref mode) = body.notification_mode {
        validate_notification_mode(mode, state.public_groups.is_public(&group_id))?;
    }
    if let Some(ref mode) = body.receipt_mode {
        validate_receipt_mode(mode)?;
    }
    let existing = state
        .storage
        .get_conversation_preferences(&group_id, auth.sender_address.as_str())
        .await
        .map_err(ApiError::from)?;
    let previous_hide = existing.is_some_and(|prefs| prefs.hide_online_presence);
    let prefs = state
        .storage
        .upsert_conversation_preferences(
            &group_id,
            auth.sender_address.as_str(),
            ConversationPreferencesPatch {
                notification_mode: body.notification_mode,
                receipt_mode: body.receipt_mode,
                hide_online_presence: body.hide_online_presence,
                archived: body.archived,
            },
        )
        .await
        .map_err(ApiError::from)?;

    // Peers need an immediate presence correction when hide flips.
    if prefs.hide_online_presence != previous_hide {
        crate::services::presence_sync::publish_presence_for_group(
            &state,
            &group_id,
            auth.sender_address.as_str(),
        )
        .await;
    }

    Ok(Json(prefs))
}
