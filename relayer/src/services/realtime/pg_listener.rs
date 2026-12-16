//! Postgres LISTEN worker — receives metadata NOTIFY and publishes full wire payloads.

use std::sync::Arc;
use std::time::Duration;

use sqlx::postgres::PgListener;
use tracing::{info, warn};

use super::{
    GroupDiscoveredNotifyEvent, GroupHiddenNotifyEvent, MessageCreatedEvent, MessageDeletedEvent,
    MessageEditedEvent, PresenceChangedSignal, PresenceUpdatedEvent, PublicMessageNotifyEvent,
    ReadStateUpdatedEvent, ReceiptUpdatedEvent, RealtimeHub, TypingEvent, UserFeedEvent,
    WorkflowItemWireEvent, GROUP_DISCOVERED_EVENT_TYPE, GROUP_HIDDEN_EVENT_TYPE,
    MESSAGE_CREATED_EVENT_TYPE, MESSAGE_DELETED_EVENT_TYPE, MESSAGE_EDITED_EVENT_TYPE,
    MESSAGE_EVENTS_CHANNEL, PRESENCE_CHANGED_SIGNAL_TYPE, READ_STATE_UPDATED_EVENT_TYPE,
    PublicFrame, PUBLIC_MESSAGE_CREATED_EVENT_TYPE, PUBLIC_MESSAGE_DELETED_EVENT_TYPE,
    PUBLIC_MESSAGE_REACTED_EVENT_TYPE, PUBLIC_MESSAGE_RESTORED_EVENT_TYPE,
    RECEIPT_UPDATED_EVENT_TYPE, TYPING_START_EVENT_TYPE,
    TYPING_STOP_EVENT_TYPE, WORKFLOW_ITEM_CREATED_EVENT_TYPE, WORKFLOW_ITEM_UPDATED_EVENT_TYPE,
};
use crate::auth::MembershipStore;
use crate::handlers::public_groups::PublicMessageResponse;
use crate::services::public_groups::PublicGroupRegistry;
use crate::storage::StorageAdapter;

pub struct PgListenerService {
    database_url: String,
    storage: Arc<dyn StorageAdapter>,
    hub: Arc<RealtimeHub>,
    /// Presence fan-out: each instance expands wallet-level `presence.changed`
    /// signals to group channels through its own membership store.
    membership_store: Arc<dyn MembershipStore>,
    public_groups: Arc<PublicGroupRegistry>,
}

impl PgListenerService {
    pub fn new(
        database_url: String,
        storage: Arc<dyn StorageAdapter>,
        hub: Arc<RealtimeHub>,
        membership_store: Arc<dyn MembershipStore>,
        public_groups: Arc<PublicGroupRegistry>,
    ) -> Self {
        Self {
            database_url,
            storage,
            hub,
            membership_store,
            public_groups,
        }
    }

