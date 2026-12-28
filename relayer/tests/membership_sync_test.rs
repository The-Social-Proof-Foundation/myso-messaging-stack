//! Integration tests for MembershipSyncService using a mock gRPC server.
//! gRPC stream -> BCS event parsing -> membership store updates

use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;

mod support;

use myso_rpc::proto::myso::rpc::v2::{
    ledger_service_server::LedgerServiceServer,
    subscription_service_server::{SubscriptionService, SubscriptionServiceServer},
    Bcs, Checkpoint, Event, ExecutedTransaction, SubscribeCheckpointsRequest,
    SubscribeCheckpointsResponse, TransactionEvents,
};
use support::sync_harness::EmptyLedgerService;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

use messaging_relayer::auth::{InMemoryMembershipStore, MembershipStore, MessagingPermission};
use messaging_relayer::config::Config;
use messaging_relayer::services::realtime::{DiscoveryReason, UserFeedEvent};
use messaging_relayer::services::push::PushService;
use messaging_relayer::services::{MembershipSyncService, MessageGateService, RealtimeHub};
use messaging_relayer::services::public_groups::PublicGroupRegistry;
use messaging_relayer::storage::{
    InMemoryPublicGroupStore, InMemoryStorage, NoOpAgentGroupStore, StorageAdapter,
};

/// Builds a sync service with in-memory stores and a disabled message gate.
fn new_sync_service(
    config: &Config,
    store: Arc<dyn MembershipStore>,
) -> MembershipSyncService {
    new_sync_service_with_hub(config, store, Arc::new(RealtimeHub::new()))
}

/// Variant with an injected hub for asserting user-feed discovery events.
fn new_sync_service_with_hub(
    config: &Config,
    store: Arc<dyn MembershipStore>,
    hub: Arc<RealtimeHub>,
) -> MembershipSyncService {
    new_sync_service_with_parts(
        config,
        store,
        hub,
        Arc::new(InMemoryStorage::new()),
        Arc::new(PublicGroupRegistry::new(Arc::new(InMemoryPublicGroupStore::new()))),
    )
}

/// Variant with injected message storage and public-group registry, for asserting what the
/// sync wrote.
fn new_sync_service_with_parts(
    config: &Config,
    store: Arc<dyn MembershipStore>,
    hub: Arc<RealtimeHub>,
    storage: Arc<InMemoryStorage>,
    public_groups: Arc<PublicGroupRegistry>,
) -> MembershipSyncService {
    let push = PushService::from_config(config);
    let begin_chat = messaging_relayer::services::BeginChatNotify::new(
        std::time::Duration::from_secs(config.begin_chat_notify_debounce_secs),
        hub.clone(),
        push.clone(),
        storage.clone(),
        store.clone(),
    );
    MembershipSyncService::new(
        config,
        store,
        Arc::new(NoOpAgentGroupStore),
        Arc::new(messaging_relayer::storage::NoOpWorkflowStore),
        false,
        storage,
        MessageGateService::from_config(config),
        messaging_relayer::services::fallback_messaging_config_cache(),
        hub,
        push,
        begin_chat,
        public_groups,
    )
}

/// BCS layout for MemberAdded / MemberRemoved events
#[derive(serde::Serialize)]
struct MemberEventBcs {
    group_id: [u8; 32],
    member: [u8; 32],
}

/// BCS layout for PermissionsGranted / PermissionsRevoked events
#[derive(serde::Serialize)]
struct PermissionsEventBcs {
    group_id: [u8; 32],
    member: [u8; 32],
    permissions: Vec<TypeNameBcs>,
}

#[derive(serde::Serialize)]
struct TypeNameBcs {
    name: String,
}

// Mock gRPC server

/// A mock implementation of the MySo SubscriptionService gRPC trait.
/// When `subscribe_checkpoints` is called, it streams the pre-configured checkpoints

struct MockSubscriptionService {
    checkpoints: Vec<SubscribeCheckpointsResponse>,
}

impl MockSubscriptionService {
    fn new(checkpoints: Vec<SubscribeCheckpointsResponse>) -> Self {
        Self { checkpoints }
    }
}

#[tonic::async_trait]
impl SubscriptionService for MockSubscriptionService {
    type SubscribeCheckpointsStream = Pin<
        Box<dyn tokio_stream::Stream<Item = Result<SubscribeCheckpointsResponse, Status>> + Send>,
    >;

    async fn subscribe_checkpoints(
        &self,
        _request: Request<SubscribeCheckpointsRequest>,
    ) -> Result<Response<Self::SubscribeCheckpointsStream>, Status> {
        let (tx, rx) = mpsc::channel(128);

        let checkpoints = self.checkpoints.clone();

        tokio::spawn(async move {
            for checkpoint in checkpoints {
                if tx.send(Ok(checkpoint)).await.is_err() {
                    break;
                }
            }
        });

        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }
}

