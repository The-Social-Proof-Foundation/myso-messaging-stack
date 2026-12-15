//! Wallet-scoped presence: connection registry + group fan-out.
//!
//! Presence is maintained once per connected wallet, not per socket: the
//! registry refcounts every WebSocket connection (group feeds and the user
//! feed alike) and only the 0->1 (online) and 1->0 (offline) transitions
//! broadcast `presence.updated` — a wallet with 15 sockets across 15 groups
//! is still one presence state.
//!
//! Offline is debounced (grace period) so refreshes/reconnects don't flap.
//! Fan-out targets every group the wallet belongs to via
//! `MembershipStore::groups_for_member`; cross-instance delivery uses a single
//! `presence.changed` NOTIFY that each instance expands through its own
//! membership store. Live online is ephemeral (in-memory registry). Storage
//! last-seen remains for “last online …” labels and push gating; explicit
//! logout clears it via `POST /devices/presence` with `active: false`.

use std::collections::HashMap;
use std::sync::RwLock;
use std::time::Duration;

use tracing::warn;

use super::realtime::{PresenceChangedSignal, PresenceUpdatedEvent};
use crate::models::ConversationPreferences;
use crate::state::AppState;

/// Whether peers may observe this wallet as Online in `group_id`.
async fn shares_online_in_group(state: &AppState, group_id: &str, wallet: &str) -> bool {
    if hides_presence_globally(state, wallet).await {
        return false;
    }
    match state
        .storage
        .get_conversation_preferences(group_id, wallet)
        .await
    {
        Ok(Some(prefs)) => !prefs.hide_online_presence,
        Ok(None) => !ConversationPreferences::defaults().hide_online_presence,
        Err(err) => {
            warn!(
                "presence prefs lookup failed group={} wallet={}: {}",
                group_id, wallet, err
            );
            // Fail open (show online) so a storage blip doesn't force everyone offline.
            true
        }
    }
}

/// Account-wide "hide my online status". Fails open like the per-chat lookup.
pub async fn hides_presence_globally(state: &AppState, wallet: &str) -> bool {
    match state.storage.get_wallet_privacy_prefs(wallet).await {
        Ok(prefs) => prefs.hide_online_presence,
        Err(err) => {
            warn!("global presence prefs lookup failed wallet={}: {}", wallet, err);
            false
        }
    }
}

/// Re-publish a wallet's presence in every group after its account-wide setting flips.
pub async fn publish_presence_for_wallet(state: &AppState, wallet: &str) {
    if !state.realtime_enabled {
        return;
    }
    if !state.inline_realtime_publish {
        let signal = PresenceChangedSignal::new(
            wallet.to_string(),
            state.presence_registry.is_online(wallet),
        );
        match serde_json::to_string(&signal) {
            Ok(payload) => {
                if let Err(err) = state.storage.notify_realtime_event(&payload).await {
                    warn!("presence prefs correction notify failed for {}: {}", wallet, err);
                }
            }
            Err(err) => warn!("presence prefs correction serialize failed: {}", err),
        }
        return;
    }
    for group_id in state.membership_store.groups_for_member(wallet) {
        publish_presence_for_group(state, &group_id, wallet).await;
    }
}

/// Effective Online bit for a group channel (registry ∧ share prefs).
pub async fn effective_online_in_group(
    state: &AppState,
    group_id: &str,
    wallet: &str,
    registry_online: bool,
) -> bool {
    if !registry_online {
        return false;
    }
    shares_online_in_group(state, group_id, wallet).await
}

/// Re-publish presence after a prefs change so peers refresh immediately.
///
/// Inline mode updates the one group; Postgres mode re-emits a wallet-level
/// `presence.changed` so every instance re-fans out with prefs filtering.
pub async fn publish_presence_for_group(state: &AppState, group_id: &str, wallet: &str) {
    if !state.realtime_enabled || state.public_groups.is_public(group_id) {
        return;
    }
    let registry_online = state.presence_registry.is_online(wallet);
    if state.inline_realtime_publish {
        let online =
            effective_online_in_group(state, group_id, wallet, registry_online).await;
        state.realtime_hub.publish_presence(
            group_id,
            PresenceUpdatedEvent::new(group_id.to_string(), wallet.to_string(), online),
        );
        return;
    }
    let signal = PresenceChangedSignal::new(wallet.to_string(), registry_online);
    match serde_json::to_string(&signal) {
        Ok(payload) => {
            if let Err(err) = state.storage.notify_realtime_event(&payload).await {
                warn!("presence prefs correction notify failed for {}: {}", wallet, err);
            }
        }
        Err(err) => warn!("presence prefs correction serialize failed: {}", err),
    }
}

fn wallet_key(wallet: &str) -> String {
    wallet.to_ascii_lowercase()
}

/// Refcount of live WebSocket connections per wallet.
#[derive(Default)]
pub struct PresenceRegistry {
    connections: RwLock<HashMap<String, usize>>,
}