    pub async fn run(&self) {
        loop {
            match self.listen_loop().await {
                Ok(()) => warn!("postgres listener loop exited unexpectedly"),
                Err(err) => warn!("postgres listener error: {err}"),
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    async fn listen_loop(&self) -> Result<(), String> {
        let mut listener = PgListener::connect(&self.database_url)
            .await
            .map_err(|e| e.to_string())?;
        listener
            .listen(MESSAGE_EVENTS_CHANNEL)
            .await
            .map_err(|e| e.to_string())?;

        info!("listening on postgres channel '{MESSAGE_EVENTS_CHANNEL}'");

        loop {
            let notification = listener.recv().await.map_err(|e| e.to_string())?;
            let payload = notification.payload();
            let event_type = serde_json::from_str::<serde_json::Value>(payload)
                .ok()
                .and_then(|v| v.get("type").and_then(|t| t.as_str()).map(str::to_string));

            match event_type.as_deref() {
                Some(MESSAGE_CREATED_EVENT_TYPE) => {
                    let event: MessageCreatedEvent = match serde_json::from_str(payload) {
                        Ok(event) => event,
                        Err(err) => {
                            warn!("invalid NOTIFY payload on {MESSAGE_EVENTS_CHANNEL}: {err}");
                            continue;
                        }
                    };
                    if let Err(err) =
                        RealtimeHub::load_and_publish(&self.hub, &self.storage, event).await
                    {
                        warn!("failed to load message for realtime fan-out: {err}");
                    }
                }
                Some(MESSAGE_DELETED_EVENT_TYPE) => {
                    let event: MessageDeletedEvent = match serde_json::from_str(payload) {
                        Ok(event) => event,
                        Err(err) => {
                            warn!("invalid NOTIFY payload on {MESSAGE_EVENTS_CHANNEL}: {err}");
                            continue;
                        }
                    };
                    if let Err(err) = RealtimeHub::load_and_publish_deleted(
                        &self.hub,
                        &self.storage,
                        event,
                    )
                    .await
                    {
                        warn!("failed to load deleted message for realtime fan-out: {err}");
                    }
                }
                Some(MESSAGE_EDITED_EVENT_TYPE) => {
                    let event: MessageEditedEvent = match serde_json::from_str(payload) {
                        Ok(event) => event,
                        Err(err) => {
                            warn!("invalid NOTIFY payload on {MESSAGE_EVENTS_CHANNEL}: {err}");
                            continue;
                        }
                    };
                    if let Err(err) = RealtimeHub::load_and_publish_edited(
                        &self.hub,
                        &self.storage,
                        event,
                    )
                    .await
                    {
                        warn!("failed to load edited message for realtime fan-out: {err}");
                    }
                }
                Some(
                    PUBLIC_MESSAGE_CREATED_EVENT_TYPE
                    | PUBLIC_MESSAGE_DELETED_EVENT_TYPE
                    | PUBLIC_MESSAGE_RESTORED_EVENT_TYPE
                    | PUBLIC_MESSAGE_REACTED_EVENT_TYPE,
                ) => {
                    let event: PublicMessageNotifyEvent = match serde_json::from_str(payload) {
                        Ok(event) => event,
                        Err(err) => {
                            warn!("invalid NOTIFY payload on {MESSAGE_EVENTS_CHANNEL}: {err}");
                            continue;
                        }
                    };
                    match self.public_groups.store().get_message(event.message_id).await {
                        Ok(Some(message)) => {
                            let Some(frame) = PublicFrame::from_event_type(&event.event_type) else {
                                continue;
                            };
                            if frame == PublicFrame::Created {
                                self.public_groups.note_message(
                                    &message.group_id,
                                    message.seq,
                                    message.created_at,
                                    &message.sender,
                                );
                            }
                            let mut wire = PublicMessageResponse::from(message);
                            if frame == PublicFrame::Reacted {
                                match self
                                    .public_groups
                                    .store()
                                    .reaction_summaries(&[wire.id], None, &[])
                                    .await
                                {
                                    Ok(mut found) => {
                                        wire.reactions = found.remove(&wire.id).unwrap_or_default();
                                    }
                                    Err(err) => {
                                        warn!("failed to load public reactions for fan-out: {err}");
                                        continue;
                                    }
                                }
                            }
                            self.hub.publish_public_message(&event.group_id, frame, wire);
                        }
                        Ok(None) => warn!("public message {} not found for fan-out", event.message_id),
                        Err(err) => warn!("failed to load public message for fan-out: {err}"),
                    }
                }
                Some(RECEIPT_UPDATED_EVENT_TYPE) => {
                    let event: ReceiptUpdatedEvent = match serde_json::from_str(payload) {
                        Ok(event) => event,
                        Err(err) => {
                            warn!("invalid NOTIFY payload on {MESSAGE_EVENTS_CHANNEL}: {err}");
                            continue;
                        }
                    };
                    self.hub.publish_receipt(&event.group_id.clone(), event);
                }
                Some(READ_STATE_UPDATED_EVENT_TYPE) => {
                    // Metadata only — the blob itself is re-fetched over REST.
                    let event: ReadStateUpdatedEvent = match serde_json::from_str(payload) {
                        Ok(event) => event,
                        Err(err) => {
                            warn!("invalid NOTIFY payload on {MESSAGE_EVENTS_CHANNEL}: {err}");
                            continue;
                        }
                    };
                    self.hub.publish_user_event(UserFeedEvent::ReadStateUpdated {
                        wallet: event.wallet,
                        blob_version: event.blob_version,
                    });
                }
                Some(TYPING_START_EVENT_TYPE) | Some(TYPING_STOP_EVENT_TYPE) => {
                    // Ephemeral — publish directly to the group channel.
                    let event: TypingEvent = match serde_json::from_str(payload) {
                        Ok(event) => event,
                        Err(err) => {
                            warn!("invalid NOTIFY payload on {MESSAGE_EVENTS_CHANNEL}: {err}");
                            continue;
                        }
                    };
                    self.hub.publish_typing(&event.group_id.clone(), event);
                }
                Some(PRESENCE_CHANGED_SIGNAL_TYPE) => {
                    // Wallet-level signal — fan out to the wallet's groups
                    // through this instance's membership store.
                    let signal: PresenceChangedSignal = match serde_json::from_str(payload) {
                        Ok(signal) => signal,
                        Err(err) => {
                            warn!("invalid NOTIFY payload on {MESSAGE_EVENTS_CHANNEL}: {err}");
                            continue;
                        }
                    };
                    let hidden_everywhere = signal.online
                        && self
                            .storage
                            .get_wallet_privacy_prefs(&signal.member)
                            .await
                            .is_ok_and(|prefs| prefs.hide_online_presence);
                    for group_id in self.membership_store.groups_for_member(&signal.member) {
                        // Public groups show an aggregate online count, not per-member presence.
                        if self.public_groups.is_public(&group_id) {
                            continue;
                        }
                        let online = if signal.online && !hidden_everywhere {
                            match self
                                .storage
                                .get_conversation_preferences(&group_id, &signal.member)
                                .await
                            {
                                Ok(Some(prefs)) => !prefs.hide_online_presence,
                                Ok(None) => true,
                                Err(err) => {
                                    warn!(
                                        "presence prefs lookup failed group={} wallet={}: {}",
                                        group_id, signal.member, err
                                    );
                                    true
                                }
                            }
                        } else {
                            false
                        };
                        self.hub.publish_presence(
                            &group_id,
                            PresenceUpdatedEvent::new(
                                group_id.clone(),
                                signal.member.clone(),
                                online,
                            ),
                        );
                    }
                }
                Some(WORKFLOW_ITEM_CREATED_EVENT_TYPE) => {
                    let event: WorkflowItemWireEvent = match serde_json::from_str(payload) {
                        Ok(event) => event,
                        Err(err) => {
                            warn!("invalid NOTIFY payload on {MESSAGE_EVENTS_CHANNEL}: {err}");
                            continue;
                        }
                    };
                    self.hub.publish_user_event(UserFeedEvent::WorkflowItemCreated {
                        wallet: event.wallet,
                        item_id: event.item_id,
                        item_type: event.item_type,
                        status: event.status,
                    });
                }
                Some(WORKFLOW_ITEM_UPDATED_EVENT_TYPE) => {
                    let event: WorkflowItemWireEvent = match serde_json::from_str(payload) {
                        Ok(event) => event,
                        Err(err) => {
                            warn!("invalid NOTIFY payload on {MESSAGE_EVENTS_CHANNEL}: {err}");
                            continue;
                        }
                    };
                    self.hub.publish_user_event(UserFeedEvent::WorkflowItemUpdated {
                        wallet: event.wallet,
                        item_id: event.item_id,
                        item_type: event.item_type,
                        status: event.status,
                    });
                }
                Some(GROUP_DISCOVERED_EVENT_TYPE) => {
                    let event: GroupDiscoveredNotifyEvent = match serde_json::from_str(payload) {
                        Ok(event) => event,
                        Err(err) => {
                            warn!("invalid NOTIFY payload on {MESSAGE_EVENTS_CHANNEL}: {err}");
                            continue;
                        }
                    };
                    self.hub.publish_user_event(UserFeedEvent::GroupDiscovered {
                        wallet: event.wallet,
                        group_id: event.group_id,
                        reason: event.reason,
                    });
                }
                Some(GROUP_HIDDEN_EVENT_TYPE) => {
                    let event: GroupHiddenNotifyEvent = match serde_json::from_str(payload) {
                        Ok(event) => event,
                        Err(err) => {
                            warn!("invalid NOTIFY payload on {MESSAGE_EVENTS_CHANNEL}: {err}");
                            continue;
                        }
                    };
                    self.hub.publish_user_event(UserFeedEvent::GroupHidden {
                        wallet: event.wallet,
                        group_id: event.group_id,
                    });
                }
                other => {
                    warn!(
                        "unknown NOTIFY event type {:?} on {MESSAGE_EVENTS_CHANNEL}",
                        other
                    );
                }
            }
        }
    }
}