/// Starts the mock gRPC server on a random available port and returns its address
async fn start_mock_server(checkpoints: Vec<SubscribeCheckpointsResponse>) -> SocketAddr {
    let service = MockSubscriptionService::new(checkpoints);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // Spawn the gRPC server in the background
    tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(SubscriptionServiceServer::new(service))
            .add_service(LedgerServiceServer::new(EmptyLedgerService))
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
            .await
            .unwrap();
    });

    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    addr
}

// build a Config pointing at the mock server

fn test_config(mock_url: &str, package_id: &str) -> Config {
    let mut config = Config::default();
    config.myso_rpc_url = mock_url.to_string();
    config.groups_package_id = package_id.to_string();
    config
}

// Build mock checkpoint responses and events

/// Constant fake package ID used across all tests
const PACKAGE_ID: &str = "0x1234567890abcdef1234567890abcdef1234567890abcdef1234567890abcdef";

/// Builds a SubscribeCheckpointsResponse containing one transaction with the given events.
fn make_checkpoint_response(cursor: u64, events: Vec<Event>) -> SubscribeCheckpointsResponse {
    let mut tx_events = TransactionEvents::default();
    tx_events.events = events;

    let mut executed_tx = ExecutedTransaction::default();
    executed_tx.digest = Some(format!("tx_digest_{}", cursor));
    executed_tx.events = Some(tx_events);
    executed_tx.checkpoint = Some(cursor);

    let mut checkpoint = Checkpoint::default();
    checkpoint.sequence_number = Some(cursor);
    checkpoint.transactions = vec![executed_tx];

    let mut response = SubscribeCheckpointsResponse::default();
    response.cursor = Some(cursor);
    response.checkpoint = Some(checkpoint);
    response
}

/// Builds a Bcs message containing the given bytes
fn make_bcs(bytes: Vec<u8>) -> Bcs {
    let mut bcs_msg = Bcs::default();
    bcs_msg.value = Some(bytes.into());
    bcs_msg
}

/// Builds an Event pto with the given type string and BCS-encoded contents
fn make_event(package_id: &str, event_type_suffix: &str, bcs_bytes: Vec<u8>) -> Event {
    let mut event = Event::default();
    event.package_id = Some(package_id.to_string());
    event.module = Some("permissioned_group".to_string());
    event.sender = Some("0xsender".to_string());
    event.event_type = Some(format!(
        "{}::permissioned_group::{}<{}::messaging::Messaging>",
        package_id, event_type_suffix, package_id
    ));
    event.contents = Some(make_bcs(bcs_bytes));
    event
}

/// Builds a MemberAdded event with BCS-encoded contents
fn make_member_added_event(package_id: &str, group_id: &[u8; 32], member: &[u8; 32]) -> Event {
    let bcs_bytes = bcs::to_bytes(&MemberEventBcs {
        group_id: *group_id,
        member: *member,
    })
    .unwrap();
    make_event(package_id, "MemberAdded", bcs_bytes)
}

/// Builds a MemberRemoved event with BCS-encoded contents
fn make_member_removed_event(package_id: &str, group_id: &[u8; 32], member: &[u8; 32]) -> Event {
    let bcs_bytes = bcs::to_bytes(&MemberEventBcs {
        group_id: *group_id,
        member: *member,
    })
    .unwrap();
    make_event(package_id, "MemberRemoved", bcs_bytes)
}

/// Builds a PermissionsGranted event with BCS-encoded contents.
fn make_permissions_granted_event(
    package_id: &str,
    group_id: &[u8; 32],
    member: &[u8; 32],
    permission_names: Vec<String>,
) -> Event {
    let bcs_bytes = bcs::to_bytes(&PermissionsEventBcs {
        group_id: *group_id,
        member: *member,
        permissions: permission_names
            .into_iter()
            .map(|name| TypeNameBcs { name })
            .collect(),
    })
    .unwrap();
    make_event(package_id, "PermissionsGranted", bcs_bytes)
}

/// Builds a PermissionsRevoked event with BCS-encoded contents
fn make_permissions_revoked_event(
    package_id: &str,
    group_id: &[u8; 32],
    member: &[u8; 32],
    permission_names: Vec<String>,
) -> Event {
    let bcs_bytes = bcs::to_bytes(&PermissionsEventBcs {
        group_id: *group_id,
        member: *member,
        permissions: permission_names
            .into_iter()
            .map(|name| TypeNameBcs { name })
            .collect(),
    })
    .unwrap();
    make_event(package_id, "PermissionsRevoked", bcs_bytes)
}

/// Converts a 32-byte array to the hex address format used by the membership store.
fn to_hex_address(bytes: &[u8; 32]) -> String {
    format!("0x{}", hex::encode(bytes))
}

// Tests

