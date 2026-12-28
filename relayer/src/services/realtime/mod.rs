//! In-process realtime fan-out for WebSocket subscribers.

mod pg_listener;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tracing::warn;
use uuid::Uuid;

use crate::auth::MembershipStore;
use crate::config::Config;
use crate::handlers::messages::response::MessageResponse;
use crate::handlers::public_groups::PublicMessageResponse;
use crate::models::MemberReceipt;
use crate::storage::{StorageAdapter, StorageResult};

pub use pg_listener::PgListenerService;

pub const MESSAGE_EVENTS_CHANNEL: &str = "message_events";

pub const MESSAGE_CREATED_EVENT_TYPE: &str = "message.created";
pub const MESSAGE_DELETED_EVENT_TYPE: &str = "message.deleted";
pub const MESSAGE_EDITED_EVENT_TYPE: &str = "message.edited";
pub const GROUP_ACTIVITY_EVENT_TYPE: &str = "group.activity";
pub const READ_STATE_UPDATED_EVENT_TYPE: &str = "read_state.updated";
pub const GROUP_DISCOVERED_EVENT_TYPE: &str = "group.discovered";
pub const GROUP_HIDDEN_EVENT_TYPE: &str = "group.hidden";
pub const WORKFLOW_ITEM_CREATED_EVENT_TYPE: &str = "workflow.item.created";
pub const WORKFLOW_ITEM_UPDATED_EVENT_TYPE: &str = "workflow.item.updated";
pub const TYPING_START_EVENT_TYPE: &str = "typing.start";
pub const TYPING_STOP_EVENT_TYPE: &str = "typing.stop";
pub const PRESENCE_UPDATED_EVENT_TYPE: &str = "presence.updated";
/// Cross-instance NOTIFY signal for wallet presence transitions. Carries no
/// group — each instance fans out through its own membership store.
pub const PRESENCE_CHANGED_SIGNAL_TYPE: &str = "presence.changed";
pub const RECEIPT_UPDATED_EVENT_TYPE: &str = "receipt.updated";
pub const PUBLIC_MESSAGE_CREATED_EVENT_TYPE: &str = "public_message.created";
pub const PUBLIC_MESSAGE_DELETED_EVENT_TYPE: &str = "public_message.deleted";
/// A message hidden after reports that a review restored.
pub const PUBLIC_MESSAGE_RESTORED_EVENT_TYPE: &str = "public_message.restored";
pub const PUBLIC_MESSAGE_REACTED_EVENT_TYPE: &str = "public_message.reacted";

/// What happened to a public message, as sent to open threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicFrame {
    Created,
    /// Deleted, or hidden pending review: content is withheld.
    Withheld,
    Restored,
    /// Reactions changed; the message carries its new reaction summaries.
    Reacted,
}

impl PublicFrame {
    pub fn event_type(self) -> &'static str {
        match self {
            Self::Created => PUBLIC_MESSAGE_CREATED_EVENT_TYPE,
            Self::Withheld => PUBLIC_MESSAGE_DELETED_EVENT_TYPE,
            Self::Restored => PUBLIC_MESSAGE_RESTORED_EVENT_TYPE,
            Self::Reacted => PUBLIC_MESSAGE_REACTED_EVENT_TYPE,
        }
    }

    pub fn from_event_type(event_type: &str) -> Option<Self> {
        [Self::Created, Self::Withheld, Self::Restored, Self::Reacted]
            .into_iter()
            .find(|f| f.event_type() == event_type)
    }
}
/// Minimum gap between inbox `group.activity` bumps for one public group.
pub const PUBLIC_ACTIVITY_INTERVAL: Duration = Duration::from_secs(5);

/// Cross-instance NOTIFY payload for public-group messages (ids only; listeners load the row).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PublicMessageNotifyEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub group_id: String,
    pub message_id: Uuid,
}

/// Public-group message frame. Carries no signature or public key (fetched on request).
/// Shared by every subscriber (`Arc`) and serialized once, since a public group can have
/// thousands of readers per message.
#[derive(Debug, Clone, Serialize)]
pub struct PublicMessageWireEvent {
    #[serde(rename = "type")]
    pub event_type: &'static str,
    pub message: PublicMessageResponse,
    /// This frame as JSON, ready to send.
    #[serde(skip)]
    pub json: String,
}

/// Seconds a `typing.start` stays valid without a refresh. The explicit
/// `typing.stop` is the primary clear; this TTL is the recovery mechanism
/// when a stop is never received (crash, network drop).
pub const TYPING_TTL_SECONDS: i64 = 5;

/// Cross-instance signal (Postgres NOTIFY metadata).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageCreatedEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub group_id: String,
    pub message_id: Uuid,
    pub order: i64,
    pub sender: String,
}

impl MessageCreatedEvent {
    pub fn new(group_id: String, message_id: Uuid, order: i64, sender: String) -> Self {
        Self {
            event_type: "message.created".to_string(),
            group_id,
            message_id,
            order,
            sender,
        }
    }
}

/// Cross-instance signal for soft-deleted messages (open-thread tombstone fan-out).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageDeletedEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub group_id: String,
    pub message_id: Uuid,
    pub order: i64,
    pub sender: String,
}

impl MessageDeletedEvent {
    pub fn new(group_id: String, message_id: Uuid, order: i64, sender: String) -> Self {
        Self {
            event_type: MESSAGE_DELETED_EVENT_TYPE.to_string(),
            group_id,
            message_id,
            order,
            sender,
        }
    }
}

