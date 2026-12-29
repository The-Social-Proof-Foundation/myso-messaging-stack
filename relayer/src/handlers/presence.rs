//! Client presence heartbeat for push gating, plus the online-peers snapshot.
//! `timestamp` is validated by wallet auth middleware, not this handler DTO.

use std::collections::HashSet;

use axum::extract::State;
use axum::Extension;
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::auth::AuthContext;
use crate::handlers::messages::error::ApiError;
use crate::models::WalletPrivacyPrefs;
use crate::services::presence_sync;
use crate::state::AppState;

/// One online co-member in one shared group (`GET /v1/users/presence`).
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct OnlinePeerEntry {
    pub group_id: String,
    pub member: String,
}

/// Every co-member currently online across the caller's groups, honoring each member's
/// per-group `hide_online_presence`. Pairs with `presence.updated` on `/v1/users/ws`:
/// clients load this snapshot on (re)connect, then apply live frames.
pub async fn get_user_presence(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Json<Vec<OnlinePeerEntry>>, ApiError> {
    let caller = auth.sender_address.to_ascii_lowercase();
    let mut entries = Vec::new();
    let mut seen_groups = HashSet::new();
    for group_id in state.membership_store.groups_for_member(&auth.sender_address) {
        if !seen_groups.insert(group_id.to_ascii_lowercase())
            || state.public_groups.is_public(&group_id)
        {
            continue;
        }
        for member in state.membership_store.list_member_addresses(&group_id) {
            if member.to_ascii_lowercase() == caller
                || !state.presence_registry.is_online(&member)
            {
                continue;
            }
            if presence_sync::effective_online_in_group(&state, &group_id, &member, true).await {
                entries.push(OnlinePeerEntry {
                    group_id: group_id.clone(),
                    member,
                });
            }
        }
    }
    Ok(Json(entries))
}

#[derive(Debug, Deserialize)]
pub struct PutPrivacyPrefsBody {
    pub sender_address: String,
    pub hide_online_presence: Option<bool>,
    pub hide_read_receipts: Option<bool>,
}

/// GET /v1/users/privacy-prefs — account-wide online status and read receipt switches.
pub async fn get_privacy_prefs(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Json<WalletPrivacyPrefs>, ApiError> {
    let prefs = state
        .storage
        .get_wallet_privacy_prefs(&auth.sender_address)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(prefs))
}

/// PUT /v1/users/privacy-prefs — changes whichever switches the body names, in every chat.
pub async fn put_privacy_prefs(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<PutPrivacyPrefsBody>,
) -> Result<Json<WalletPrivacyPrefs>, ApiError> {
    if body.sender_address != auth.sender_address {
        return Err(ApiError::Forbidden(
            "sender_address does not match authenticated wallet".to_string(),
        ));
    }
    if body.hide_online_presence.is_none() && body.hide_read_receipts.is_none() {
        return Err(ApiError::BadRequest(
            "at least one of hide_online_presence or hide_read_receipts is required".to_string(),
        ));
    }
    let previous = state
        .storage
        .get_wallet_privacy_prefs(&auth.sender_address)
        .await
        .map_err(ApiError::from)?;
    let next = WalletPrivacyPrefs {
        hide_online_presence: body.hide_online_presence.unwrap_or(previous.hide_online_presence),
        hide_read_receipts: body.hide_read_receipts.unwrap_or(previous.hide_read_receipts),
    };
    state
        .storage
        .set_wallet_privacy_prefs(&auth.sender_address, next)
        .await
        .map_err(ApiError::from)?;
    if previous.hide_online_presence != next.hide_online_presence {
        presence_sync::publish_presence_for_wallet(&state, &auth.sender_address).await;
    }
    Ok(Json(next))
}

#[derive(Debug, Deserialize)]
pub struct PostPresenceBody {
    pub sender_address: String,
    #[serde(default = "default_active")]
    pub active: bool,
}

fn default_active() -> bool {
    true
}

pub async fn post_presence(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<PostPresenceBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if body.sender_address != auth.sender_address {
        return Err(ApiError::Forbidden(
            "sender_address does not match authenticated wallet".to_string(),
        ));
    }

    if body.active {
        state
            .storage
            .update_presence(&auth.sender_address)
            .await
            .map_err(ApiError::from)?;
    } else {
        // Explicit logout / teardown — drop sticky last_seen so GET snapshots
        // and push gating do not treat the wallet as recently active.
        state
            .storage
            .clear_presence(&auth.sender_address)
            .await
            .map_err(ApiError::from)?;
    }

    Ok(Json(serde_json::json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::auth::{InMemoryMembershipStore, MembershipStore, MessagingPermission};
    use crate::config::Config;
    use crate::models::ConversationPreferencesPatch;
    use crate::services::block_check::BlockCheckService;
    use crate::services::push::PushService;
    use crate::storage::{create_storage, StorageType};

    fn auth(wallet: &str) -> AuthContext {
        AuthContext {
            sender_address: wallet.to_string(),
            public_key: vec![],
            scheme: crate::auth::schemes::SignatureScheme::Ed25519,
            authorized_group: None,
            zklogin: false,
            multisig: None,
        }
    }

    #[tokio::test]
    async fn snapshot_lists_online_co_members_and_honors_hidden_presence() {
        let config = Config::default();
        let membership: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
        for (group, wallet) in [
            ("dm-bob", "0xme"),
            ("dm-bob", "0xbob"),
            ("dm-carol", "0xme"),
            ("dm-carol", "0xcarol"),
            ("dm-dave", "0xme"),
            ("dm-dave", "0xdave"),
            ("other", "0xbob"),
            ("other", "0xerin"),
        ] {
            membership.add_member(group, wallet, vec![MessagingPermission::MessagingReader]);
        }
        let (sync_tx, _rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let state = AppState::new_for_tests(
            create_storage(StorageType::InMemory),
            sync_tx,
            membership,
            BlockCheckService::from_config(&config),
            PushService::from_config(&config),
        );
        for wallet in ["0xme", "0xbob", "0xcarol", "0xerin"] {
            state.presence_registry.connect(wallet);
        }
        state
            .storage
            .upsert_conversation_preferences(
                "dm-carol",
                "0xcarol",
                ConversationPreferencesPatch {
                    notification_mode: None,
                    receipt_mode: None,
                    hide_online_presence: Some(true),
                    archived: None,
                },
            )
            .await
            .unwrap();

        let Json(entries) = get_user_presence(State(state), Extension(auth("0xme")))
            .await
            .unwrap();

        // Bob is online; Carol hid presence; Dave is offline; Erin shares no group; self omitted.
        assert_eq!(
            entries,
            vec![OnlinePeerEntry {
                group_id: "dm-bob".to_string(),
                member: "0xbob".to_string(),
            }]
        );
    }

    #[tokio::test]
    async fn account_wide_privacy_hides_presence_and_reads_in_every_chat() {
        let config = Config::default();
        let membership: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
        for (group, wallet) in [("dm-bob", "0xme"), ("dm-bob", "0xbob"), ("grp", "0xme"), ("grp", "0xbob")] {
            membership.add_member(group, wallet, vec![MessagingPermission::MessagingReader]);
        }
        let (sync_tx, _rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let state = AppState::new_for_tests(
            create_storage(StorageType::InMemory),
            sync_tx,
            membership,
            BlockCheckService::from_config(&config),
            PushService::from_config(&config),
        );
        state.presence_registry.connect("0xme");
        state.presence_registry.connect("0xbob");

        let Json(before) = get_user_presence(State(state.clone()), Extension(auth("0xme")))
            .await
            .unwrap();
        assert_eq!(before.len(), 2);

        let Json(saved) = put_privacy_prefs(
            State(state.clone()),
            Extension(auth("0xbob")),
            Json(PutPrivacyPrefsBody {
                sender_address: "0xbob".to_string(),
                hide_online_presence: Some(true),
                hide_read_receipts: Some(true),
            }),
        )
        .await
        .unwrap();
        assert!(saved.hide_online_presence && saved.hide_read_receipts);

        let Json(after) = get_user_presence(State(state.clone()), Extension(auth("0xme")))
            .await
            .unwrap();
        assert!(after.is_empty());

        for i in 0..5u8 {
            let mut nonce = vec![0u8; 12];
            nonce[0] = i;
            state
                .storage
                .create_message(crate::models::Message::new(
                    "dm-bob".to_string(),
                    "0xme".to_string(),
                    vec![1],
                    nonce,
                    0,
                    vec![],
                    vec![0u8; 64],
                    vec![0u8; 33],
                ))
                .await
                .unwrap();
        }
        let mut bob_in_dm = auth("0xbob");
        bob_in_dm.authorized_group = Some("dm-bob".to_string());
        crate::handlers::group_features::post_receipts(
            State(state.clone()),
            axum::extract::Path("dm-bob".to_string()),
            Extension(bob_in_dm),
            Json(crate::handlers::group_features::PostReceiptBody {
                delivered_upto: Some(5),
                read_upto: Some(5),
            }),
        )
        .await
        .unwrap();
        let receipt = state.storage.get_receipt_state("dm-bob", "0xbob").await.unwrap();
        assert_eq!(receipt.delivered_upto, Some(5));
        assert_eq!(receipt.read_upto.unwrap_or(0), 0);

        let Json(partial) = put_privacy_prefs(
            State(state.clone()),
            Extension(auth("0xbob")),
            Json(PutPrivacyPrefsBody {
                sender_address: "0xbob".to_string(),
                hide_online_presence: Some(false),
                hide_read_receipts: None,
            }),
        )
        .await
        .unwrap();
        assert!(!partial.hide_online_presence && partial.hide_read_receipts);
    }
}