#[tokio::test]
async fn test_member_added_event() {
    let group_id = [0x11u8; 32];
    let member = [0x22u8; 32];

    // MemberAdded is followed by PermissionsGranted in the same checkpoint.
    // is_member() only returns true when the member has at least one permission
    let checkpoints = vec![make_checkpoint_response(
        1,
        vec![
            make_member_added_event(PACKAGE_ID, &group_id, &member),
            make_permissions_granted_event(
                PACKAGE_ID,
                &group_id,
                &member,
                vec![format!("{}::messaging::MessagingSender", PACKAGE_ID)],
            ),
        ],
    )];

    // Start the mock gRPC server
    let addr = start_mock_server(checkpoints).await;
    let mock_url = format!("http://{}", addr);

    // Create the membership store we'll verify against
    let store: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());

    // Create the service pointing at our mock server
    let config = test_config(&mock_url, PACKAGE_ID);
    let mut service = new_sync_service(&config, store.clone());

    // Run the subscription, processes mock checkpoints, then stream ends
    let result = service.run_subscription().await;
    assert!(result.is_ok());

    let group_hex = to_hex_address(&group_id);
    let member_hex = to_hex_address(&member);

    // Verify the member was added and has the granted permission
    assert!(store.is_member(&group_hex, &member_hex));
    assert!(store.has_permission(
        &group_hex,
        &member_hex,
        MessagingPermission::MessagingSender
    ));
}

#[tokio::test]
async fn test_member_removed_event() {
    let group_id = [0x11u8; 32];
    let member = [0x22u8; 32];

    // Checkpoint 1: add the member with a permission, Checkpoint 2: remove them
    let checkpoints = vec![
        make_checkpoint_response(
            1,
            vec![
                make_member_added_event(PACKAGE_ID, &group_id, &member),
                make_permissions_granted_event(
                    PACKAGE_ID,
                    &group_id,
                    &member,
                    vec![format!("{}::messaging::MessagingSender", PACKAGE_ID)],
                ),
            ],
        ),
        make_checkpoint_response(
            2,
            vec![make_member_removed_event(PACKAGE_ID, &group_id, &member)],
        ),
    ];

    let addr = start_mock_server(checkpoints).await;
    let mock_url = format!("http://{}", addr);

    let store: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
    let config = test_config(&mock_url, PACKAGE_ID);
    let mut service = new_sync_service(&config, store.clone());

    let result = service.run_subscription().await;
    assert!(result.is_ok());

    // Member should no longer be in the store
    assert!(!store.is_member(&to_hex_address(&group_id), &to_hex_address(&member)));
}

#[tokio::test]
async fn test_permissions_granted_event() {
    let group_id = [0x11u8; 32];
    let member = [0x22u8; 32];

    // First add the member, then grant permissions (grant requires member to exist)
    let checkpoints = vec![
        make_checkpoint_response(
            1,
            vec![make_member_added_event(PACKAGE_ID, &group_id, &member)],
        ),
        make_checkpoint_response(
            2,
            vec![make_permissions_granted_event(
                PACKAGE_ID,
                &group_id,
                &member,
                vec![
                    format!("{}::messaging::MessagingSender", PACKAGE_ID),
                    format!("{}::messaging::MessagingReader", PACKAGE_ID),
                ],
            )],
        ),
    ];

    let addr = start_mock_server(checkpoints).await;
    let mock_url = format!("http://{}", addr);

    let store: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
    let config = test_config(&mock_url, PACKAGE_ID);
    let mut service = new_sync_service(&config, store.clone());

    let result = service.run_subscription().await;
    assert!(result.is_ok());

    let group_hex = to_hex_address(&group_id);
    let member_hex = to_hex_address(&member);

    // Verify both permissions were granted
    assert!(store.has_permission(
        &group_hex,
        &member_hex,
        MessagingPermission::MessagingSender
    ));
    assert!(store.has_permission(
        &group_hex,
        &member_hex,
        MessagingPermission::MessagingReader
    ));
    // Permissions that were NOT granted should be absent
    assert!(!store.has_permission(
        &group_hex,
        &member_hex,
        MessagingPermission::MessagingEditor
    ));
    assert!(!store.has_permission(
        &group_hex,
        &member_hex,
        MessagingPermission::MessagingDeleter
    ));
}