/// Cross-instance signal for edited messages (open-thread ciphertext fan-out).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageEditedEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub group_id: String,
    pub message_id: Uuid,
    pub order: i64,
    pub sender: String,
}

impl MessageEditedEvent {
    pub fn new(group_id: String, message_id: Uuid, order: i64, sender: String) -> Self {
        Self {
            event_type: MESSAGE_EDITED_EVENT_TYPE.to_string(),
            group_id,
            message_id,
            order,
            sender,
        }
    }
}

/// Peer-visible delivery/read watermark advance (group WS + user feed).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReceiptUpdatedEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub group_id: String,
    pub member: String,
    pub delivered_upto: u64,
    pub read_upto: u64,
}

impl ReceiptUpdatedEvent {
    pub fn new(group_id: String, receipt: &MemberReceipt) -> Self {
        Self {
            event_type: RECEIPT_UPDATED_EVENT_TYPE.to_string(),
            group_id,
            member: receipt.member.clone(),
            delivered_upto: receipt.delivered_upto,
            read_upto: receipt.read_upto,
        }
    }
}

/// Cross-instance NOTIFY payload for read-state writes (metadata only — the
/// encrypted blob stays in storage; clients re-fetch it over REST).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReadStateUpdatedEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub wallet: String,
    pub blob_version: u64,
}

impl ReadStateUpdatedEvent {
    pub fn new(wallet: String, blob_version: u64) -> Self {
        Self {
            event_type: READ_STATE_UPDATED_EVENT_TYPE.to_string(),
            wallet,
            blob_version,
        }
    }
}

/// NOTIFY payload for workflow inbox item creation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkflowItemWireEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub wallet: String,
    pub item_id: Uuid,
    pub item_type: String,
    pub status: String,
}

/// NOTIFY payload for workflow inbox item updates.
pub type WorkflowItemUpdatedEvent = WorkflowItemWireEvent;

/// NOTIFY payload for wallet-scoped group discovery (includes routing wallet).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GroupDiscoveredNotifyEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub wallet: String,
    pub group_id: String,
    pub reason: DiscoveryReason,
}

/// NOTIFY payload for wallet-scoped group hiding (includes routing wallet).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GroupHiddenNotifyEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub wallet: String,
    pub group_id: String,
}

pub async fn notify_workflow_item_event(
    pool: &sqlx::PgPool,
    event: WorkflowItemWireEvent,
) -> Result<(), String> {
    let payload = serde_json::to_string(&event).map_err(|e| e.to_string())?;
    sqlx::query("SELECT pg_notify($1, $2)")
        .bind(MESSAGE_EVENTS_CHANNEL)
        .bind(payload)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Cross-instance user-feed delivery for discovery/hide events on Postgres.
pub async fn notify_user_feed_event(pool: &sqlx::PgPool, event: &UserFeedEvent) -> Result<(), String> {
    let payload = match event {
        UserFeedEvent::GroupDiscovered {
            wallet,
            group_id,
            reason,
        } => serde_json::to_string(&GroupDiscoveredNotifyEvent {
            event_type: GROUP_DISCOVERED_EVENT_TYPE.to_string(),
            wallet: wallet.clone(),
            group_id: group_id.clone(),
            reason: *reason,
        }),
        UserFeedEvent::GroupHidden { wallet, group_id } => {
            serde_json::to_string(&GroupHiddenNotifyEvent {
                event_type: GROUP_HIDDEN_EVENT_TYPE.to_string(),
                wallet: wallet.clone(),
                group_id: group_id.clone(),
            })
        }
        UserFeedEvent::WorkflowItemCreated {
            wallet,
            item_id,
            item_type,
            status,
        } => serde_json::to_string(&WorkflowItemWireEvent {
            event_type: WORKFLOW_ITEM_CREATED_EVENT_TYPE.to_string(),
            wallet: wallet.clone(),
            item_id: *item_id,
            item_type: item_type.clone(),
            status: status.clone(),
        }),
        UserFeedEvent::WorkflowItemUpdated {
            wallet,
            item_id,
            item_type,
            status,
        } => serde_json::to_string(&WorkflowItemWireEvent {
            event_type: WORKFLOW_ITEM_UPDATED_EVENT_TYPE.to_string(),
            wallet: wallet.clone(),
            item_id: *item_id,
            item_type: item_type.clone(),
            status: status.clone(),
        }),
        UserFeedEvent::GroupActivity { .. }
        | UserFeedEvent::ReadStateUpdated { .. }
        | UserFeedEvent::ReceiptUpdated { .. }
        | UserFeedEvent::PresenceUpdated { .. } => {
            // Fan-out via storage-side NOTIFY (message.created / read-state / receipts) or,
            // for presence, the wallet-level `presence.changed` signal each instance expands.
            return Ok(());
        }
    }
    .map_err(|e| e.to_string())?;
    sqlx::query("SELECT pg_notify($1, $2)")
        .bind(MESSAGE_EVENTS_CHANNEL)
        .bind(payload)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Wallet-scoped user-feed events (`/v1/users/ws`).
///
/// The internal envelope carries routing data (the target wallet) used for
/// per-connection filtering; [`UserFeedEvent::wire_frame`] strips it from
/// wallet-targeted frames before they are sent. Payloads are metadata only —
/// never ciphertext, membership lists, or group contents. The WebSocket is a
/// notification mechanism; REST stays the canonical source of truth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserFeedEvent {
    /// A message was stored in `group_id` — delivered to every connected
    /// member of the group.
    GroupActivity { group_id: String, latest_order: i64 },
    /// The wallet's encrypted read-state blob changed (cross-device sync) —
    /// delivered only to connections of that wallet.
    ReadStateUpdated { wallet: String, blob_version: u64 },
    /// A peer advanced delivery/read watermarks in `group_id` — membership-
    /// filtered (same as `group.activity`) so senders see ticks without an
    /// open group socket.
    ReceiptUpdated {
        group_id: String,
        member: String,
        delivered_upto: u64,
        read_upto: u64,
    },
    /// A conversation appeared for `wallet` (created/invited/joined) —
    /// delivered only to connections of that wallet.
    GroupDiscovered {
        wallet: String,
        group_id: String,
        reason: DiscoveryReason,
    },
    /// A conversation should leave `wallet`'s sidebar (membership removed
    /// today; archived/blocked/workflow hiding tomorrow).
    GroupHidden { wallet: String, group_id: String },
    /// `member`'s effective online state in `group_id` changed — membership-
    /// filtered so inbox avatars update without an open group socket.
    PresenceUpdated {
        group_id: String,
        member: String,
        online: bool,
    },
    /// A workflow inbox item was created for `wallet`.
    WorkflowItemCreated {
        wallet: String,
        item_id: Uuid,
        item_type: String,
        status: String,
    },
    /// A workflow inbox item changed status for `wallet`.
    WorkflowItemUpdated {
        wallet: String,
        item_id: Uuid,
        item_type: String,
        status: String,
    },
}

/// Best-effort provenance for `group.discovered`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiscoveryReason {
    /// The wallet created the group in the same transaction.
    Created,
    /// The wallet was added by someone else.
    Invited,
    /// The wallet joined a public group itself.
    Joined,
}

