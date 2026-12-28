//! A service that subscribes to MySo checkpoints and syncs membership cache.
//!
//! This service:
//! - Connects to a MySo fullnode via gRPC
//! - Subscribes to the checkpoint stream using SubscriptionService
//! - Filters events from the Groups SDK package
//! - Parses events and updates the MembershipCache
//! - Runs in a loop automatically reconnecting on errors

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use myso_rpc::field::{FieldMask, FieldMaskUtil};
use myso_rpc::proto::myso::rpc::v2::get_checkpoint_request::CheckpointId;
use myso_rpc::proto::myso::rpc::v2::ledger_service_client::LedgerServiceClient;
use myso_rpc::proto::myso::rpc::v2::subscription_service_client::SubscriptionServiceClient;
use myso_rpc::proto::myso::rpc::v2::{GetCheckpointRequest, SubscribeCheckpointsRequest};
use tokio_stream::StreamExt;
use tracing::{debug, error, info, warn};

use crate::auth::MembershipStore;
use crate::config::Config;
use crate::handlers::messages::response::MessageResponse;
use crate::models::workflow_item::{
    approval_idempotency_key, memory_access_idempotency_key, org_invitation_idempotency_key,
    WorkflowItemIngest, WorkflowTransitionPatch, ITEM_TYPE_ORG_INVITATION, STATUS_ACTIONED,
    STATUS_DISMISSED, STATUS_EXPIRED,
};
use crate::models::{Message, PaidEscrowRecord, SystemMetadataV1, SystemType};
use crate::storage::{AgentGroupStore, StorageAdapter, StorageError, WorkflowStore};

use super::agent_group_detector::{
    agent_group_from_created_event, detect_agent_groups_in_transaction,
};
use super::begin_chat_notify::BeginChatNotify;
use super::event_parser::{
    parse_agent_detection_event, parse_agent_group_created_event, parse_ai_credit_approval_event,
    parse_escrow_claimed_event,
    parse_follow_changed_event, parse_messaging_config_updated_event, parse_myso_event,
    parse_org_invitation_chain_event, parse_org_memory_permission_chain_event,
    parse_paid_message_sent_event, parse_paid_policy_updated_event, parse_public_group_event,
    AgentDetectionEvent, AiCreditApprovalEvent, GroupsEvent, OrgInvitationChainEvent,
    OrgMemoryPermissionChainEvent, PublicGroupChainEvent,
};
use super::message_gate::MessageGateService;
use super::messaging_config::{MessagingConfigCache, MessagingConfigSnapshot};
use super::public_groups::PublicGroupRegistry;
use super::push::PushService;
use super::realtime::{
    notify_user_feed_event, DiscoveryReason, PublicFrame, RealtimeHub, UserFeedEvent,
};
use super::system_objects::{is_system_object, system_object_addresses};

use crate::models::workflow_item::WorkflowItem;

/// Fields read from every checkpoint, streamed or replayed.
///
/// `parse_myso_event` drops an event that has no `event_type` or BCS `contents`.
/// A leaf `transactions.events` does not name those fields, so a checkpoint can
/// arrive and still produce no membership update.
///
/// `sequence_number` is required: without it a tip read reports checkpoint 0, the
/// startup catch-up replays nothing, and the first live checkpoint looks like a
/// multi-million-checkpoint gap.
const CHECKPOINT_READ_MASK: &str = "\
sequence_number,\
summary.timestamp,\
transactions.events.events.event_type,\
transactions.events.events.contents,\
transactions.digest,\
transactions.transaction.sender";

/// How long a live subscription may apply nothing before we poll the tip.
const STREAM_IDLE: Duration = Duration::from_secs(15);

/// Minimum checkpoints replayed on a cold start (no saved cursor). The in-memory
/// store forgets everyone on restart and the live stream only delivers from the
/// moment it connects, so a cold start replays the full backfill window
/// (`MEMBERSHIP_BACKFILL_MAX_CHECKPOINTS`), never less than this.
const STARTUP_BACKFILL_CHECKPOINTS: u64 = 2_000;

/// Most missed checkpoints replayed after a gap. A gap beyond this skips ahead
/// rather than replaying for hours, and says so loudly.
const DEFAULT_BACKFILL_MAX_CHECKPOINTS: u64 = 500_000;

/// Upper bound on one unary ledger read. Without it a single stalled
/// `get_checkpoint` freezes membership sync forever (the idle watchdog lives
/// in the same task), and every new group reads as "not a member".
const LEDGER_CALL_TIMEOUT: Duration = Duration::from_secs(20);

/// Checkpoint fetches kept in flight during replay. Results are still applied
/// strictly in order; this only overlaps the network round-trips.
const REPLAY_CONCURRENCY: usize = 32;

type Ledger = LedgerServiceClient<tonic::transport::Channel>;

/// `MEMBERSHIP_BACKFILL_MAX_CHECKPOINTS`; `0` turns replay off.
fn backfill_limit(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_BACKFILL_MAX_CHECKPOINTS)
}

/// Checkpoints to replay before processing a streamed one: `[start, end)`.
///
/// The live subscription only delivers checkpoints from the moment it connects,
/// so anything produced while the relayer was down, restarting or reconnecting
/// is never delivered, and a group created in that window stays unreadable
/// ("not a member") until someone replays it. `last` is the last checkpoint
/// processed and `streamed` is the one that just arrived.
///
/// Returns `None` when nothing is missing or replay is off; otherwise the range
/// and whether it was truncated to `limit` (the oldest checkpoints are dropped).
fn backfill_range(last: u64, streamed: u64, limit: u64) -> Option<(u64, u64, bool)> {
    if limit == 0 || streamed <= last.saturating_add(1) {
        return None;
    }
    let first_missing = last + 1;
    let missed = streamed - first_missing;
    if missed > limit {
        Some((streamed - limit, streamed, true))
    } else {
        Some((first_missing, streamed, false))
    }
}

fn env_flag(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes")
    )
}

/// Checkpoint sequence numbers of every event matching `event_type` (a module or full
/// type filter), paged from the indexer GraphQL.
async fn fetch_event_checkpoints(
    graphql_url: &str,
    event_type: &str,
) -> Result<Vec<u64>, Box<dyn std::error::Error + Send + Sync>> {
    const QUERY: &str = "query($t: String!, $a: String) { events(first: 50, after: $a, filter: { type: $t }) { pageInfo { hasNextPage endCursor } nodes { transaction { effects { checkpoint { sequenceNumber } } } } } }";
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;
    let mut after: Option<String> = None;
    let mut out = Vec::new();
    loop {
        let body = serde_json::json!({ "query": QUERY, "variables": { "t": event_type, "a": after } });
        let response: serde_json::Value = client
            .post(graphql_url)
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if let Some(errors) = response.get("errors") {
            return Err(format!("GraphQL events({event_type}): {errors}").into());
        }
        let events = &response["data"]["events"];
        for node in events["nodes"].as_array().into_iter().flatten() {
            let seq = &node["transaction"]["effects"]["checkpoint"]["sequenceNumber"];
            if let Some(seq) = seq.as_u64().or_else(|| seq.as_str().and_then(|s| s.parse().ok())) {
                out.push(seq);
            }
        }
        if events["pageInfo"]["hasNextPage"].as_bool() != Some(true) {
            break;
        }
        after = events["pageInfo"]["endCursor"].as_str().map(str::to_string);
        if after.is_none() {
            break;
        }
    }
    Ok(out)
}