#[tokio::test]
async fn test_permissions_granted_mixed_api_and_admin_caps() {
    let group_id = [0x11u8; 32];
    let member = [0x22u8; 32];

    // Mirrors grant_all_messaging_permissions(): separate events per permission type.
    // Admin/non-API caps must not produce WARN-level noise; API caps must still apply.
    let checkpoints = vec![make_checkpoint_response(
        1,
        vec![
            make_permissions_granted_event(
                PACKAGE_ID,
                &group_id,
                &member,
                vec![
                    format!("{}::messaging::MessagingSender", PACKAGE_ID),
                    format!("{}::messaging::MessagingReader", PACKAGE_ID),
                    format!("{}::messaging::MessagingEditor", PACKAGE_ID),
                    format!("{}::messaging::MessagingDeleter", PACKAGE_ID),
                ],
            ),
            make_permissions_granted_event(
                PACKAGE_ID,
                &group_id,
                &member,
                vec![format!(
                    "{}::messaging::EncryptionKeyRotator",
                    PACKAGE_ID
                )],
            ),
            make_permissions_granted_event(
                PACKAGE_ID,
                &group_id,
                &member,
                vec![format!("{}::permissioned_group::PermissionsAdmin", PACKAGE_ID)],
            ),
            make_permissions_granted_event(
                PACKAGE_ID,
                &group_id,
                &member,
                vec![format!(
                    "{}::messaging::GroupHandleAdmin",
                    PACKAGE_ID
                )],
            ),
        ],
    )];

    let addr = start_mock_server(checkpoints).await;
    let mock_url = format!("http://{}", addr);

    let store: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
    let config = test_config(&mock_url, PACKAGE_ID);
    let mut service = new_sync_service(&config, store.clone());

    let result = service.run_subscription().await;
    assert!(result.is_ok());

    let group_hex = to_hex_address(&group_id);
    let member_hex = to_hex_address(&member);

    assert!(store.has_permission(
        &group_hex,
        &member_hex,
        MessagingPermission::MessagingSender
    ));
    assert!(store.has_permission(
        &group_hex,
        &member_hex,
        MessagingPermission::MessagingReader
    ));
    assert!(store.has_permission(
        &group_hex,
        &member_hex,
        MessagingPermission::MessagingEditor
    ));
    assert!(store.has_permission(
        &group_hex,
        &member_hex,
        MessagingPermission::MessagingDeleter
    ));
}

#[tokio::test]
async fn test_permissions_revoked_event() {
    let group_id = [0x11u8; 32];
    let member = [0x22u8; 32];

    // Add member then grant two permissions then revoke one
    let checkpoints = vec![
        make_checkpoint_response(
            1,
            vec![make_member_added_event(PACKAGE_ID, &group_id, &member)],
        ),
        make_checkpoint_response(
            2,
            vec![make_permissions_granted_event(
                PACKAGE_ID,
                &group_id,
                &member,
                vec![
                    format!("{}::messaging::MessagingSender", PACKAGE_ID),
                    format!("{}::messaging::MessagingReader", PACKAGE_ID),
                ],
            )],
        ),
        make_checkpoint_response(
            3,
            vec![make_permissions_revoked_event(
                PACKAGE_ID,
                &group_id,
                &member,
                // Revoke only MessagingSender
                vec![format!("{}::messaging::MessagingSender", PACKAGE_ID)],
            )],
        ),
    ];

    let addr = start_mock_server(checkpoints).await;
    let mock_url = format!("http://{}", addr);

    let store: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
    let config = test_config(&mock_url, PACKAGE_ID);
    let mut service = new_sync_service(&config, store.clone());

    let result = service.run_subscription().await;
    assert!(result.is_ok());

    let group_hex = to_hex_address(&group_id);
    let member_hex = to_hex_address(&member);

    // MessagingSender was revoked
    assert!(!store.has_permission(
        &group_hex,
        &member_hex,
        MessagingPermission::MessagingSender
    ));
    // MessagingReader was not revoked still present
    assert!(store.has_permission(
        &group_hex,
        &member_hex,
        MessagingPermission::MessagingReader
    ));
}

#[tokio::test]
async fn test_multiple_checkpoints_with_multiple_events() {
    let group_id = [0x11u8; 32];
    let member_a = [0x22u8; 32];
    let member_b = [0x33u8; 32];

    // Two members added in separate checkpoints
    let checkpoints = vec![
        make_checkpoint_response(
            1,
            vec![make_member_added_event(PACKAGE_ID, &group_id, &member_a)],
        ),
        make_checkpoint_response(
            2,
            vec![make_member_added_event(PACKAGE_ID, &group_id, &member_b)],
        ),
        // Both get permissions in a single checkpoint (multiple events per checkpoint)
        make_checkpoint_response(
            3,
            vec![
                make_permissions_granted_event(
                    PACKAGE_ID,
                    &group_id,
                    &member_a,
                    vec![format!("{}::messaging::MessagingSender", PACKAGE_ID)],
                ),
                make_permissions_granted_event(
                    PACKAGE_ID,
                    &group_id,
                    &member_b,
                    vec![format!("{}::messaging::MessagingReader", PACKAGE_ID)],
                ),
            ],
        ),
    ];

    let addr = start_mock_server(checkpoints).await;
    let mock_url = format!("http://{}", addr);

    let store: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
    let config = test_config(&mock_url, PACKAGE_ID);
    let mut service = new_sync_service(&config, store.clone());

    let result = service.run_subscription().await;
    assert!(result.is_ok());

    let group_hex = to_hex_address(&group_id);

    // Both members exist
    assert!(store.is_member(&group_hex, &to_hex_address(&member_a)));
    assert!(store.is_member(&group_hex, &to_hex_address(&member_b)));

    // Each has the correct permission
    assert!(store.has_permission(
        &group_hex,
        &to_hex_address(&member_a),
        MessagingPermission::MessagingSender
    ));
    assert!(store.has_permission(
        &group_hex,
        &to_hex_address(&member_b),
        MessagingPermission::MessagingReader
    ));
}

