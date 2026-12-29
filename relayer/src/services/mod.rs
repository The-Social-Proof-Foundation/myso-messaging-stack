//! Background services for the relayer.
//! This module contains services that run alongside the HTTP server:
//! - `event_parser`: Parses MySo blockchain events into domain types
//! - `membership_sync`: Subscribes to MySo checkpoints and syncs membership cache
//! - `file_storage_sync`: Re-exports [`crate::archive::ArchiveSyncService`]

pub mod account_age;
pub mod agent_group_detector;
pub mod agent_owner;
pub mod geoip;
pub mod mls_store;
pub mod attribution_verify;
pub mod begin_chat_notify;
pub mod block_check;
pub mod dm_pair;
pub mod event_parser;
pub mod membership_sync;
pub mod message_gate;
pub mod messaging_config;
pub mod file_storage_sync;
pub mod presence_sync;
pub mod public_groups;
pub mod public_limits;
pub mod public_moderation;
pub mod public_online;
pub mod public_push;
pub mod notification_push_store;
pub mod paid_push;
pub mod push;
pub mod realtime;
pub mod share_webhook;
pub mod system_objects;
pub mod transfer_confirmation;
pub mod workflow_expiry;

pub use attribution_verify::AttributionVerifyService;
pub use begin_chat_notify::BeginChatNotify;
pub use block_check::BlockCheckService;
pub use membership_sync::MembershipSyncService;
pub use message_gate::MessageGateService;
pub use messaging_config::{
    bootstrap_messaging_config_cache, fallback_messaging_config_cache, MessagingConfigCache,
    MessagingConfigSnapshot,
};
pub use crate::archive::{ArchiveSyncService, FileStorageSyncService};
pub use presence_sync::PresenceRegistry;
pub use push::PushService;
pub use realtime::{PgListenerService, RealtimeHub};
pub use share_webhook::ShareWebhookNotifier;
