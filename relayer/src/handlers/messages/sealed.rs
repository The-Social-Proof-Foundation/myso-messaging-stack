use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    Json,
};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::auth::signature::strip_hex_prefix;
use crate::models::{Message, MessageAttribution, MessageKind};
use crate::state::AppState;
use crate::storage::StorageError;

use super::error::ApiError;
use super::handlers::store_notification_envelopes;
use super::request::NotificationEnvelopeRequest;
use super::response::{CreateMessageResponse, MessageResponse};

pub const SEALED_MIN_MEMBERS: usize = 3;
const SEALED_MAX_SKEW_SECS: i64 = 300;

#[derive(Debug, Deserialize)]
pub struct SealedMessageRequest {
    pub group_id: String,
    pub encrypted_text: String,
    pub nonce: String,
    pub key_version: i64,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub notify_wallets: Vec<String>,
    #[serde(default)]
    pub notification_envelopes: Vec<NotificationEnvelopeRequest>,
    #[serde(default)]
    pub skip_push: bool,
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim)
}

fn decode_fixed<const N: usize>(value: Option<&str>, name: &str) -> Result<[u8; N], ApiError> {
    let raw = value.ok_or_else(|| ApiError::Unauthorized(format!("Missing {name} header")))?;
    hex::decode(strip_hex_prefix(raw))
        .ok()
        .and_then(|b| <[u8; N]>::try_from(b).ok())
        .ok_or_else(|| ApiError::Unauthorized(format!("Invalid {name} header")))
}

pub fn sealed_signing_message(timestamp: i64, group_id: &str, body: &[u8]) -> String {
    format!("sealed:v1:{timestamp}:{group_id}:{}", hex::encode(Sha256::digest(body)))
}