/// One event from the indexer GraphQL, shaped for `parse_myso_event` / `apply_event`.
struct IndexedEvent {
    event: myso_rpc::proto::myso::rpc::v2::Event,
    tx_digest: String,
    /// Index within its transaction (system message idempotency keys depend on it).
    event_index: usize,
    tx_sender: String,
    timestamp: chrono::DateTime<Utc>,
}

/// Every event matching `event_type`, in chain order, with its Move value BCS.
async fn fetch_indexed_events(
    graphql_url: &str,
    event_type: &str,
) -> Result<Vec<IndexedEvent>, Box<dyn std::error::Error + Send + Sync>> {
    use base64::Engine as _;
    const QUERY: &str = "query($t: String!, $a: String) { events(first: 50, after: $a, filter: { type: $t }) { pageInfo { hasNextPage endCursor } nodes { sequenceNumber timestamp contents { type { repr } bcs } transaction { digest sender { address } } } } }";
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;
    let mut after: Option<String> = None;
    let mut out = Vec::new();
    loop {
        let body = serde_json::json!({ "query": QUERY, "variables": { "t": event_type, "a": after } });
        let response: serde_json::Value = client
            .post(graphql_url)
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if let Some(errors) = response.get("errors") {
            return Err(format!("GraphQL events({event_type}): {errors}").into());
        }
        let events = &response["data"]["events"];
        for node in events["nodes"].as_array().into_iter().flatten() {
            let (Some(type_repr), Some(bcs_b64), Some(digest)) = (
                node["contents"]["type"]["repr"].as_str(),
                node["contents"]["bcs"].as_str(),
                node["transaction"]["digest"].as_str(),
            ) else {
                return Err(format!("GraphQL events({event_type}): node missing type/bcs/digest").into());
            };
            let bcs = base64::engine::general_purpose::STANDARD.decode(bcs_b64)?;
            let event_index = node["sequenceNumber"]
                .as_u64()
                .or_else(|| node["sequenceNumber"].as_str().and_then(|s| s.parse().ok()))
                .ok_or("GraphQL event missing sequenceNumber")? as usize;
            let timestamp = node["timestamp"]
                .as_str()
                .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
                .map(|ts| ts.with_timezone(&Utc))
                .unwrap_or_else(Utc::now);
            let mut event = myso_rpc::proto::myso::rpc::v2::Event::default();
            event.event_type = Some(type_repr.to_string());
            let mut contents = myso_rpc::proto::myso::rpc::v2::Bcs::default();
            contents.value = Some(bytes::Bytes::from(bcs));
            event.contents = Some(contents);
            out.push(IndexedEvent {
                event,
                tx_digest: digest.to_string(),
                event_index,
                tx_sender: node["transaction"]["sender"]["address"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                timestamp,
            });
        }
        if events["pageInfo"]["hasNextPage"].as_bool() != Some(true) {
            break;
        }
        after = events["pageInfo"]["endCursor"].as_str().map(str::to_string);
        if after.is_none() {
            break;
        }
    }
    Ok(out)
}

/// A regenesis restarts sequence numbers near zero. A checkpoint a little behind the
/// cursor is the live stream delivering its backlog after an idle poll or replay
/// already advanced past it, and must not wipe membership.
fn is_regenesis_rewind(last: u64, cursor: u64) -> bool {
    cursor < last / 2
}

fn groups_event_group_id(event: &GroupsEvent) -> &str {
    match event {
        GroupsEvent::MemberAdded { group_id, .. }
        | GroupsEvent::MemberRemoved { group_id, .. }
        | GroupsEvent::PermissionsGranted { group_id, .. }
        | GroupsEvent::PermissionsRevoked { group_id, .. } => group_id,
    }
}

pub struct MembershipSyncService {
    myso_rpc_url: String,
    groups_package_id: String,
    messaging_package_id: String,
    social_package_id: String,
    membership_store: Arc<dyn MembershipStore>,
    agent_group_store: Arc<dyn AgentGroupStore>,
    workflow_store: Arc<dyn WorkflowStore>,
    workflow_enabled: bool,
    /// Paid DM escrow index (PaidMessageSent events) lives in message storage.
    storage: Arc<dyn StorageAdapter>,
    /// Shared with HTTP handlers — checkpoint events refresh its follow/policy caches.
    message_gate: MessageGateService,
    /// Hot-reloadable on-chain MessagingConfig singleton.
    messaging_config: MessagingConfigCache,
    /// User-feed publisher: local on in-memory storage, NOTIFY-only on Postgres.
    realtime_hub: Arc<RealtimeHub>,
    /// Push service — used to notify offline recipients on chain-driven transitions.
    push_service: PushService,
    /// Derived GroupLeaver / GroupManager addresses (empty if namespace unset).
    system_object_addrs: HashSet<String>,
    /// When true and storage is in-memory, publish message.created locally.
    inline_realtime_publish: bool,
    /// Debounced join notify shared with HTTP create_message cancel path.
    begin_chat_notify: BeginChatNotify,
    /// Public-group mirror; public groups skip join/leave system messages and invite notify.
    public_groups: Arc<PublicGroupRegistry>,
    last_cursor: Option<u64>,
    /// `MEMBERSHIP_REBUILD_FROM_EVENTS`: on the next connect, replay only the checkpoints
    /// that carry group membership events (found via GraphQL) instead of the whole chain.
    rebuild_from_events: bool,
    /// `MYSO_GRAPHQL_URL`, used to find those checkpoints.
    graphql_url: Option<String>,
}

impl MembershipSyncService {
    pub fn new(
        config: &Config,
        membership_store: Arc<dyn MembershipStore>,
        agent_group_store: Arc<dyn AgentGroupStore>,
        workflow_store: Arc<dyn WorkflowStore>,
        workflow_enabled: bool,
        storage: Arc<dyn StorageAdapter>,
        message_gate: MessageGateService,
        messaging_config: MessagingConfigCache,
        realtime_hub: Arc<RealtimeHub>,
        push_service: PushService,
        begin_chat_notify: BeginChatNotify,
        public_groups: Arc<PublicGroupRegistry>,
    ) -> Self {
        let last_cursor = membership_store.get_last_checkpoint_cursor();
        info!(
            "MembershipSyncService init: last_cursor={:?}, groups_package_id={}, messaging_package_id={}, social_package_id={}, myso_rpc_url={}",
            last_cursor,
            config.groups_package_id,
            config.messaging_package_id,
            config.social_package_id,
            config.myso_rpc_url,
        );
        let system_object_addrs = system_object_addresses(config.messaging_namespace_id.as_deref());
        if system_object_addrs.is_empty() {
            warn!(
                "MESSAGING_NAMESPACE_ID unset/invalid — system actor membership events may emit join messages"
            );
        }
        Self {
            myso_rpc_url: config.myso_rpc_url.clone(),
            groups_package_id: config.groups_package_id.clone(),
            messaging_package_id: config.messaging_package_id.clone(),
            social_package_id: config.social_package_id.clone(),
            membership_store,
            agent_group_store,
            workflow_store,
            workflow_enabled,
            storage,
            message_gate,
            messaging_config,
            realtime_hub,
            push_service,
            system_object_addrs,
            // Postgres uses pg_notify from create_message; memory needs inline publish.
            inline_realtime_publish: !matches!(
                config.storage_type,
                crate::storage::StorageType::Postgres(_)
            ),
            begin_chat_notify,
            public_groups,
            last_cursor,
            rebuild_from_events: env_flag(std::env::var("MEMBERSHIP_REBUILD_FROM_EVENTS").ok().as_deref()),
            graphql_url: std::env::var("MYSO_GRAPHQL_URL")
                .ok()
                .map(|url| url.trim().to_string())
                .filter(|url| !url.is_empty()),
        }
    }

    /// Notify the item's recipient about a chain-driven transition. Offline
    /// clients (accept/decline/approve happening in a different tab, on chain,
    /// or via a signer) would otherwise miss the update until they re-poll.
    async fn push_workflow_transition(&self, item: &WorkflowItem) {
        self.push_service
            .notify_workflow_item(
                &self.storage,
                &item.recipient_address,
                &item.item_type,
                &item.id.to_string(),
            )
            .await;
    }

    async fn publish_user_feed(&self, event: UserFeedEvent) {
        if let Some(pool) = self.storage.postgres_pool() {
            if let Err(e) = notify_user_feed_event(pool, &event).await {
                warn!("NOTIFY user feed event failed: {e}");
            }
        } else {
            self.realtime_hub.publish_user_event(event);
        }
    }

    async fn apply_workflow_chain_event(&self, event: AiCreditApprovalEvent) {
        if !self.workflow_enabled {
            return;
        }
        let idempotency_key = approval_idempotency_key(event.balance_id(), event.agent_object_id());
        let patch = WorkflowTransitionPatch {
            payload_patch: Some(event.workflow_payload_patch()),
            organization_id: event.organization_id().map(str::to_string),
        };
        let (new_status, actioned_by) = match &event {
            AiCreditApprovalEvent::SpendApproved { .. }
            | AiCreditApprovalEvent::SpendApprovalConsumed { .. } => {
                (STATUS_ACTIONED, Some(event.actor_address().to_string()))
            }
            AiCreditApprovalEvent::SpendApprovalRevoked { .. } => {
                (STATUS_EXPIRED, Some(event.actor_address().to_string()))
            }
        };
        match self
            .workflow_store
            .transition_by_idempotency(&idempotency_key, new_status, actioned_by.as_deref(), patch)
            .await
        {
            Ok(Some(item)) => {
                info!(
                    balance_id = event.balance_id(),
                    agent_object_id = event.agent_object_id(),
                    approval_nonce = event.approval_nonce(),
                    timestamp_ms = event.timestamp_ms(),
                    workflow_item_id = %item.id,
                    new_status,
                    "Workflow item transitioned via chain event"
                );
                self.push_workflow_transition(&item).await;
            }
            Ok(None) => {}
            Err(e) => warn!("Failed to transition workflow item {idempotency_key}: {e}"),
        }
    }

    async fn apply_org_invitation_chain_event(&self, event: OrgInvitationChainEvent) {
        if !self.workflow_enabled {
            return;
        }
        let idempotency_key =
            org_invitation_idempotency_key(event.organization_id(), event.invitee());

        if let OrgInvitationChainEvent::Created { .. } = &event {
            // Chain-created invitations produce a workflow inbox item for the invitee.
            // Ingest is idempotent (upsert on idempotency_key) so replayed events are safe.
            let ingest = WorkflowItemIngest {
                idempotency_key: idempotency_key.clone(),
                recipient_address: event.invitee().to_string(),
                item_type: ITEM_TYPE_ORG_INVITATION.to_string(),
                title: "Organization invitation".to_string(),
                body: Some(format!(
                    "You've been invited to join organization {}",
                    event.organization_id()
                )),
                payload: event.workflow_payload_patch(),
                organization_id: Some(event.organization_id().to_string()),
                account_id: Some(event.account_id().to_string()),
                source_service: "membership_sync".to_string(),
                action_deadline_ms: match &event {
                    OrgInvitationChainEvent::Created { expires_at_ms, .. } => {
                        expires_at_ms.map(|v| v as i64)
                    }
                    _ => None,
                },
                conversation_ref: None,
            };
            match self.workflow_store.upsert_ingest(&ingest).await {
                Ok(item) => {
                    info!(
                        organization_id = event.organization_id(),
                        invitee = event.invitee(),
                        workflow_item_id = %item.id,
                        "Org invitation workflow item created from chain event"
                    );
                    self.push_workflow_transition(&item).await;
                }
                Err(e) => {
                    warn!("Failed to ingest org invitation workflow item {idempotency_key}: {e}")
                }
            }
            return;
        }

        let patch = WorkflowTransitionPatch {
            payload_patch: Some(event.workflow_payload_patch()),
            organization_id: Some(event.organization_id().to_string()),
        };
        let (new_status, actioned_by) = match &event {
            OrgInvitationChainEvent::Accepted { .. } => {
                (STATUS_ACTIONED, Some(event.actor_address().to_string()))
            }
            OrgInvitationChainEvent::Declined { .. } => {
                (STATUS_DISMISSED, Some(event.actor_address().to_string()))
            }
            OrgInvitationChainEvent::Created { .. } => unreachable!("handled above"),
        };
        match self
            .workflow_store
            .transition_by_idempotency(&idempotency_key, new_status, actioned_by.as_deref(), patch)
            .await
        {
            Ok(Some(item)) => {
                info!(
                    organization_id = event.organization_id(),
                    invitee = event.invitee(),
                    timestamp_ms = event.timestamp_ms(),
                    workflow_item_id = %item.id,
                    new_status,
                    "Org invitation workflow item transitioned via chain event"
                );
                self.push_workflow_transition(&item).await;
            }
            Ok(None) => {}
            Err(e) => {
                warn!("Failed to transition org invitation workflow item {idempotency_key}: {e}")
            }
        }
    }

    /// Chain sync for `OrgMemoryPermissionGranted` / `OrgMemoryPermissionRevoked`.
    ///
    /// Closes matching `memory_access_request` items when an admin grants (or
    /// revokes) the requested permission bit. The producer's idempotency key is
    /// `memory_access:{org}:{member}:{mask}`, so we transition every open item
    /// that overlaps the chain event's mask.
    async fn apply_org_memory_permission_chain_event(&self, event: OrgMemoryPermissionChainEvent) {
        if !self.workflow_enabled {
            return;
        }

        let organization_id = event.organization_id().to_string();
        let member = event.member().to_string();
        let mask = event.permissions_mask();
        let actor = event.actor_address().to_string();

        // permissions_mask is a bitset — transition items whose idempotency mask
        // is fully covered by this event's mask.
        for bit_index in 0..64 {
            let bit = 1u64 << bit_index;
            if mask & bit == 0 {
                continue;
            }
            let idempotency_key =
                memory_access_idempotency_key(&organization_id, &member, bit as i64);
            let new_status = match &event {
                OrgMemoryPermissionChainEvent::Granted { .. } => STATUS_ACTIONED,
                OrgMemoryPermissionChainEvent::Revoked { .. } => STATUS_DISMISSED,
            };
            let patch = WorkflowTransitionPatch {
                payload_patch: Some(event.workflow_payload_patch()),
                organization_id: Some(organization_id.clone()),
            };
            match self
                .workflow_store
                .transition_by_idempotency(&idempotency_key, new_status, Some(&actor), patch)
                .await
            {
                Ok(Some(item)) => {
                    info!(
                        organization_id = %organization_id,
                        member = %member,
                        bit,
                        workflow_item_id = %item.id,
                        new_status,
                        "memory_access_request workflow item transitioned via chain event"
                    );
                    self.push_workflow_transition(&item).await;
                }
                Ok(None) => {}
                Err(e) => {
                    warn!("Failed to transition memory_access_request item {idempotency_key}: {e}")
                }
            }
        }
    }

    /// Runs the sync service forever, reconnecting on errors
    pub async fn run(&mut self) {
        info!(
            "Starting MembershipSyncService, connecting to {}",
            self.myso_rpc_url
        );
        info!("Filtering events for package: {}", self.groups_package_id);

        loop {
            match self.run_subscription().await {
                Ok(()) => {
                    warn!("Checkpoint subscription ended unexpectedly, reconnecting...");
                }
                Err(e) => {
                    error!("Subscription error: {}, reconnecting in 5 seconds...", e);
                    tokio::time::sleep(tokio::time::Duration::from_secs(5)).await;
                }
            }
        }
    }

    /// Connects to the MySo fullnode and processes the checkpoint stream.
    pub async fn run_subscription(
        &mut self,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let mut client = SubscriptionServiceClient::connect(self.myso_rpc_url.clone()).await?;

        info!("Connected to MySo fullnode, subscribing to checkpoints...");

        // Build the subscription request with field mask
        let mut request = SubscribeCheckpointsRequest::default();
        request.read_mask = Some(FieldMask::from_str(CHECKPOINT_READ_MASK));

        let mut stream = client.subscribe_checkpoints(request).await?.into_inner();

        info!("Subscribed to checkpoint stream");

        // Used to replay checkpoints the live stream skipped.
        let mut ledger = LedgerServiceClient::connect(self.myso_rpc_url.clone()).await?;
        let backfill_max = backfill_limit(
            std::env::var("MEMBERSHIP_BACKFILL_MAX_CHECKPOINTS")
                .ok()
                .as_deref(),
        );

        if self.rebuild_from_events {
            self.rebuild_membership_from_events(&mut ledger).await?;
            self.rebuild_from_events = false;
        }

        if self.last_cursor.is_none() {
            self.catch_up_recent(&mut ledger, backfill_max).await?;
        }

        let mut last_applied = Instant::now();
        let mut idle = tokio::time::interval(STREAM_IDLE);
        idle.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        idle.tick().await;

        loop {
            tokio::select! {
                response = stream.next() => {
                    let Some(response) = response else { break };
                    let checkpoint_response = response?;
                    let cursor = checkpoint_response.cursor.unwrap_or(0);
                    self.ingest_checkpoint(
                        &mut ledger,
                        cursor,
                        checkpoint_response.checkpoint,
                        backfill_max,
                    )
                    .await?;
                    last_applied = Instant::now();
                }
                _ = idle.tick() => {
                    if last_applied.elapsed() < STREAM_IDLE {
                        continue;
                    }
                    warn!("Checkpoint stream idle for 15s; polling latest checkpoint");
                    self.poll_latest(&mut ledger, backfill_max).await?;
                    last_applied = Instant::now();
                }
            }
        }

        Ok(())
    }

    /// Cold start: the live stream begins at the tip, so replay a short window
    /// behind it before waiting on the subscription.
    async fn catch_up_recent(
        &mut self,
        ledger: &mut Ledger,
        backfill_max: u64,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let Some((tip, _)) = Self::fetch_latest_checkpoint(ledger).await? else {
            warn!("Startup catch-up found no latest checkpoint");
            return Ok(());
        };
        let window = backfill_max.max(STARTUP_BACKFILL_CHECKPOINTS);
        let start = tip.saturating_sub(window.saturating_sub(1));
        info!(
            "No checkpoint cursor; replaying checkpoints {}..={} so recent groups are recognized",
            start, tip
        );
        self.replay_checkpoints(ledger, start, tip).await?;
        if let Some((tip, checkpoint)) = Self::fetch_latest_checkpoint(ledger).await? {
            self.ingest_checkpoint(ledger, tip, Some(checkpoint), backfill_max)
                .await?;
        }
        info!(
            "Startup catch-up complete at checkpoint {:?}",
            self.last_cursor
        );
        Ok(())
    }

    /// Rebuilds membership from every `permissioned_group` event in the indexer GraphQL,
    /// applied in chain order through the same parser and `apply_event` path as the live
    /// stream, then jumps the cursor to the tip. Reads events rather than checkpoints:
    /// fullnodes prune old checkpoints, the indexer keeps every event.
    async fn rebuild_membership_from_events(
        &mut self,
        ledger: &mut Ledger,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let url = self
            .graphql_url
            .clone()
            .ok_or("MEMBERSHIP_REBUILD_FROM_EVENTS needs MYSO_GRAPHQL_URL")?;
        let Some((tip, tip_checkpoint)) = Self::fetch_latest_checkpoint(ledger).await? else {
            return Err("membership rebuild: no latest checkpoint".into());
        };
        let events =
            fetch_indexed_events(&url, &format!("{}::permissioned_group", self.groups_package_id))
                .await?;
        info!(
            "Membership rebuild: applying {} permissioned_group events, then resuming at {}",
            events.len(),
            tip
        );

        // Public groups first, so the membership pass below already knows which groups are
        // public and skips their join/leave system messages.
        let mut public_checkpoints = std::collections::BTreeSet::new();
        for event_type in [
            format!("{}::public_group", self.messaging_package_id),
            format!("{}::group_handle_registry", self.messaging_package_id),
            format!("{}::messaging::GroupNameUpdated", self.messaging_package_id),
            format!("{}::messaging::GroupDataUpdated", self.messaging_package_id),
        ] {
            public_checkpoints.extend(fetch_event_checkpoints(&url, &event_type).await?);
        }
        if !public_checkpoints.is_empty() {
            info!(
                "Membership rebuild: replaying {} checkpoints with public-group events",
                public_checkpoints.len()
            );
            for seq in public_checkpoints.into_iter().filter(|seq| *seq <= tip) {
                self.replay_checkpoints(ledger, seq, seq + 1).await?;
            }
        }

        let mut applied = 0usize;
        let mut start = 0usize;
        while start < events.len() {
            let digest = events[start].tx_digest.clone();
            let end = events[start..]
                .iter()
                .position(|e| e.tx_digest != digest)
                .map_or(events.len(), |offset| start + offset);
            let tx_events = &events[start..end];

            let mut creators_in_tx: HashMap<String, String> = HashMap::new();
            for indexed in tx_events {
                if let Some(AgentDetectionEvent::GroupCreated(created)) =
                    parse_agent_detection_event(&indexed.event, &self.groups_package_id)
                {
                    creators_in_tx.insert(
                        created.group_id.to_ascii_lowercase(),
                        created.creator.to_ascii_lowercase(),
                    );
                }
            }
            for indexed in tx_events {
                if let Some(groups_event) = parse_myso_event(&indexed.event, &self.groups_package_id) {
                    let is_public = self.public_groups.is_public(groups_event_group_id(&groups_event));
                    self.apply_event(
                        &groups_event,
                        &creators_in_tx,
                        &indexed.tx_digest,
                        indexed.event_index,
                        &indexed.tx_sender,
                        indexed.timestamp,
                        is_public,
                    )
                    .await;
                    applied += 1;
                }
            }
            start = end;
        }
        info!("Membership rebuild: applied {applied} membership events");

        let agent_type = format!("{}::messaging::AgentGroupCreated", self.messaging_package_id);
        let agent_checkpoints: std::collections::BTreeSet<u64> =
            fetch_event_checkpoints(&url, &agent_type).await?.into_iter().collect();
        if !agent_checkpoints.is_empty() {
            info!(
                "Membership rebuild: replaying {} checkpoints with AgentGroupCreated events",
                agent_checkpoints.len()
            );
            for seq in agent_checkpoints.into_iter().filter(|seq| *seq <= tip) {
                self.replay_checkpoints(ledger, seq, seq + 1).await?;
            }
        }

        self.process_checkpoint(&tip_checkpoint, tip).await;
        self.last_cursor = Some(tip);
        self.membership_store.set_last_checkpoint_cursor(tip);
        info!("Membership rebuild complete at checkpoint {tip}; unset MEMBERSHIP_REBUILD_FROM_EVENTS");
        Ok(())
    }

    /// Unary read of the chain tip when the subscription yields nothing.
    async fn poll_latest(
        &mut self,
        ledger: &mut Ledger,
        backfill_max: u64,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let Some((tip, checkpoint)) = Self::fetch_latest_checkpoint(ledger).await? else {
            warn!("Idle poll found no latest checkpoint");
            return Ok(());
        };
        info!("Polled latest checkpoint {tip}");
        self.ingest_checkpoint(ledger, tip, Some(checkpoint), backfill_max)
            .await
    }

    /// Applies one checkpoint, replaying any gap in front of it.
    async fn ingest_checkpoint(
        &mut self,
        ledger: &mut Ledger,
        cursor: u64,
        checkpoint: Option<myso_rpc::proto::myso::rpc::v2::Checkpoint>,
        backfill_max: u64,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if let Some(last) = self.last_cursor {
            if cursor < last && !is_regenesis_rewind(last, cursor) {
                debug!(
                    "Skipping stale checkpoint {} behind cursor {} (stream catching up after a replay)",
                    cursor, last
                );
                return Ok(());
            } else if cursor < last {
                warn!(
                    "Checkpoint cursor rewound from {} to {} (chain regenesis?) — clearing membership cache",
                    last, cursor
                );
                self.membership_store.clear_all();
                self.last_cursor = None;
            } else if cursor <= last {
                return Ok(());
            } else if let Some((start, end, truncated)) = backfill_range(last, cursor, backfill_max)
            {
                if truncated {
                    warn!(
                        "Missed {} checkpoints while disconnected; replaying only the last {} \
                         (MEMBERSHIP_BACKFILL_MAX_CHECKPOINTS). Groups created earlier in the \
                         gap will not be recognized.",
                        cursor - last - 1,
                        backfill_max
                    );
                }
                info!(
                    "Replaying missed checkpoints {}..{} before resuming the stream",
                    start, end
                );
                self.replay_checkpoints(ledger, start, end).await?;
            }
        }

        if let Some(checkpoint) = checkpoint.as_ref() {
            self.process_checkpoint(checkpoint, cursor).await;
        }
        self.last_cursor = Some(cursor);
        self.membership_store.set_last_checkpoint_cursor(cursor);
        Ok(())
    }

    /// Replays `[start, end)`.
    ///
    /// Fetches run `REPLAY_CONCURRENCY` at a time but are applied in sequence
    /// order, so the cursor only ever advances past checkpoints already applied.
    async fn replay_checkpoints(
        &mut self,
        ledger: &mut Ledger,
        start: u64,
        end: u64,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let client = ledger.clone();
        let fetches =
            futures_util::StreamExt::map(futures_util::stream::iter(start..end), move |seq| {
                let mut client = client.clone();
                async move {
                    let mut req = GetCheckpointRequest::default();
                    req.checkpoint_id = Some(CheckpointId::SequenceNumber(seq));
                    req.read_mask = Some(FieldMask::from_str(CHECKPOINT_READ_MASK));
                    let result =
                        tokio::time::timeout(LEDGER_CALL_TIMEOUT, client.get_checkpoint(req)).await;
                    (seq, result)
                }
            });
        let mut fetches = std::pin::pin!(futures_util::StreamExt::buffered(
            fetches,
            REPLAY_CONCURRENCY
        ));

        while let Some((seq, result)) = fetches.next().await {
            match result {
                Ok(Ok(resp)) => {
                    if let Some(missed) = resp.into_inner().checkpoint {
                        self.process_checkpoint(&missed, seq).await;
                    }
                }
                // tonic::Code::NotFound == 5. The node pruned it; nothing to replay.
                Ok(Err(status)) if status.code() as i32 == 5 => {
                    debug!("checkpoint {seq} no longer available; skipping");
                }
                // Anything else: leave the cursor where it is and let the
                // reconnect loop retry from the first unprocessed checkpoint.
                Ok(Err(status)) => {
                    return Err(format!("replaying checkpoint {seq}: {status}").into());
                }
                Err(_) => {
                    return Err(format!(
                        "replaying checkpoint {seq}: timed out after {}s",
                        LEDGER_CALL_TIMEOUT.as_secs()
                    )
                    .into());
                }
            }
            self.last_cursor = Some(seq);
            self.membership_store.set_last_checkpoint_cursor(seq);
            if (seq - start + 1) % 5_000 == 0 {
                info!(
                    "Replayed {} / {} missed checkpoints",
                    seq - start + 1,
                    end - start
                );
            }
        }
        Ok(())
    }

    /// Latest checkpoint. Omitting `checkpoint_id` asks the node for the tip.
    async fn fetch_latest_checkpoint(
        ledger: &mut Ledger,
    ) -> Result<
        Option<(u64, myso_rpc::proto::myso::rpc::v2::Checkpoint)>,
        Box<dyn std::error::Error + Send + Sync>,
    > {
        let mut req = GetCheckpointRequest::default();
        req.read_mask = Some(FieldMask::from_str(CHECKPOINT_READ_MASK));
        let checkpoint = tokio::time::timeout(LEDGER_CALL_TIMEOUT, ledger.get_checkpoint(req))
            .await
            .map_err(|_| {
                format!(
                    "fetching latest checkpoint: timed out after {}s",
                    LEDGER_CALL_TIMEOUT.as_secs()
                )
            })??
            .into_inner()
            .checkpoint;
        let Some(checkpoint) = checkpoint else {
            return Ok(None);
        };
        let seq = checkpoint.sequence_number.unwrap_or(0);
        Ok(Some((seq, checkpoint)))
    }

    /// Processes a single checkpoint,
    async fn process_checkpoint(
        &self,
        checkpoint: &myso_rpc::proto::myso::rpc::v2::Checkpoint,
        cursor: u64,
    ) {
        let mut events_processed = 0;
        let checkpoint_ts = checkpoint
            .summary
            .as_ref()
            .and_then(|s| s.timestamp.as_ref())
            .and_then(|ts| Utc.timestamp_opt(ts.seconds, ts.nanos as u32).single())
            .unwrap_or_else(Utc::now);

        for transaction in &checkpoint.transactions {
            let events = match &transaction.events {
                Some(events) => &events.events,
                None => continue,
            };

            let mut group_created = Vec::new();
            let mut permissions_granted = Vec::new();
            let mut agent_group_created_map: HashMap<String, _> = HashMap::new();

            // Pre-scan: group creators in this transaction, so MemberAdded for
            // the creator can be published as `group.discovered { reason: created }`.
            // Keys/values lowercased for case-insensitive creator matching.
            let mut creators_in_tx: HashMap<String, String> = HashMap::new();
            for event in events {
                if let Some(AgentDetectionEvent::GroupCreated(created)) =
                    parse_agent_detection_event(event, &self.groups_package_id)
                {
                    creators_in_tx.insert(
                        created.group_id.to_ascii_lowercase(),
                        created.creator.to_ascii_lowercase(),
                    );
                }
            }

            // Public groups created in this tx: their creator's membership events come before
            // `PublicGroupCreated`, so the registry doesn't know them yet.
            let public_in_tx: HashSet<String> = events
                .iter()
                .filter_map(|event| {
                    match parse_public_group_event(
                        event,
                        &self.messaging_package_id,
                        &self.groups_package_id,
                    ) {
                        Some(PublicGroupChainEvent::Created { group_id, .. }) => {
                            Some(group_id.to_ascii_lowercase())
                        }
                        _ => None,
                    }
                })
                .collect();

            let tx_digest = transaction.digest.clone().unwrap_or_default();
            let tx_sender = transaction
                .transaction
                .as_ref()
                .and_then(|t| t.sender.clone())
                .unwrap_or_default();

            // Before the membership rows, so a paid chat opens with the payment line on top.
            for (event_index, event) in events.iter().enumerate() {
                if let Some(paid) = parse_paid_message_sent_event(event, &self.messaging_package_id)
                {
                    self.insert_escrow_message(
                        &paid.group_id,
                        &paid.payer,
                        SystemType::EscrowPaid,
                        paid.amount,
                        format!("{tx_digest}:{event_index}:escrow_paid"),
                        checkpoint_ts,
                    )
                    .await;
                }
            }

            for (event_index, event) in events.iter().enumerate() {
                if let Some(groups_event) = parse_myso_event(event, &self.groups_package_id) {
                    let group_id = groups_event_group_id(&groups_event);
                    let is_public = public_in_tx.contains(&group_id.to_ascii_lowercase())
                        || self.public_groups.is_public(group_id);
                    self.apply_event(
                        &groups_event,
                        &creators_in_tx,
                        &tx_digest,
                        event_index,
                        &tx_sender,
                        checkpoint_ts,
                        is_public,
                    )
                    .await;
                    events_processed += 1;
                }

                if let Some(public_event) = parse_public_group_event(
                    event,
                    &self.messaging_package_id,
                    &self.groups_package_id,
                ) {
                    let membership = self.membership_store.clone();
                    let group_id = public_event.group_id().to_string();
                    let event_key = format!("{tx_digest}:{event_index}");
                    let line = self
                        .public_groups
                        .apply(
                            &public_event,
                            &event_key,
                            &self.system_object_addrs,
                            move || {
                                i64::try_from(membership.list_member_addresses(&group_id).len())
                                    .unwrap_or(i64::MAX)
                            },
                            checkpoint_ts,
                        )
                        .await;
                    if let (Some(line), true) = (line, self.inline_realtime_publish) {
                        let group_id = line.group_id.clone();
                        self.realtime_hub.publish_public_message(
                            &group_id,
                            PublicFrame::Created,
                            line.into(),
                        );
                    }
                }

                if let Some(agent_created) =
                    parse_agent_group_created_event(event, &self.messaging_package_id)
                {
                    agent_group_created_map.insert(agent_created.group_id.clone(), agent_created);
                }

                if let Some(detection_event) =
                    parse_agent_detection_event(event, &self.groups_package_id)
                {
                    match detection_event {
                        AgentDetectionEvent::GroupCreated(created) => group_created.push(created),
                        AgentDetectionEvent::PermissionsGranted(granted) => {
                            permissions_granted.push(granted);
                        }
                    }
                }

                // Paid DM escrow index: authoritative payment state for the paid-DM gate.
                if let Some(paid) = parse_paid_message_sent_event(event, &self.messaging_package_id)
                {
                    info!(
                        "PaidMessageSent: group={} seq={} payer={} recipient={} amount={}",
                        paid.group_id, paid.seq, paid.payer, paid.recipient, paid.amount
                    );
                    let record = PaidEscrowRecord {
                        group_id: paid.group_id.clone(),
                        seq: i64::try_from(paid.seq).unwrap_or(i64::MAX),
                        payer: paid.payer,
                        recipient: paid.recipient,
                        amount: i64::try_from(paid.amount).unwrap_or(i64::MAX),
                        created_at_ms: i64::try_from(paid.created_at_ms).unwrap_or(i64::MAX),
                    };
                    if let Err(e) = self.storage.record_paid_escrow(record).await {
                        warn!(
                            "Failed to record paid escrow for group {}: {}",
                            paid.group_id, e
                        );
                    }
                }

                if let Some(claimed) =
                    parse_escrow_claimed_event(event, &self.messaging_package_id)
                {
                    self.insert_escrow_message(
                        &claimed.group_id,
                        &claimed.recipient,
                        SystemType::EscrowClaimed,
                        claimed.amount,
                        format!("{tx_digest}:{event_index}:escrow_claimed"),
                        checkpoint_ts,
                    )
                    .await;
                }

                // Gate cache refresh from chain truth (avoids stale social-server refetch).
                if let Some(policy) =
                    parse_paid_policy_updated_event(event, &self.messaging_package_id)
                {
                    debug!(
                        "PaidMessagingPolicyUpdated: wallet={} enabled={} min_cost={:?}",
                        policy.wallet, policy.enabled, policy.min_cost
                    );
                    self.message_gate.apply_policy_update(
                        &policy.wallet,
                        policy.enabled,
                        policy.min_cost,
                    );
                }

                if let Some(config_event) =
                    parse_messaging_config_updated_event(event, &self.messaging_package_id)
                {
                    debug!(
                        "MessagingConfigUpdated: min_reply_chars={} payment_expiration_ms={}",
                        config_event.min_reply_chars, config_event.payment_expiration_ms
                    );
                    self.messaging_config.apply_update(MessagingConfigSnapshot {
                        paid_msg_platform_fee_bps: config_event.paid_msg_platform_fee_bps,
                        paid_msg_treasury_fee_bps: config_event.paid_msg_treasury_fee_bps,
                        payment_expiration_ms: config_event.payment_expiration_ms,
                        min_reply_chars: config_event.min_reply_chars,
                        max_dedupe_key_bytes: config_event.max_dedupe_key_bytes,
                    });
                }

                if let Some(follow) = parse_follow_changed_event(event, &self.social_package_id) {
                    debug!(
                        "FollowChanged: {} -> {} following={}",
                        follow.follower, follow.followee, follow.following
                    );
                    self.message_gate.apply_follow_update(
                        &follow.follower,
                        &follow.followee,
                        follow.following,
                    );
                }

                if let Some(approval_event) =
                    parse_ai_credit_approval_event(event, &self.social_package_id)
                {
                    self.apply_workflow_chain_event(approval_event).await;
                }

                if let Some(invitation_event) =
                    parse_org_invitation_chain_event(event, &self.social_package_id)
                {
                    self.apply_org_invitation_chain_event(invitation_event)
                        .await;
                }

                if let Some(perm_event) =
                    parse_org_memory_permission_chain_event(event, &self.social_package_id)
                {
                    self.apply_org_memory_permission_chain_event(perm_event)
                        .await;
                }
            }

            for created in agent_group_created_map.values() {
                let group = agent_group_from_created_event(created);
                if let Err(e) = self.agent_group_store.upsert_agent_group(&group).await {
                    warn!(
                        "Failed to upsert agent messaging group {} from AgentGroupCreated: {}",
                        group.group_id, e
                    );
                    continue;
                }
                // The principal is often not an on-chain member of an agent
                // group; notify them directly so the conversation appears.
                self.publish_user_feed(UserFeedEvent::GroupDiscovered {
                    wallet: created.creator_principal.clone(),
                    group_id: created.group_id.clone(),
                    reason: DiscoveryReason::Created,
                })
                .await;
            }

            let indexed_group_ids: HashSet<_> = agent_group_created_map.keys().cloned().collect();
            let agent_groups = detect_agent_groups_in_transaction(
                &group_created,
                &permissions_granted,
                &agent_group_created_map,
                checkpoint_ts,
            );
            for group in agent_groups {
                if indexed_group_ids.contains(&group.group_id) {
                    continue;
                }
                if let Err(e) = self.agent_group_store.upsert_agent_group(&group).await {
                    warn!(
                        "Failed to upsert agent messaging group {}: {}",
                        group.group_id, e
                    );
                }
            }
        }

        if events_processed > 0 || cursor.is_multiple_of(100) {
            debug!(
                "Processed checkpoint {}, {} Groups SDK events",
                cursor, events_processed
            );
        }
    }

    /// Applies a parsed GroupsEvent to the membership store.
    ///
    /// Discovery user-feed events are published here — and only here — AFTER
    /// the membership store update succeeds, so a client's follow-up REST
    /// fetch can never race the underlying state.
    ///
    /// System timeline messages are inserted by this trusted path only (never
    /// via client POST). No push is sent for system-only inserts.
    async fn apply_event(
        &self,
        event: &GroupsEvent,
        creators_in_tx: &HashMap<String, String>,
        tx_digest: &str,
        event_index: usize,
        tx_sender: &str,
        checkpoint_ts: chrono::DateTime<Utc>,
        is_public: bool,
    ) {
        match event {
            GroupsEvent::MemberAdded { group_id, member } => {
                // GroupLeaver / GroupManager are auto-added on create_group — disregard entirely.
                if is_system_object(member, &self.system_object_addrs) {
                    debug!(
                        "Ignoring system-actor MemberAdded: {} -> {}",
                        member, group_id
                    );
                    return;
                }

                info!("MemberAdded: {} -> {}", member, group_id);
                self.membership_store.add_member(group_id, member, vec![]);

                let reason = if Self::is_group_creator(creators_in_tx, group_id, member, tx_sender)
                {
                    DiscoveryReason::Created
                } else if is_public {
                    DiscoveryReason::Joined
                } else {
                    DiscoveryReason::Invited
                };
                self.publish_user_feed(UserFeedEvent::GroupDiscovered {
                    wallet: member.clone(),
                    group_id: group_id.clone(),
                    reason,
                })
                .await;
                // MemberJoined is deferred until first recognized messaging permission
                // (PermissionsGranted), including the creator. System actors never get
                // joins (empty recognized perms / explicit skip).
            }

            GroupsEvent::MemberRemoved { group_id, member } => {
                if is_system_object(member, &self.system_object_addrs) {
                    debug!(
                        "Ignoring system-actor MemberRemoved: {} from {}",
                        member, group_id
                    );
                    return;
                }

                info!("MemberRemoved: {} from {}", member, group_id);
                self.membership_store.remove_member(group_id, member);

                self.publish_user_feed(UserFeedEvent::GroupHidden {
                    wallet: member.clone(),
                    group_id: group_id.clone(),
                })
                .await;
                // Thousands of joins and leaves would bury a public group's timeline.
                if is_public {
                    return;
                }

                let sender_is_member =
                    !tx_sender.is_empty() && tx_sender.eq_ignore_ascii_case(member);
                let (system_type, actor, type_key) = if sender_is_member {
                    (SystemType::MemberLeft, None, "member_left")
                } else {
                    (
                        SystemType::MemberRemoved,
                        if tx_sender.is_empty() {
                            None
                        } else {
                            Some(tx_sender.to_string())
                        },
                        "member_removed",
                    )
                };
                let key = format!("{tx_digest}:{event_index}:{type_key}");
                self.insert_system_message(
                    group_id,
                    member,
                    system_type,
                    actor,
                    key,
                    checkpoint_ts,
                )
                .await;
            }

            GroupsEvent::PermissionsGranted {
                group_id,
                member,
                permissions,
            } => {
                if permissions.is_empty() {
                    if is_system_object(member, &self.system_object_addrs) {
                        debug!(
                            "Ignoring system-actor PermissionsGranted (no messaging API perms): {} -> {}",
                            member, group_id
                        );
                    } else {
                        // Expected when on-chain grants include admin/non-API caps
                        // (EncryptionKeyRotator, PermissionsAdmin, etc.) emitted separately
                        // from MessagingSender/Reader/Editor/Deleter.
                        debug!(
                            "PermissionsGranted with no messaging API permissions (admin caps only): {} -> {}",
                            member, group_id
                        );
                    }
                    return;
                }
                info!(
                    "PermissionsGranted: {} -> {} permissions: {:?}",
                    member, group_id, permissions
                );
                let had_messaging = self.membership_store.is_member(group_id, member);
                if let Err(e) =
                    self.membership_store
                        .grant_permissions(group_id, member, permissions.clone())
                {
                    warn!("Failed to grant permissions: {}", e);
                    return;
                }
                // First recognized messaging permission → human join (including creator).
                // Clients coalesce adjacent member_joined rows into "A and B joined…".
                if !is_public
                    && !had_messaging
                    && !is_system_object(member, &self.system_object_addrs)
                {
                    let key = format!("{tx_digest}:{event_index}:member_joined");
                    let is_creator =
                        Self::is_group_creator(creators_in_tx, group_id, member, tx_sender);
                    if let Some(created) = self
                        .insert_system_message(
                            group_id,
                            member,
                            SystemType::MemberJoined,
                            None,
                            key,
                            checkpoint_ts,
                        )
                        .await
                    {
                        // Invitee-only: debounce sidebar/push; first human message cancels.
                        if !is_creator {
                            let tip = created.order.unwrap_or(0);
                            self.begin_chat_notify
                                .schedule_invitee_join(group_id, tip, member);
                        }
                    }
                }
            }

            GroupsEvent::PermissionsRevoked {
                group_id,
                member,
                permissions,
            } => {
                info!(
                    "PermissionsRevoked: {} from {} permissions: {:?}",
                    member, group_id, permissions
                );
                if let Err(e) =
                    self.membership_store
                        .revoke_permissions(group_id, member, permissions.clone())
                {
                    warn!(
                        "Failed to revoke permissions: {} - possible missed MemberAdded event",
                        e
                    );
                }
            }
        }
    }

    /// Case-insensitive creator match from GroupCreated, with tx_sender fallback
    /// when GroupCreated was not parsed for this group.
    fn is_group_creator(
        creators_in_tx: &HashMap<String, String>,
        group_id: &str,
        member: &str,
        tx_sender: &str,
    ) -> bool {
        let group_key = group_id.to_ascii_lowercase();
        let member_key = member.to_ascii_lowercase();
        if let Some(creator) = creators_in_tx.get(&group_key) {
            if creator.eq_ignore_ascii_case(&member_key) {
                return true;
            }
        }
        // Fallback when GroupCreated parse missed: create_group sender is the creator.
        !tx_sender.is_empty() && tx_sender.eq_ignore_ascii_case(&member_key)
    }

    async fn insert_system_message(
        &self,
        group_id: &str,
        member: &str,
        system_type: SystemType,
        actor: Option<String>,
        idempotency_key: String,
        created_at: chrono::DateTime<Utc>,
    ) -> Option<Message> {
        if idempotency_key.starts_with(':') || idempotency_key.contains("::") {
            // Missing digest would make keys collide across txs — still unique per event_index+type
            // within a single empty digest, but warn.
            warn!(
                "System message idempotency key missing digest: {}",
                idempotency_key
            );
        }
        let message = Message::new_system(
            group_id.to_string(),
            member.to_string(),
            system_type,
            actor,
            idempotency_key,
            created_at,
        );
        self.store_system_message(message).await
    }

    async fn insert_escrow_message(
        &self,
        group_id: &str,
        member: &str,
        system_type: SystemType,
        amount: u64,
        idempotency_key: String,
        created_at: chrono::DateTime<Utc>,
    ) {
        let mut meta = SystemMetadataV1::new(member, None);
        meta.amount = Some(amount.to_string());
        let message = Message::new_system(
            group_id.to_string(),
            member.to_string(),
            system_type,
            None,
            idempotency_key,
            created_at,
        )
        .with_metadata(serde_json::json!(meta));
        self.store_system_message(message).await;
    }

    async fn store_system_message(&self, message: Message) -> Option<Message> {
        let group_id = message.group_id.clone();
        let group_id = group_id.as_str();
        let system_type = message.system_type;
        match self.storage.create_message(message).await {
            Ok(created) => {
                info!(
                    "System message {:?} order={:?} group={}",
                    system_type, created.order, group_id
                );
                if self.inline_realtime_publish {
                    let wire: MessageResponse = created.clone().into();
                    self.realtime_hub.publish_wire(group_id, wire);
                }
                Some(created)
            }
            Err(StorageError::DuplicateIdempotencyKey) => {
                debug!("System message already ingested (idempotent skip)");
                None
            }
            Err(e) => {
                warn!("Failed to insert system message for group {group_id}: {e}");
                None
            }
        }
    }
}

#[cfg(test)]
mod backfill_tests {
    use super::*;

    #[test]
    fn checkpoint_mask_requests_event_type_and_contents() {
        assert!(CHECKPOINT_READ_MASK.contains("transactions.events.events.event_type"));
        assert!(CHECKPOINT_READ_MASK.contains("transactions.events.events.contents"));
        assert!(CHECKPOINT_READ_MASK.contains("transactions.digest"));
        assert!(CHECKPOINT_READ_MASK.contains("transactions.transaction.sender"));
        assert!(CHECKPOINT_READ_MASK.split(',').any(|path| path == "sequence_number"));
        assert!(!CHECKPOINT_READ_MASK
            .split(',')
            .any(|path| path == "transactions.events"));
    }

    #[test]
    fn nothing_is_replayed_when_the_stream_is_contiguous() {
        assert_eq!(backfill_range(100, 101, 1_000), None);
        assert_eq!(backfill_range(100, 100, 1_000), None);
        assert_eq!(backfill_range(100, 50, 1_000), None);
    }

    #[test]
    fn a_gap_is_replayed_up_to_but_not_including_the_streamed_checkpoint() {
        assert_eq!(backfill_range(100, 105, 1_000), Some((101, 105, false)));
        assert_eq!(backfill_range(100, 102, 1_000), Some((101, 102, false)));
    }

    #[test]
    fn a_huge_gap_keeps_only_the_newest_checkpoints_and_says_so() {
        assert_eq!(backfill_range(0, 10_001, 100), Some((9_901, 10_001, true)));
        assert_eq!(backfill_range(0, 101, 100), Some((1, 101, false)));
    }

    #[test]
    fn a_zero_limit_disables_replay() {
        assert_eq!(backfill_range(100, 500, 0), None);
    }

    #[test]
    fn the_backfill_limit_parses_and_falls_back() {
        assert_eq!(backfill_limit(None), DEFAULT_BACKFILL_MAX_CHECKPOINTS);
        assert_eq!(
            backfill_limit(Some("garbage")),
            DEFAULT_BACKFILL_MAX_CHECKPOINTS
        );
        assert_eq!(backfill_limit(Some(" 250 ")), 250);
        assert_eq!(backfill_limit(Some("0")), 0);
    }

    #[test]
    fn a_stream_backlog_behind_the_cursor_is_not_a_regenesis() {
        assert!(!is_regenesis_rewind(5_933_551, 5_933_208));
    }

    #[test]
    fn a_reset_to_low_sequence_numbers_is_a_regenesis() {
        assert!(is_regenesis_rewind(5_933_551, 12));
    }

    #[test]
    fn the_rebuild_flag_parses() {
        assert!(env_flag(Some("1")));
        assert!(env_flag(Some(" TRUE ")));
        assert!(!env_flag(Some("0")));
        assert!(!env_flag(None));
    }

    #[tokio::test]
    #[ignore = "hits testnet GraphQL"]
    async fn membership_event_checkpoints_page_from_testnet() {
        let found = fetch_event_checkpoints(
            "https://graphql.testnet.mysocial.network/graphql",
            "0x2::permissioned_group",
        )
        .await
        .expect("GraphQL events");
        assert!(found.contains(&2_771_716), "{found:?}");
    }

    #[tokio::test]
    #[ignore = "hits testnet GraphQL"]
    async fn indexed_events_parse_into_membership_for_pruned_groups() {
        let events = fetch_indexed_events(
            "https://graphql.testnet.mysocial.network/graphql",
            "0x2::permissioned_group",
        )
        .await
        .expect("GraphQL events");
        let group = "0x1123c31ca2c713f49e85e3d0cc15e6c05f00f297c011e0f163143ce1f9fbc778";
        let wallet = "0x6b27c51107b378c9a1c6f1b471e43407d3027e8485464b0f7e9be8d196cbd8e0";
        let parsed: Vec<GroupsEvent> = events
            .iter()
            .filter_map(|e| super::super::event_parser::parse_myso_event(&e.event, "0x2"))
            .collect();
        let rendered = format!("{parsed:?}").to_ascii_lowercase();
        assert!(rendered.contains(group) && rendered.contains(wallet), "{rendered}");
    }
}