#[tokio::test]
async fn test_ignores_events_from_other_packages() {
    let group_id = [0x11u8; 32];
    let member = [0x22u8; 32];
    let other_package = "0xaaaaaaaaaaaaa";

    // Event comes from a different package and should be ignored
    let checkpoints = vec![make_checkpoint_response(
        1,
        vec![make_member_added_event(other_package, &group_id, &member)],
    )];

    let addr = start_mock_server(checkpoints).await;
    let mock_url = format!("http://{}", addr);

    let store: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
    let config = test_config(&mock_url, PACKAGE_ID);
    let mut service = new_sync_service(&config, store.clone());

    let result = service.run_subscription().await;
    assert!(result.is_ok());

    // Member should not have been added since the event was from a different package
    assert!(!store.is_member(&to_hex_address(&group_id), &to_hex_address(&member)));
}

#[tokio::test]
async fn test_duplicate_cursor_is_skipped() {
    let group_id = [0x11u8; 32];
    let member_a = [0x22u8; 32];
    let member_b = [0x33u8; 32];

    // Two checkpoints with the same cursor (sequence number 1).
    // The second one should be skipped by the duplicate cursor check.
    let checkpoints = vec![
        make_checkpoint_response(
            1,
            vec![
                make_member_added_event(PACKAGE_ID, &group_id, &member_a),
                make_permissions_granted_event(
                    PACKAGE_ID,
                    &group_id,
                    &member_a,
                    vec![format!("{}::messaging::MessagingSender", PACKAGE_ID)],
                ),
            ],
        ),
        make_checkpoint_response(
            1, // Same cursor — should be skipped
            vec![
                make_member_added_event(PACKAGE_ID, &group_id, &member_b),
                make_permissions_granted_event(
                    PACKAGE_ID,
                    &group_id,
                    &member_b,
                    vec![format!("{}::messaging::MessagingSender", PACKAGE_ID)],
                ),
            ],
        ),
    ];

    let addr = start_mock_server(checkpoints).await;
    let mock_url = format!("http://{}", addr);

    let store: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
    let config = test_config(&mock_url, PACKAGE_ID);
    let mut service = new_sync_service(&config, store.clone());

    let result = service.run_subscription().await;
    assert!(result.is_ok());

    // First member was added (cursor 1, first occurrence)
    assert!(store.is_member(&to_hex_address(&group_id), &to_hex_address(&member_a)));
    // Second member was not added (duplicate cursor 1 was skipped)
    assert!(!store.is_member(&to_hex_address(&group_id), &to_hex_address(&member_b)));
}

#[tokio::test]
async fn test_permissions_granted_before_member_added_in_same_checkpoint() {
    let group_id = [0x11u8; 32];
    let member = [0x22u8; 32];

    let checkpoints = vec![make_checkpoint_response(
        1,
        vec![
            make_permissions_granted_event(
                PACKAGE_ID,
                &group_id,
                &member,
                vec![format!("{}::messaging::MessagingSender", PACKAGE_ID)],
            ),
            make_member_added_event(PACKAGE_ID, &group_id, &member),
        ],
    )];

    let addr = start_mock_server(checkpoints).await;
    let mock_url = format!("http://{}", addr);

    let store: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
    let config = test_config(&mock_url, PACKAGE_ID);
    let mut service = new_sync_service(&config, store.clone());

    let result = service.run_subscription().await;
    assert!(result.is_ok());

    let group_hex = to_hex_address(&group_id);
    let member_hex = to_hex_address(&member);
    assert!(store.has_permission(
        &group_hex,
        &member_hex,
        MessagingPermission::MessagingSender
    ));
}

#[tokio::test]
async fn test_group_create_permission_burst_in_one_checkpoint() {
    let group_id = [0x11u8; 32];
    let member = [0x22u8; 32];

    let checkpoints = vec![make_checkpoint_response(
        1,
        vec![
            make_member_added_event(PACKAGE_ID, &group_id, &member),
            make_permissions_granted_event(
                PACKAGE_ID,
                &group_id,
                &member,
                vec![format!("{}::messaging::MessagingSender", PACKAGE_ID)],
            ),
            make_permissions_granted_event(
                PACKAGE_ID,
                &group_id,
                &member,
                vec![format!("{}::messaging::MessagingReader", PACKAGE_ID)],
            ),
        ],
    )];

    let addr = start_mock_server(checkpoints).await;
    let mock_url = format!("http://{}", addr);

    let store: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
    let config = test_config(&mock_url, PACKAGE_ID);
    let mut service = new_sync_service(&config, store.clone());

    let result = service.run_subscription().await;
    assert!(result.is_ok());

    let group_hex = to_hex_address(&group_id);
    let member_hex = to_hex_address(&member);
    assert!(store.has_permission(
        &group_hex,
        &member_hex,
        MessagingPermission::MessagingSender
    ));
    assert!(store.has_permission(
        &group_hex,
        &member_hex,
        MessagingPermission::MessagingReader
    ));
}