/// Membership check with case-insensitive fallback for address / group id.
fn membership_allows(membership: &dyn MembershipStore, group_id: &str, wallet: &str) -> bool {
    if membership.is_member(group_id, wallet) {
        return true;
    }
    let wallet_l = wallet.to_ascii_lowercase();
    let group_l = group_id.to_ascii_lowercase();
    if (wallet_l != wallet || group_l != group_id) && membership.is_member(&group_l, &wallet_l) {
        return true;
    }
    // Scan reverse index when exact keys differ only by casing.
    for candidate in [wallet, wallet_l.as_str()] {
        for known_group in membership.groups_for_member(candidate) {
            if known_group.eq_ignore_ascii_case(group_id)
                && membership.is_member(&known_group, candidate)
            {
                return true;
            }
        }
    }
    false
}

impl UserFeedEvent {
    /// Whether this event should be delivered to a connection authenticated
    /// as `wallet`. Activity / receipt events use a membership check (with
    /// case-insensitive fallback for hex address / group id casing drift);
    /// wallet-targeted events use an exact match.
    pub fn matches_wallet(&self, wallet: &str, membership: &dyn MembershipStore) -> bool {
        match self {
            UserFeedEvent::GroupActivity { group_id, .. }
            | UserFeedEvent::ReceiptUpdated { group_id, .. } => {
                membership_allows(membership, group_id, wallet)
            }
            UserFeedEvent::PresenceUpdated { group_id, member, .. } => {
                !member.eq_ignore_ascii_case(wallet)
                    && membership_allows(membership, group_id, wallet)
            }
            UserFeedEvent::ReadStateUpdated { wallet: target, .. } => target == wallet,
            UserFeedEvent::GroupDiscovered { wallet: target, .. } => target == wallet,
            UserFeedEvent::GroupHidden { wallet: target, .. } => target == wallet,
            UserFeedEvent::WorkflowItemCreated { wallet: target, .. } => target == wallet,
            UserFeedEvent::WorkflowItemUpdated { wallet: target, .. } => target == wallet,
        }
    }

    /// JSON frame sent to clients. Discovery frames omit the target wallet —
    /// the event is already wallet-scoped and server-filtered.
    pub fn wire_frame(&self) -> serde_json::Value {
        match self {
            UserFeedEvent::GroupActivity {
                group_id,
                latest_order,
            } => serde_json::json!({
                "type": GROUP_ACTIVITY_EVENT_TYPE,
                "group_id": group_id,
                "latest_order": latest_order,
            }),
            UserFeedEvent::ReceiptUpdated {
                group_id,
                member,
                delivered_upto,
                read_upto,
            } => serde_json::json!({
                "type": RECEIPT_UPDATED_EVENT_TYPE,
                "group_id": group_id,
                "member": member,
                "delivered_upto": delivered_upto,
                "read_upto": read_upto,
            }),
            UserFeedEvent::ReadStateUpdated {
                wallet,
                blob_version,
            } => serde_json::json!({
                "type": READ_STATE_UPDATED_EVENT_TYPE,
                "wallet": wallet,
                "blob_version": blob_version,
            }),
            UserFeedEvent::GroupDiscovered { group_id, reason, .. } => serde_json::json!({
                "type": GROUP_DISCOVERED_EVENT_TYPE,
                "group_id": group_id,
                "reason": reason,
            }),
            UserFeedEvent::GroupHidden { group_id, .. } => serde_json::json!({
                "type": GROUP_HIDDEN_EVENT_TYPE,
                "group_id": group_id,
            }),
            UserFeedEvent::PresenceUpdated {
                group_id,
                member,
                online,
            } => serde_json::json!({
                "type": PRESENCE_UPDATED_EVENT_TYPE,
                "group_id": group_id,
                "member": member,
                "online": online,
            }),
            UserFeedEvent::WorkflowItemCreated {
                item_id,
                item_type,
                status,
                ..
            } => serde_json::json!({
                "type": WORKFLOW_ITEM_CREATED_EVENT_TYPE,
                "item_id": item_id,
                "item_type": item_type,
                "status": status,
            }),
            UserFeedEvent::WorkflowItemUpdated {
                item_id,
                item_type,
                status,
                ..
            } => serde_json::json!({
                "type": WORKFLOW_ITEM_UPDATED_EVENT_TYPE,
                "item_id": item_id,
                "item_type": item_type,
                "status": status,
            }),
        }
    }
}