impl PresenceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a connection. Returns `true` on the 0->1 (online) transition.
    pub fn connect(&self, wallet: &str) -> bool {
        let key = wallet_key(wallet);
        let mut connections = self.connections.write().expect("presence registry poisoned");
        let count = connections.entry(key).or_insert(0);
        *count += 1;
        *count == 1
    }

    /// Unregisters a connection. Returns `true` on the 1->0 (offline) transition.
    pub fn disconnect(&self, wallet: &str) -> bool {
        let key = wallet_key(wallet);
        let mut connections = self.connections.write().expect("presence registry poisoned");
        match connections.get_mut(&key) {
            Some(count) => {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    connections.remove(&key);
                    true
                } else {
                    false
                }
            }
            None => false,
        }
    }

    pub fn is_online(&self, wallet: &str) -> bool {
        let key = wallet_key(wallet);
        let connections = self.connections.read().expect("presence registry poisoned");
        connections.get(&key).copied().unwrap_or(0) > 0
    }
}

/// Called by WS handlers when a connection opens.
pub async fn note_connect(state: &AppState, wallet: &str) {
    if state.presence_registry.connect(wallet) {
        broadcast_presence(state, wallet, true).await;
    }
}

/// Called by WS handlers when a connection closes. Offline is debounced:
/// broadcast only if the wallet is still fully disconnected after
/// `AppState::presence_offline_grace_secs` (env `PRESENCE_OFFLINE_GRACE_SECS`,
/// default 3). A reconnect inside the window suppresses the offline event.
///
/// Push gating is NOT debounced: the moment the last socket closes (app backgrounded or
/// killed), `last_seen` is cleared so the very next message/reaction pushes. A reconnect
/// re-stamps `last_seen` in the WS handler, so a brief blip costs at most one extra push.
pub fn note_disconnect(state: AppState, wallet: String) {
    if state.presence_registry.disconnect(&wallet) {
        let grace = Duration::from_secs(state.presence_offline_grace_secs.max(1));
        tokio::spawn(async move {
            if !state.presence_registry.is_online(&wallet) {
                if let Err(err) = state.storage.clear_presence(&wallet).await {
                    warn!("presence clear on disconnect failed for {}: {}", wallet, err);
                }
            }
            tokio::time::sleep(grace).await;
            if !state.presence_registry.is_online(&wallet) {
                broadcast_presence(&state, &wallet, false).await;
            }
        });
    }
}

async fn broadcast_presence(state: &AppState, wallet: &str, online: bool) {
    if !state.realtime_enabled {
        return;
    }

    if state.inline_realtime_publish {
        // Single-instance (in-memory) mode: fan out locally, prefs-filtered.
        for group_id in state.membership_store.groups_for_member(wallet) {
            // Public groups show an aggregate online count, not per-member presence.
            if state.public_groups.is_public(&group_id) {
                continue;
            }
            let effective = if online {
                shares_online_in_group(state, &group_id, wallet).await
            } else {
                false
            };
            state.realtime_hub.publish_presence(
                &group_id,
                PresenceUpdatedEvent::new(group_id.clone(), wallet.to_string(), effective),
            );
        }
    } else {
        // Postgres mode: one NOTIFY; every instance (including this one)
        // fans out through its own membership store via the LISTEN worker,
        // applying per-group hide_online_presence there.
        let signal = PresenceChangedSignal::new(wallet.to_string(), online);
        match serde_json::to_string(&signal) {
            Ok(payload) => {
                if let Err(err) = state.storage.notify_realtime_event(&payload).await {
                    warn!("presence notify failed for {}: {}", wallet, err);
                }
            }
            Err(err) => warn!("presence signal serialize failed: {}", err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_reports_transitions_only_on_first_and_last_connection() {
        let registry = PresenceRegistry::new();

        // 0 -> 1 is the online transition.
        assert!(registry.connect("0xalice"));
        assert!(registry.is_online("0xalice"));

        // Additional sockets (more groups, more tabs) are not transitions.
        assert!(!registry.connect("0xalice"));
        assert!(!registry.connect("0xalice"));

        // Dropping to a nonzero count is not a transition.
        assert!(!registry.disconnect("0xalice"));
        assert!(!registry.disconnect("0xalice"));
        assert!(registry.is_online("0xalice"));

        // 1 -> 0 is the offline transition.
        assert!(registry.disconnect("0xalice"));
        assert!(!registry.is_online("0xalice"));

        // Disconnecting an unknown wallet is a no-op.
        assert!(!registry.disconnect("0xalice"));
        assert!(!registry.disconnect("0xbob"));
    }

    #[test]
    fn registry_reconnect_within_grace_is_a_fresh_online_transition() {
        let registry = PresenceRegistry::new();

        assert!(registry.connect("0xalice"));
        assert!(registry.disconnect("0xalice"));
        // Reconnect after full disconnect: online transition fires again and
        // the pending offline debounce (checked via is_online) is suppressed.
        assert!(registry.connect("0xalice"));
        assert!(registry.is_online("0xalice"));
    }
}