#[tokio::test]
async fn test_checkpoint_cursor_rewind_clears_cache_and_reprocesses() {
    let group_id = [0x11u8; 32];
    let member_old = [0x22u8; 32];
    let member_new = [0x33u8; 32];

    let checkpoints = vec![
        make_checkpoint_response(
            100,
            vec![
                make_member_added_event(PACKAGE_ID, &group_id, &member_old),
                make_permissions_granted_event(
                    PACKAGE_ID,
                    &group_id,
                    &member_old,
                    vec![format!("{}::messaging::MessagingSender", PACKAGE_ID)],
                ),
            ],
        ),
        make_checkpoint_response(
            5,
            vec![
                make_member_added_event(PACKAGE_ID, &group_id, &member_new),
                make_permissions_granted_event(
                    PACKAGE_ID,
                    &group_id,
                    &member_new,
                    vec![format!("{}::messaging::MessagingSender", PACKAGE_ID)],
                ),
            ],
        ),
    ];

    let addr = start_mock_server(checkpoints).await;
    let mock_url = format!("http://{}", addr);

    let store: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
    let config = test_config(&mock_url, PACKAGE_ID);
    let mut service = new_sync_service(&config, store.clone());

    let result = service.run_subscription().await;
    assert!(result.is_ok());

    let group_hex = to_hex_address(&group_id);
    assert!(!store.is_member(
        &group_hex,
        &to_hex_address(&member_old)
    ));
    assert!(store.has_permission(
        &group_hex,
        &to_hex_address(&member_new),
        MessagingPermission::MessagingSender
    ));
}

// Group discovery user-feed events (sole publisher: MembershipSyncService)

/// BCS layout for `GroupCreated` (object::ID wrapper for group_id).
#[derive(serde::Serialize)]
struct GroupCreatedBcs {
    group_id: ObjectIdBcs,
    creator: [u8; 32],
}

#[derive(serde::Serialize)]
struct ObjectIdBcs {
    bytes: [u8; 32],
}

fn make_group_created_event(package_id: &str, group_id: &[u8; 32], creator: &[u8; 32]) -> Event {
    let bcs_bytes = bcs::to_bytes(&GroupCreatedBcs {
        group_id: ObjectIdBcs { bytes: *group_id },
        creator: *creator,
    })
    .unwrap();
    make_event(package_id, "GroupCreated", bcs_bytes)
}

#[tokio::test]
async fn test_member_added_publishes_group_discovered_invited() {
    let group_id = [0x41u8; 32];
    let member = [0x42u8; 32];

    // MemberAdded + PermissionsGranted (is_member requires >= 1 permission).
    let checkpoints = vec![make_checkpoint_response(
        1,
        vec![
            make_member_added_event(PACKAGE_ID, &group_id, &member),
            make_permissions_granted_event(
                PACKAGE_ID,
                &group_id,
                &member,
                vec![format!("{}::messaging::MessagingReader", PACKAGE_ID)],
            ),
        ],
    )];

    let addr = start_mock_server(checkpoints).await;
    let store: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
    let hub = Arc::new(RealtimeHub::new());
    // Subscribe before running — the hub drops events with no receivers.
    let mut feed_rx = hub.subscribe_user_feed();

    let config = test_config(&format!("http://{}", addr), PACKAGE_ID);
    let mut service = new_sync_service_with_hub(&config, store.clone(), hub);
    service.run_subscription().await.unwrap();

    let event = feed_rx.try_recv().expect("group.discovered event");
    match event {
        UserFeedEvent::GroupDiscovered {
            wallet,
            group_id: gid,
            reason,
        } => {
            assert_eq!(wallet, to_hex_address(&member));
            assert_eq!(gid, to_hex_address(&group_id));
            // No GroupCreated in the transaction -> invited.
            assert_eq!(reason, DiscoveryReason::Invited);
        }
        other => panic!("expected GroupDiscovered, got {:?}", other),
    }

    // Publish-after-persist: by event delivery time the store reflects the add.
    assert!(store.is_member(&to_hex_address(&group_id), &to_hex_address(&member)));
}