/// Ephemeral typing indicator (`typing.start` / `typing.stop`). Never
/// persisted — WS/NOTIFY broadcast only.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TypingEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub group_id: String,
    pub member: String,
    /// Unix seconds after which a `typing.start` should be discarded by
    /// clients if no `typing.stop` arrived. Absent on stop events.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

impl TypingEvent {
    pub fn start(group_id: String, member: String) -> Self {
        Self {
            event_type: TYPING_START_EVENT_TYPE.to_string(),
            group_id,
            member,
            expires_at: Some(chrono::Utc::now().timestamp() + TYPING_TTL_SECONDS),
        }
    }

    pub fn stop(group_id: String, member: String) -> Self {
        Self {
            event_type: TYPING_STOP_EVENT_TYPE.to_string(),
            group_id,
            member,
            expires_at: None,
        }
    }
}

/// Group-channel presence frame. Wallet-scoped: one online state per wallet,
/// fanned out to every group the wallet belongs to.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PresenceUpdatedEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub group_id: String,
    pub member: String,
    pub online: bool,
}

impl PresenceUpdatedEvent {
    pub fn new(group_id: String, member: String, online: bool) -> Self {
        Self {
            event_type: PRESENCE_UPDATED_EVENT_TYPE.to_string(),
            group_id,
            member,
            online,
        }
    }
}

/// Cross-instance NOTIFY signal for a wallet presence transition (no group —
/// each instance fans out via `MembershipStore::groups_for_member`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PresenceChangedSignal {
    #[serde(rename = "type")]
    pub event_type: String,
    pub member: String,
    pub online: bool,
}

impl PresenceChangedSignal {
    pub fn new(member: String, online: bool) -> Self {
        Self {
            event_type: PRESENCE_CHANGED_SIGNAL_TYPE.to_string(),
            member,
            online,
        }
    }
}

/// WebSocket wire frame (encrypted message payload — relayer never decrypts).
#[derive(Debug, Clone, Serialize)]
pub struct MessageWireEvent {
    #[serde(rename = "type")]
    pub event_type: &'static str,
    pub message: MessageResponse,
}

/// Events fanned out to local WebSocket connections. Each variant serializes
/// its own `type` discriminator (`message.created`, `message.deleted`,
/// `message.edited`, `typing.start`/`typing.stop`,
/// `presence.updated`).
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum RealtimeEvent {
    MessageCreated(MessageWireEvent),
    MessageDeleted(MessageWireEvent),
    MessageEdited(MessageWireEvent),
    Typing(TypingEvent),
    PresenceUpdated(PresenceUpdatedEvent),
    ReceiptUpdated(ReceiptUpdatedEvent),
    PublicMessage(Arc<PublicMessageWireEvent>),
}

fn is_quiet_system_wire(message: &MessageResponse) -> bool {
    message.kind == "system"
        && message
            .system
            .as_ref()
            .is_some_and(|s| matches!(s.system_type.as_str(), "member_joined" | "escrow_paid" | "escrow_claimed"))
}

/// Broadcast fan-out to local WebSocket connections: per-group channels for
/// conversation feeds plus one global channel for the wallet-scoped user feed
/// (filtered per connection in the user-feed handler).
#[derive(Clone)]
pub struct RealtimeHub {
    channels: Arc<RwLock<HashMap<String, broadcast::Sender<RealtimeEvent>>>>,
    user_feed: broadcast::Sender<UserFeedEvent>,
    group_buffer_size: usize,
    public_buffer_size: usize,
    public_activity: Arc<Mutex<HashMap<String, Instant>>>,
    /// Public groups, created on first subscriber and dropped once a publish finds none left.
    public_channels: Arc<RwLock<HashMap<String, Arc<PublicChannel>>>>,
}

/// Readers of one public group are split across [`PUBLIC_SHARDS`] broadcast channels, each fed
/// by its own task. One broadcast channel wakes every receiver from the sending thread, which
/// tops out around 5K readers at 50 msg/s; sharding spreads those wakeups across workers.
pub const PUBLIC_SHARDS: usize = 16;

struct PublicChannel {
    inputs: Vec<tokio::sync::mpsc::Sender<RealtimeEvent>>,
    outputs: Vec<broadcast::Sender<RealtimeEvent>>,
    next: std::sync::atomic::AtomicUsize,
}