pub async fn create_sealed_message(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<CreateMessageResponse>), ApiError> {
    let key = decode_fixed::<32>(header(&headers, "x-epoch-key"), "X-Epoch-Key")?;
    let signature = decode_fixed::<64>(header(&headers, "x-epoch-signature"), "X-Epoch-Signature")?;
    let timestamp: i64 = header(&headers, "x-timestamp")
        .and_then(|t| t.parse().ok())
        .ok_or_else(|| ApiError::Unauthorized("Missing or invalid X-Timestamp header".into()))?;
    if (chrono::Utc::now().timestamp() - timestamp).abs() > SEALED_MAX_SKEW_SECS {
        return Err(ApiError::Unauthorized("Request timestamp out of range".into()));
    }
    let req: SealedMessageRequest = serde_json::from_slice(&body)
        .map_err(|e| ApiError::BadRequest(format!("Invalid request body: {e}")))?;
    let verifying = VerifyingKey::from_bytes(&key)
        .map_err(|_| ApiError::Unauthorized("Invalid X-Epoch-Key".into()))?;
    verifying
        .verify(
            sealed_signing_message(timestamp, &req.group_id, &body).as_bytes(),
            &Signature::from_bytes(&signature),
        )
        .map_err(|_| ApiError::Unauthorized("Invalid epoch signature".into()))?;

    let kind = match req.kind.as_deref().unwrap_or("message") {
        "message" => MessageKind::Message,
        "event" => MessageKind::Event,
        other => {
            return Err(ApiError::BadRequest(format!(
                "sealed rows carry kind message or event, not '{other}'"
            )))
        }
    };
    if kind != MessageKind::Event && !req.notify_wallets.is_empty() {
        return Err(ApiError::BadRequest("notify_wallets is only valid for event rows".into()));
    }
    let encrypted = hex::decode(&req.encrypted_text)
        .map_err(|e| ApiError::BadRequest(format!("Invalid hex in encrypted_text: {e}")))?;
    let nonce = hex::decode(&req.nonce)
        .ok()
        .filter(|n| n.len() == 12)
        .ok_or_else(|| ApiError::BadRequest("nonce must be 12 hex bytes".into()))?;

    let epoch = match myso_mls::inspect(&encrypted) {
        Ok(myso_mls::MessageInfo::Application { group_id: mls_group, epoch })
            if mls_group == req.group_id.as_bytes() =>
        {
            epoch
        }
        _ => {
            return Err(ApiError::BadRequest(
                "sealed rows must carry an MLS application message for this group".into(),
            ))
        }
    };
    let current = state
        .mls
        .current_epoch(&req.group_id)
        .await
        .map_err(|e| ApiError::Internal(format!("mls epoch: {e}")))?;
    if epoch != current && epoch + 1 != current {
        return Err(ApiError::Conflict(format!(
            "sealed row for epoch {epoch}; group is at epoch {current}"
        )));
    }
    let registered = state
        .mls
        .has_epoch_key(&req.group_id, epoch, &key)
        .await
        .map_err(|e| ApiError::Internal(format!("mls epoch key: {e}")))?;
    if !registered {
        return Err(ApiError::Forbidden("Epoch key is not registered for this group".into()));
    }
    let members = state.membership_store.list_member_addresses(&req.group_id);
    if members.len() < SEALED_MIN_MEMBERS {
        return Err(ApiError::Forbidden(format!(
            "sealed sender needs at least {SEALED_MIN_MEMBERS} members"
        )));
    }

    let idempotency_key = format!("sealed:{}", hex::encode(&Sha256::digest(&encrypted)[..16]));
    let message = Message::with_attribution(
        req.group_id.clone(),
        String::new(),
        encrypted,
        nonce,
        req.key_version,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        MessageAttribution::human_message(),
        kind,
        Some(idempotency_key.clone()),
    );
    let created = match state.storage.create_message(message).await {
        Ok(m) => m,
        Err(StorageError::DuplicateIdempotencyKey) => {
            let existing = state
                .storage
                .get_message_by_idempotency_key(&idempotency_key)
                .await?
                .ok_or(StorageError::DuplicateIdempotencyKey)?;
            return Ok((StatusCode::OK, Json(CreateMessageResponse::of(&existing))));
        }
        Err(e) => return Err(e.into()),
    };
    let group_id = req.group_id.clone();

    store_notification_envelopes(&state, created.id, &req.notification_envelopes)?;

    if state.realtime_enabled && state.inline_realtime_publish {
        let wire: MessageResponse = created.clone().into();
        state.realtime_hub.publish_wire(&group_id, wire);
    }

    if created.kind == MessageKind::Event {
        let mut targets: Vec<String> = req
            .notify_wallets
            .iter()
            .map(|w| w.trim().to_ascii_lowercase())
            .filter(|w| members.iter().any(|m| m.eq_ignore_ascii_case(w)))
            .collect();
        targets.sort();
        targets.dedup();
        if !targets.is_empty() {
            if let Err(err) = state
                .storage
                .record_event_notifications(
                    &group_id,
                    created.id,
                    created.order.unwrap_or(0),
                    "",
                    &targets,
                )
                .await
            {
                tracing::warn!("event notification bookkeeping failed: {err}");
            }
            if let Ok(activity) = state.storage.get_group_activity(&group_id, i64::MAX, "").await {
                state
                    .realtime_hub
                    .publish_group_activity(&group_id, activity.latest_order);
            }
        }
        if !req.skip_push {
            for target in targets {
                let push = state.push_service.clone();
                let storage = state.storage.clone();
                let membership = state.membership_store.clone();
                let notification_push = state.notification_push.clone();
                let visible = state.push_service.visible_alerts();
                let attribution = created.attribution.clone();
                let group = group_id.clone();
                let event_id = created.id;
                tokio::spawn(async move {
                    push.notify_new_message(
                        &storage,
                        &membership,
                        &notification_push,
                        visible,
                        &group,
                        event_id,
                        "",
                        &attribution,
                        "event",
                        Some(target.as_str()),
                        None,
                        None,
                    )
                    .await;
                });
            }
        }
        let _ = state.sync_notifier.send(());
        return Ok((StatusCode::CREATED, Json(CreateMessageResponse::of(&created))));
    }

    if !req.skip_push {
        let push = state.push_service.clone();
        let storage = state.storage.clone();
        let membership = state.membership_store.clone();
        let notification_push = state.notification_push.clone();
        let visible = state.push_service.visible_alerts();
        let attribution = created.attribution.clone();
        let push_group_id = group_id.clone();
        let message_id = created.id;
        let push_kind = kind.as_str().to_string();
        let wire = serde_json::to_value(MessageResponse::from(created.clone())).ok();
        tokio::spawn(async move {
            push.notify_new_message(
                &storage,
                &membership,
                &notification_push,
                visible,
                &push_group_id,
                message_id,
                "",
                &attribution,
                &push_kind,
                None,
                wire.as_ref(),
                None,
            )
            .await;
        });
    }
    let _ = state.sync_notifier.send(());
    Ok((StatusCode::CREATED, Json(CreateMessageResponse::of(&created))))
}