#[tokio::test]
async fn test_creator_member_added_publishes_group_discovered_created() {
    let group_id = [0x51u8; 32];
    let creator = [0x52u8; 32];
    let invitee = [0x53u8; 32];

    // One transaction: GroupCreated + MemberAdded(creator) + MemberAdded(invitee).
    let checkpoints = vec![make_checkpoint_response(
        1,
        vec![
            make_group_created_event(PACKAGE_ID, &group_id, &creator),
            make_member_added_event(PACKAGE_ID, &group_id, &creator),
            make_member_added_event(PACKAGE_ID, &group_id, &invitee),
        ],
    )];

    let addr = start_mock_server(checkpoints).await;
    let store: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
    let hub = Arc::new(RealtimeHub::new());
    let mut feed_rx = hub.subscribe_user_feed();

    let config = test_config(&format!("http://{}", addr), PACKAGE_ID);
    let mut service = new_sync_service_with_hub(&config, store.clone(), hub);
    service.run_subscription().await.unwrap();

    let first = feed_rx.try_recv().expect("creator discovery event");
    match first {
        UserFeedEvent::GroupDiscovered { wallet, reason, .. } => {
            assert_eq!(wallet, to_hex_address(&creator));
            assert_eq!(reason, DiscoveryReason::Created);
        }
        other => panic!("expected GroupDiscovered, got {:?}", other),
    }

    let second = feed_rx.try_recv().expect("invitee discovery event");
    match second {
        UserFeedEvent::GroupDiscovered { wallet, reason, .. } => {
            assert_eq!(wallet, to_hex_address(&invitee));
            assert_eq!(reason, DiscoveryReason::Invited);
        }
        other => panic!("expected GroupDiscovered, got {:?}", other),
    }
}

#[tokio::test]
async fn test_member_removed_publishes_group_hidden() {
    let group_id = [0x61u8; 32];
    let member = [0x62u8; 32];

    let checkpoints = vec![
        make_checkpoint_response(
            1,
            vec![make_member_added_event(PACKAGE_ID, &group_id, &member)],
        ),
        make_checkpoint_response(
            2,
            vec![make_member_removed_event(PACKAGE_ID, &group_id, &member)],
        ),
    ];

    let addr = start_mock_server(checkpoints).await;
    let store: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
    let hub = Arc::new(RealtimeHub::new());
    let mut feed_rx = hub.subscribe_user_feed();

    let config = test_config(&format!("http://{}", addr), PACKAGE_ID);
    let mut service = new_sync_service_with_hub(&config, store.clone(), hub);
    service.run_subscription().await.unwrap();

    // Drain the discovery event from checkpoint 1.
    let discovered = feed_rx.try_recv().expect("discovered event");
    assert!(matches!(discovered, UserFeedEvent::GroupDiscovered { .. }));

    let hidden = feed_rx.try_recv().expect("group.hidden event");
    match hidden {
        UserFeedEvent::GroupHidden {
            wallet,
            group_id: gid,
        } => {
            assert_eq!(wallet, to_hex_address(&member));
            assert_eq!(gid, to_hex_address(&group_id));
        }
        other => panic!("expected GroupHidden, got {:?}", other),
    }

    // Publish-after-persist: membership is already gone when the event lands.
    assert!(!store.is_member(&to_hex_address(&group_id), &to_hex_address(&member)));
}

/// `messaging::public_group` event in the same package as the groups events (test config).
fn make_public_group_event(name: &str, bcs_bytes: Vec<u8>) -> Event {
    let mut event = Event::default();
    event.event_type = Some(format!("{PACKAGE_ID}::public_group::{name}"));
    event.contents = Some(make_bcs(bcs_bytes));
    event
}

#[tokio::test]
async fn public_group_joins_skip_system_messages_and_track_counts() {
    #[derive(serde::Serialize)]
    struct Created {
        group_id: ObjectIdBcs,
        creator: [u8; 32],
        name: String,
        uuid: String,
    }
    #[derive(serde::Serialize)]
    struct Joined {
        group_id: ObjectIdBcs,
        member: [u8; 32],
        member_count: u64,
    }
    let group = [0x51u8; 32];
    let creator = [0x01u8; 32];
    let joiner = [0x02u8; 32];
    let perms = || {
        vec![
            format!("{PACKAGE_ID}::messaging::MessagingSender"),
            format!("{PACKAGE_ID}::messaging::MessagingReader"),
        ]
    };

    let checkpoints = vec![
        // Create: the creator's membership events come before PublicGroupCreated.
        make_checkpoint_response(
            1,
            vec![
                make_member_added_event(PACKAGE_ID, &group, &creator),
                make_permissions_granted_event(PACKAGE_ID, &group, &creator, perms()),
                make_public_group_event(
                    "PublicGroupCreated",
                    bcs::to_bytes(&Created {
                        group_id: ObjectIdBcs { bytes: group },
                        creator,
                        name: "Open room".into(),
                        uuid: "u".into(),
                    })
                    .unwrap(),
                ),
            ],
        ),
        make_checkpoint_response(
            2,
            vec![
                make_member_added_event(PACKAGE_ID, &group, &joiner),
                make_permissions_granted_event(PACKAGE_ID, &group, &joiner, perms()),
                make_public_group_event(
                    "PublicGroupJoined",
                    bcs::to_bytes(&Joined {
                        group_id: ObjectIdBcs { bytes: group },
                        member: joiner,
                        member_count: 2,
                    })
                    .unwrap(),
                ),
            ],
        ),
        make_checkpoint_response(3, vec![make_member_removed_event(PACKAGE_ID, &group, &joiner)]),
    ];

    let addr = start_mock_server(checkpoints).await;
    let mut config = test_config(&format!("http://{addr}"), PACKAGE_ID);
    config.messaging_package_id = PACKAGE_ID.to_string();
    let store: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
    let storage = Arc::new(InMemoryStorage::new());
    let registry = Arc::new(PublicGroupRegistry::new(Arc::new(InMemoryPublicGroupStore::new())));
    let hub = Arc::new(RealtimeHub::new());
    let mut feed = hub.subscribe_user_feed();
    let mut service =
        new_sync_service_with_parts(&config, store.clone(), hub, storage.clone(), registry.clone());
    service.run_subscription().await.unwrap();

    let group_hex = to_hex_address(&group);
    let joiner_hex = to_hex_address(&joiner);
    let public = registry.get(&group_hex).expect("public group indexed");
    assert_eq!(public.member_count, 2);
    assert!(public.is_staff(&to_hex_address(&creator)));
    assert!(!store.is_member(&group_hex, &joiner_hex), "leave still updates membership");

    let timeline = storage.get_messages_by_group(&group_hex, None, None, 100).await.unwrap();
    assert!(timeline.is_empty(), "no join/leave system messages: {timeline:?}");

    let mut joined_reason = None;
    while let Ok(event) = feed.try_recv() {
        if let UserFeedEvent::GroupDiscovered { wallet, reason, .. } = event {
            if wallet == joiner_hex {
                joined_reason = Some(reason);
            }
        }
    }
    assert_eq!(joined_reason, Some(DiscoveryReason::Joined));
}