impl PublicChannel {
    fn new(capacity: usize) -> Self {
        let mut inputs = Vec::with_capacity(PUBLIC_SHARDS);
        let mut outputs = Vec::with_capacity(PUBLIC_SHARDS);
        for _ in 0..PUBLIC_SHARDS {
            let (input, mut rx) = tokio::sync::mpsc::channel::<RealtimeEvent>(capacity);
            let output = broadcast::channel(capacity).0;
            let forward = output.clone();
            // Ends when the channel (and so `input`) is dropped.
            tokio::spawn(async move {
                while let Some(event) = rx.recv().await {
                    if forward.receiver_count() > 0 {
                        let _ = forward.send(event);
                    }
                }
            });
            inputs.push(input);
            outputs.push(output);
        }
        Self {
            inputs,
            outputs,
            next: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn subscribe(&self) -> broadcast::Receiver<RealtimeEvent> {
        let shard = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % PUBLIC_SHARDS;
        self.outputs[shard].subscribe()
    }

    fn receiver_count(&self) -> usize {
        self.outputs.iter().map(broadcast::Sender::receiver_count).sum()
    }
}

impl Default for RealtimeHub {
    fn default() -> Self {
        Self::new()
    }
}

impl RealtimeHub {
    pub fn new() -> Self {
        Self::with_buffer_sizes(256, 512, 4096)
    }

    pub fn from_config(config: &Config) -> Self {
        Self::with_buffer_sizes(
            config.realtime_group_buffer_size,
            config.realtime_user_feed_buffer_size,
            config.public_group_buffer_size,
        )
    }

    fn with_buffer_sizes(
        group_buffer_size: usize,
        user_feed_buffer_size: usize,
        public_buffer_size: usize,
    ) -> Self {
        Self {
            channels: Arc::new(RwLock::new(HashMap::new())),
            user_feed: broadcast::channel(user_feed_buffer_size.max(1)).0,
            group_buffer_size: group_buffer_size.max(1),
            public_buffer_size: public_buffer_size.max(1),
            public_activity: Arc::new(Mutex::new(HashMap::new())),
            public_channels: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    fn sender_for_group(&self, group_id: &str) -> broadcast::Sender<RealtimeEvent> {
        self.sender_with_capacity(group_id, self.group_buffer_size)
    }

    fn sender_with_capacity(&self, group_id: &str, capacity: usize) -> broadcast::Sender<RealtimeEvent> {
        let mut channels = self.channels.write().expect("realtime hub lock poisoned");
        channels
            .entry(group_id.to_string())
            .or_insert_with(|| broadcast::channel(capacity).0)
            .clone()
    }

    /// Subscribes to one shard of a public group's channel (larger public buffer).
    pub fn subscribe_public(&self, group_id: &str) -> broadcast::Receiver<RealtimeEvent> {
        // Create and subscribe under the write lock, so a concurrent publish that finds no
        // readers can't drop the channel in between.
        let mut channels = self
            .public_channels
            .write()
            .expect("realtime hub lock poisoned");
        channels
            .entry(group_id.to_string())
            .or_insert_with(|| Arc::new(PublicChannel::new(self.public_buffer_size)))
            .subscribe()
    }

    pub fn subscribe(&self, group_id: &str) -> broadcast::Receiver<RealtimeEvent> {
        self.sender_for_group(group_id).subscribe()
    }

    /// Subscribes to the global user feed. Connections filter events with
    /// [`UserFeedEvent::matches_wallet`].
    pub fn subscribe_user_feed(&self) -> broadcast::Receiver<UserFeedEvent> {
        self.user_feed.subscribe()
    }

    pub fn publish_wire(&self, group_id: &str, message: MessageResponse) {
        // Sidebar metadata for the user feed — covers both the inline publish
        // path and the Postgres LISTEN path (both flow through here).
        // `member_joined` is coalesced via BeginChatNotify (join-only debounce /
        // cancel on first human message) so create+joins+first send is one bump.
        if !is_quiet_system_wire(&message) {
            self.publish_user_event(UserFeedEvent::GroupActivity {
                group_id: group_id.to_string(),
                latest_order: message.order,
            });
        }

        let event = RealtimeEvent::MessageCreated(MessageWireEvent {
            event_type: MESSAGE_CREATED_EVENT_TYPE,
            message,
        });
        self.publish_event(group_id, event);
    }

    /// Sidebar tip bump without an open-thread message frame (deferred join notify).
    pub fn publish_group_activity(&self, group_id: &str, latest_order: i64) {
        self.publish_user_event(UserFeedEvent::GroupActivity {
            group_id: group_id.to_string(),
            latest_order,
        });
    }

    /// Open-thread tombstone fan-out. Does **not** bump sidebar `group.activity`
    /// or push — peers not in the thread learn on next open/refetch.
    pub fn publish_deleted_wire(&self, group_id: &str, message: MessageResponse) {
        let event = RealtimeEvent::MessageDeleted(MessageWireEvent {
            event_type: MESSAGE_DELETED_EVENT_TYPE,
            message,
        });
        self.publish_event(group_id, event);
    }

    /// Open-thread edit fan-out (new ciphertext). Does **not** bump sidebar
    /// `group.activity` — order is unchanged.
    pub fn publish_edited_wire(&self, group_id: &str, message: MessageResponse) {
        let event = RealtimeEvent::MessageEdited(MessageWireEvent {
            event_type: MESSAGE_EDITED_EVENT_TYPE,
            message,
        });
        self.publish_event(group_id, event);
    }

    pub fn publish_typing(&self, group_id: &str, event: TypingEvent) {
        self.publish_event(group_id, RealtimeEvent::Typing(event));
    }

    /// Group channel (open thread) + membership-filtered user feed (inbox avatars).
    pub fn publish_presence(&self, group_id: &str, event: PresenceUpdatedEvent) {
        self.publish_user_event(UserFeedEvent::PresenceUpdated {
            group_id: event.group_id.clone(),
            member: event.member.clone(),
            online: event.online,
        });
        self.publish_event(group_id, RealtimeEvent::PresenceUpdated(event));
    }

    /// Group channel + membership-filtered user feed (open thread + inbox ticks).
    pub fn publish_receipt(&self, group_id: &str, event: ReceiptUpdatedEvent) {
        self.publish_user_event(UserFeedEvent::ReceiptUpdated {
            group_id: event.group_id.clone(),
            member: event.member.clone(),
            delivered_upto: event.delivered_upto,
            read_upto: event.read_upto,
        });
        self.publish_event(group_id, RealtimeEvent::ReceiptUpdated(event));
    }

    /// Public-group message frame to open threads. New messages also bump `group.activity` for
    /// members' inboxes, at most once per [`PUBLIC_ACTIVITY_INTERVAL`] per group: a busy public
    /// group would otherwise bump every member's inbox on every message.
    pub fn publish_public_message(&self, group_id: &str, frame: PublicFrame, message: PublicMessageResponse) {
        let system = crate::models::public_group::PUBLIC_SYSTEM_KINDS.contains(&message.kind.as_str());
        if frame == PublicFrame::Created && !system && self.take_public_activity_slot(group_id) {
            self.publish_group_activity(group_id, message.order);
        }
        let event_type = frame.event_type();
        let channel = self
            .public_channels
            .read()
            .expect("realtime hub lock poisoned")
            .get(group_id)
            .cloned();
        let Some(channel) = channel else {
            return;
        };
        if channel.receiver_count() == 0 {
            let mut channels = self
                .public_channels
                .write()
                .expect("realtime hub lock poisoned");
            if channels.get(group_id).is_some_and(|c| c.receiver_count() == 0) {
                channels.remove(group_id);
            }
            return;
        }
        let mut frame = PublicMessageWireEvent {
            event_type,
            message,
            json: String::new(),
        };
        match serde_json::to_string(&frame) {
            Ok(json) => frame.json = json,
            Err(e) => {
                warn!("public frame serialize failed for group {group_id}: {e}");
                return;
            }
        }
        let event = RealtimeEvent::PublicMessage(Arc::new(frame));
        for input in &channel.inputs {
            if input.try_send(event.clone()).is_err() {
                warn!("public group {group_id}: shard queue full, frame dropped for its readers");
            }
        }
    }

    fn take_public_activity_slot(&self, group_id: &str) -> bool {
        let now = Instant::now();
        let mut last = self.public_activity.lock().expect("public activity lock poisoned");
        if last.len() > 16_384 {
            last.retain(|_, t| now.duration_since(*t) < PUBLIC_ACTIVITY_INTERVAL);
        }
        match last.get(group_id) {
            Some(t) if now.duration_since(*t) < PUBLIC_ACTIVITY_INTERVAL => false,
            _ => {
                last.insert(group_id.to_string(), now);
                true
            }
        }
    }

    /// Live public-group readers on this instance.
    pub fn subscriber_count(&self, group_id: &str) -> usize {
        self.public_channels
            .read()
            .expect("realtime hub lock poisoned")
            .get(group_id)
            .map_or(0, |c| c.receiver_count())
    }

    pub fn publish_user_event(&self, event: UserFeedEvent) {
        if self.user_feed.receiver_count() == 0 {
            return;
        }
        if let Err(e) = self.user_feed.send(event) {
            warn!("user feed publish failed: {}", e);
        }
    }

    fn publish_event(&self, group_id: &str, event: RealtimeEvent) {
        let tx = self.sender_for_group(group_id);
        if tx.receiver_count() == 0 {
            return;
        }
        if let Err(e) = tx.send(event) {
            warn!("realtime publish failed for group {}: {}", group_id, e);
        }
    }

    pub async fn load_and_publish(
        hub: &RealtimeHub,
        storage: &Arc<dyn StorageAdapter>,
        event: MessageCreatedEvent,
    ) -> StorageResult<()> {
        let message = storage.get_message(event.message_id).await?;
        let wire: MessageResponse = message.into();
        hub.publish_wire(&event.group_id, wire);
        Ok(())
    }

    pub async fn load_and_publish_deleted(
        hub: &RealtimeHub,
        storage: &Arc<dyn StorageAdapter>,
        event: MessageDeletedEvent,
    ) -> StorageResult<()> {
        let message = storage.get_message(event.message_id).await?;
        let wire: MessageResponse = message.into();
        hub.publish_deleted_wire(&event.group_id, wire);
        Ok(())
    }

    pub async fn load_and_publish_edited(
        hub: &RealtimeHub,
        storage: &Arc<dyn StorageAdapter>,
        event: MessageEditedEvent,
    ) -> StorageResult<()> {
        let message = storage.get_message(event.message_id).await?;
        let wire: MessageResponse = message.into();
        hub.publish_edited_wire(&event.group_id, wire);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Message;

    fn sample_message(group_id: &str, _order: i64) -> Message {
        Message::new(
            group_id.to_string(),
            "0xsender".to_string(),
            vec![0xde, 0xad, 0xbe, 0xef],
            vec![0u8; 12],
            0,
            vec![],
            vec![0u8; 64],
            vec![0u8; 33],
        )
    }

    #[tokio::test]
    async fn publish_wire_delivers_to_subscriber() {
        let hub = RealtimeHub::new();
        let mut rx = hub.subscribe("group-1");

        let msg = sample_message("group-1", 1);
        let wire: MessageResponse = msg.into();
        hub.publish_wire("group-1", wire);

        let event = rx.recv().await.expect("event");
        let RealtimeEvent::MessageCreated(wire) = event else {
            panic!("expected message.created event");
        };
        assert_eq!(wire.event_type, MESSAGE_CREATED_EVENT_TYPE);
        assert_eq!(wire.message.group_id, "group-1");
        assert_eq!(wire.message.encrypted_text, "deadbeef");
    }

    #[tokio::test]
    async fn load_and_publish_fetches_encrypted_row() {
        let storage: Arc<dyn StorageAdapter> = Arc::new(crate::storage::InMemoryStorage::new());
        let hub = RealtimeHub::new();
        let mut rx = hub.subscribe("group-1");

        let created = storage
            .create_message(sample_message("group-1", 0))
            .await
            .unwrap();

        let event = MessageCreatedEvent::new(
            "group-1".to_string(),
            created.id,
            created.order.unwrap_or(1),
            created.sender_wallet_addr.clone(),
        );

        RealtimeHub::load_and_publish(&hub, &storage, event)
            .await
            .expect("load");

        let event = rx.recv().await.expect("wire");
        let RealtimeEvent::MessageCreated(wire) = event else {
            panic!("expected message.created event");
        };
        assert_eq!(wire.message.message_id, created.id);
        assert_eq!(wire.message.encrypted_text, "deadbeef");
    }

    #[tokio::test]
    async fn publish_wire_emits_group_activity_on_user_feed() {
        let hub = RealtimeHub::new();
        let mut feed_rx = hub.subscribe_user_feed();

        let msg = sample_message("group-1", 1);
        let mut wire: MessageResponse = msg.into();
        wire.order = 7;
        hub.publish_wire("group-1", wire);

        let event = feed_rx.recv().await.expect("user feed event");
        assert_eq!(
            event,
            UserFeedEvent::GroupActivity {
                group_id: "group-1".to_string(),
                latest_order: 7,
            }
        );
    }

    #[tokio::test]
    async fn publish_wire_skips_group_activity_for_member_joined() {
        use crate::models::SystemType;
        use chrono::Utc;

        let hub = RealtimeHub::new();
        let mut rx = hub.subscribe("group-1");
        let mut feed_rx = hub.subscribe_user_feed();

        let msg = Message::new_system(
            "group-1".into(),
            "0xpeer".into(),
            SystemType::MemberJoined,
            None,
            "tx:0:member_joined".into(),
            Utc::now(),
        );
        let mut wire: MessageResponse = msg.into();
        wire.order = 2;
        hub.publish_wire("group-1", wire);

        let event = rx.recv().await.expect("group frame");
        assert!(matches!(event, RealtimeEvent::MessageCreated(_)));
        assert!(feed_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn publish_deleted_wire_delivers_without_group_activity() {
        let hub = RealtimeHub::new();
        let mut rx = hub.subscribe("group-1");
        let mut feed_rx = hub.subscribe_user_feed();

        let msg = sample_message("group-1", 1);
        let mut wire: MessageResponse = msg.into();
        wire.is_deleted = true;
        wire.order = 3;
        hub.publish_deleted_wire("group-1", wire);

        let event = rx.recv().await.expect("event");
        let RealtimeEvent::MessageDeleted(wire) = event else {
            panic!("expected message.deleted event");
        };
        assert_eq!(wire.event_type, MESSAGE_DELETED_EVENT_TYPE);
        assert!(wire.message.is_deleted);

        // Tombstones must not bump sidebar tip activity.
        assert!(feed_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn publish_edited_wire_delivers_without_group_activity() {
        let hub = RealtimeHub::new();
        let mut rx = hub.subscribe("group-1");
        let mut feed_rx = hub.subscribe_user_feed();

        let msg = sample_message("group-1", 1);
        let mut wire: MessageResponse = msg.into();
        wire.is_edited = true;
        wire.order = 3;
        hub.publish_edited_wire("group-1", wire);

        let event = rx.recv().await.expect("event");
        let RealtimeEvent::MessageEdited(wire) = event else {
            panic!("expected message.edited event");
        };
        assert_eq!(wire.event_type, MESSAGE_EDITED_EVENT_TYPE);
        assert!(wire.message.is_edited);

        // Edits keep the same order — must not bump sidebar tip activity.
        assert!(feed_rx.try_recv().is_err());
    }

    #[test]
    fn user_feed_event_wallet_filtering() {
        let store = crate::auth::InMemoryMembershipStore::new();
        store.add_member(
            "group-1",
            "0xalice",
            vec![crate::auth::MessagingPermission::MessagingReader],
        );

        let activity = UserFeedEvent::GroupActivity {
            group_id: "group-1".to_string(),
            latest_order: 3,
        };
        assert!(activity.matches_wallet("0xalice", &store));
        assert!(!activity.matches_wallet("0xbob", &store));

        let receipt = UserFeedEvent::ReceiptUpdated {
            group_id: "group-1".to_string(),
            member: "0xbob".to_string(),
            delivered_upto: 2,
            read_upto: 1,
        };
        assert!(receipt.matches_wallet("0xAlice", &store));
        assert!(!receipt.matches_wallet("0xbob", &store));

        // Wallet-targeted events use exact match — membership is irrelevant.
        let discovered = UserFeedEvent::GroupDiscovered {
            wallet: "0xbob".to_string(),
            group_id: "group-9".to_string(),
            reason: DiscoveryReason::Invited,
        };
        assert!(discovered.matches_wallet("0xbob", &store));
        assert!(!discovered.matches_wallet("0xalice", &store));

        let hidden = UserFeedEvent::GroupHidden {
            wallet: "0xbob".to_string(),
            group_id: "group-9".to_string(),
        };
        assert!(hidden.matches_wallet("0xbob", &store));
        assert!(!hidden.matches_wallet("0xalice", &store));

        let read_state = UserFeedEvent::ReadStateUpdated {
            wallet: "0xalice".to_string(),
            blob_version: 4,
        };
        assert!(read_state.matches_wallet("0xalice", &store));
        assert!(!read_state.matches_wallet("0xbob", &store));
    }

    #[test]
    fn discovery_wire_frames_strip_target_wallet() {
        let discovered = UserFeedEvent::GroupDiscovered {
            wallet: "0xbob".to_string(),
            group_id: "group-9".to_string(),
            reason: DiscoveryReason::Created,
        };
        let frame = discovered.wire_frame();
        assert_eq!(frame["type"], "group.discovered");
        assert_eq!(frame["group_id"], "group-9");
        assert_eq!(frame["reason"], "created");
        assert!(frame.get("wallet").is_none(), "wallet must be stripped");
        assert!(frame.get("member").is_none());

        let hidden = UserFeedEvent::GroupHidden {
            wallet: "0xbob".to_string(),
            group_id: "group-9".to_string(),
        };
        let frame = hidden.wire_frame();
        assert_eq!(frame["type"], "group.hidden");
        assert_eq!(frame["group_id"], "group-9");
        assert!(frame.get("wallet").is_none(), "wallet must be stripped");

        let activity = UserFeedEvent::GroupActivity {
            group_id: "group-1".to_string(),
            latest_order: 12,
        };
        let frame = activity.wire_frame();
        assert_eq!(frame["type"], "group.activity");
        assert_eq!(frame["latest_order"], 12);
    }

    #[tokio::test]
    async fn publish_typing_start_and_stop_deliver_on_group_channel() {
        let hub = RealtimeHub::new();
        let mut rx = hub.subscribe("group-1");

        hub.publish_typing(
            "group-1",
            TypingEvent::start("group-1".to_string(), "0xalice".to_string()),
        );
        hub.publish_typing(
            "group-1",
            TypingEvent::stop("group-1".to_string(), "0xalice".to_string()),
        );

        let RealtimeEvent::Typing(start) = rx.recv().await.expect("start") else {
            panic!("expected typing event");
        };
        assert_eq!(start.event_type, TYPING_START_EVENT_TYPE);
        assert!(start.expires_at.is_some(), "start carries a TTL");
        let json = serde_json::to_string(&RealtimeEvent::Typing(start)).unwrap();
        assert!(json.contains(r#""type":"typing.start""#));

        let RealtimeEvent::Typing(stop) = rx.recv().await.expect("stop") else {
            panic!("expected typing event");
        };
        assert_eq!(stop.event_type, TYPING_STOP_EVENT_TYPE);
        assert!(stop.expires_at.is_none(), "stop has no TTL");
        let json = serde_json::to_string(&RealtimeEvent::Typing(stop)).unwrap();
        assert!(json.contains(r#""type":"typing.stop""#));
        assert!(!json.contains("expires_at"));
    }

    #[tokio::test]
    async fn publish_presence_delivers_on_group_channel() {
        let hub = RealtimeHub::new();
        let mut rx = hub.subscribe("group-1");
        let mut feed_rx = hub.subscribe_user_feed();

        hub.publish_presence(
            "group-1",
            PresenceUpdatedEvent::new("group-1".to_string(), "0xalice".to_string(), true),
        );

        let RealtimeEvent::PresenceUpdated(event) = rx.recv().await.expect("presence") else {
            panic!("expected presence event");
        };
        assert_eq!(event.event_type, PRESENCE_UPDATED_EVENT_TYPE);
        assert_eq!(event.member, "0xalice");
        assert!(event.online);
        let json = serde_json::to_string(&RealtimeEvent::PresenceUpdated(event)).unwrap();
        assert!(json.contains(r#""type":"presence.updated""#));

        let feed_event = feed_rx.recv().await.expect("user feed presence");
        assert_eq!(
            feed_event.wire_frame(),
            serde_json::json!({
                "type": "presence.updated",
                "group_id": "group-1",
                "member": "0xalice",
                "online": true,
            })
        );
    }

    #[test]
    fn user_feed_presence_goes_to_co_members_only() {
        let store = crate::auth::InMemoryMembershipStore::new();
        for wallet in ["0xalice", "0xbob"] {
            store.add_member(
                "group-1",
                wallet,
                vec![crate::auth::MessagingPermission::MessagingReader],
            );
        }
        let presence = UserFeedEvent::PresenceUpdated {
            group_id: "group-1".to_string(),
            member: "0xalice".to_string(),
            online: true,
        };
        assert!(presence.matches_wallet("0xbob", &store));
        assert!(!presence.matches_wallet("0xAlice", &store), "no echo to self");
        assert!(!presence.matches_wallet("0xcarol", &store), "non-members never see it");
    }
}