#[tokio::test]
async fn paid_chat_writes_payment_line_above_joins_and_a_claim_line() {
    let group = [0x61u8; 32];
    let payer = [0x01u8; 32];
    let recipient = [0x02u8; 32];
    let log_event = |name: &str, bcs_bytes: Vec<u8>| {
        let mut event = Event::default();
        event.event_type = Some(format!("{PACKAGE_ID}::message_log::{name}"));
        event.contents = Some(make_bcs(bcs_bytes));
        event
    };
    let perms = || vec![format!("{PACKAGE_ID}::messaging::MessagingSender")];
    let paid = bcs::to_bytes(&(group, 0u64, payer, recipient, 5_000_000_000u64, 1u64)).unwrap();
    let claimed = |total: u64| {
        bcs::to_bytes(&(group, 0u64, recipient, total, 1u64, 1u64, total - 2, payer, payer, 2u64))
            .unwrap()
    };

    let checkpoints = vec![
        make_checkpoint_response(
            1,
            vec![
                make_member_added_event(PACKAGE_ID, &group, &payer),
                make_permissions_granted_event(PACKAGE_ID, &group, &payer, perms()),
                make_member_added_event(PACKAGE_ID, &group, &recipient),
                make_permissions_granted_event(PACKAGE_ID, &group, &recipient, perms()),
                log_event("PaidMessageSent", paid),
            ],
        ),
        make_checkpoint_response(2, vec![log_event("PaymentClaimedSettled", claimed(5_000_000_000))]),
        make_checkpoint_response(
            3,
            vec![log_event("PaymentClaimedSettledWithPlatformTreasury", claimed(7_000_000_000))],
        ),
    ];

    let addr = start_mock_server(checkpoints).await;
    let mut config = test_config(&format!("http://{addr}"), PACKAGE_ID);
    config.messaging_package_id = PACKAGE_ID.to_string();
    let store: Arc<dyn MembershipStore> = Arc::new(InMemoryMembershipStore::new());
    let storage = Arc::new(InMemoryStorage::new());
    let registry = Arc::new(PublicGroupRegistry::new(Arc::new(InMemoryPublicGroupStore::new())));
    let mut service = new_sync_service_with_parts(
        &config,
        store,
        Arc::new(RealtimeHub::new()),
        storage.clone(),
        registry,
    );
    service.run_subscription().await.unwrap();

    let group_hex = to_hex_address(&group);
    let mut timeline = storage.get_messages_by_group(&group_hex, None, None, 100).await.unwrap();
    timeline.sort_by_key(|m| m.order);
    let rows: Vec<_> = timeline
        .into_iter()
        .map(|m| {
            let wire: messaging_relayer::handlers::messages::response::MessageResponse = m.into();
            let system = wire.system.unwrap();
            (system.system_type, system.member, system.amount)
        })
        .collect();
    let (payer, recipient) = (to_hex_address(&payer), to_hex_address(&recipient));
    let row = |kind: &str, member: &String, amount: Option<&str>| {
        (kind.to_string(), member.clone(), amount.map(str::to_string))
    };
    assert_eq!(
        rows,
        vec![
            row("escrow_paid", &payer, Some("5000000000")),
            row("member_joined", &payer, None),
            row("member_joined", &recipient, None),
            row("escrow_claimed", &recipient, Some("5000000000")),
            row("escrow_claimed", &recipient, Some("7000000000")),
        ]
    );
    let activity = storage.get_group_activity(&group_hex, 3, "").await.unwrap();
    assert_eq!(activity.unread_count, 0);
}
