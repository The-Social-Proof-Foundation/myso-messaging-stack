//! Parses MySo events from the Groups SDK into domain types.
//! - Filters events by package ID
//! - Parses event type strings to identify PermissionsGranted/Revoked/MemberAdded/Removed
//! - Deserializes BCS-encoded event contents into Rust structs

use crate::auth::MessagingPermission;
use serde::Deserialize;
use myso_rpc::proto::myso::rpc::v2::Event;
use tracing::{debug, trace, warn};

/// Domain events parsed from Groups SDK MySo events
#[derive(Debug, Clone)]
pub enum GroupsEvent {
    MemberAdded {
        group_id: String,
        member: String,
    },
    MemberRemoved {
        group_id: String,
        member: String,
    },
    PermissionsGranted {
        group_id: String,
        member: String,
        permissions: Vec<MessagingPermission>,
    },
    PermissionsRevoked {
        group_id: String,
        member: String,
        permissions: Vec<MessagingPermission>,
    },
}

/// GroupCreated event for agent group detection (uses object::ID BCS layout).
#[derive(Debug, Clone)]
pub struct GroupCreatedEvent {
    pub group_id: String,
    pub creator: String,
}

/// Full metadata from messaging::AgentGroupCreated (preferred over permission-pattern stub).
#[derive(Debug, Clone)]
pub struct AgentGroupCreatedEvent {
    pub group_id: String,
    pub creator_actor: String,
    pub creator_principal: String,
    pub creator_sub_agent_id: Option<String>,
    pub creator_identity_class: u64,
    pub organization_id: Option<String>,
    pub group_name: String,
    pub group_uuid: String,
    pub created_at_ms: u64,
}

/// PermissionsGranted with full permission type names (includes PermissionsAdmin).
#[derive(Debug, Clone)]
pub struct RawPermissionsGrantedEvent {
    pub group_id: String,
    pub member: String,
    pub permissions: Vec<String>,
}

/// Paid DM escrow from `messaging::message_log::PaidMessageSent`.
#[derive(Debug, Clone)]
pub struct PaidMessageSentEvent {
    pub group_id: String,
    pub seq: u64,
    pub payer: String,
    pub recipient: String,
    pub amount: u64,
    pub created_at_ms: u64,
}

/// Escrow claim from any `messaging::message_log::PaymentClaimed*` event.
#[derive(Debug, Clone)]
pub struct EscrowClaimedEvent {
    pub group_id: String,
    pub recipient: String,
    pub amount: u64,
}

/// Wallet paid-DM policy change from `messaging::paid_messaging_policy::PaidMessagingPolicyUpdated`.
#[derive(Debug, Clone)]
pub struct PaidPolicyUpdatedEvent {
    pub wallet: String,
    pub enabled: bool,
    pub min_cost: Option<u64>,
}

/// Global paid-messaging parameters from `messaging::messaging_config::MessagingConfigUpdatedEvent`.
#[derive(Debug, Clone, Copy)]
pub struct MessagingConfigUpdatedEvent {
    pub paid_msg_platform_fee_bps: u64,
    pub paid_msg_treasury_fee_bps: u64,
    pub payment_expiration_ms: u64,
    pub min_reply_chars: u32,
    pub max_dedupe_key_bytes: u64,
}

/// Directional follow edge change from `social_contracts::social_graph::FollowEvent` /
/// `UnfollowEvent` (both share the same two-address BCS layout).
#[derive(Debug, Clone)]
pub struct FollowChangedEvent {
    pub follower: String,
    pub followee: String,
    pub following: bool,
}

/// P2P SPT transfer from `social_proof_tokens::TokenTransferredEvent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenTransferredEvent {
    pub pool_id: String,
    pub from: String,
    pub to: String,
    /// Nano-SPT transferred.
    pub amount: u64,
}

/// Spend approval lifecycle from `social_contracts::ai_credit` (social package).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiCreditApprovalEvent {
    SpendApproved {
        balance_id: String,
        agent_object_id: String,
        approval_nonce: u64,
        max_amount_mist: u64,
        expires_at_ms: u64,
        approved_by: String,
        approved_by_agent_id: Option<String>,
        organization_id: Option<String>,
        timestamp_ms: u64,
    },
    SpendApprovalRevoked {
        balance_id: String,
        agent_object_id: String,
        approval_nonce: u64,
        revoked_by: String,
        timestamp_ms: u64,
    },
    SpendApprovalConsumed {
        balance_id: String,
        agent_object_id: String,
        approval_nonce: u64,
        amount_mist: u64,
        approved_by: String,
        timestamp_ms: u64,
    },
}

impl AiCreditApprovalEvent {
    pub fn balance_id(&self) -> &str {
        match self {
            Self::SpendApproved { balance_id, .. }
            | Self::SpendApprovalRevoked { balance_id, .. }
            | Self::SpendApprovalConsumed { balance_id, .. } => balance_id,
        }
    }

    pub fn agent_object_id(&self) -> &str {
        match self {
            Self::SpendApproved { agent_object_id, .. }
            | Self::SpendApprovalRevoked { agent_object_id, .. }
            | Self::SpendApprovalConsumed { agent_object_id, .. } => agent_object_id,
        }
    }

    pub fn actor_address(&self) -> &str {
        match self {
            Self::SpendApproved { approved_by, .. }
            | Self::SpendApprovalConsumed { approved_by, .. } => approved_by,
            Self::SpendApprovalRevoked { revoked_by, .. } => revoked_by,
        }
    }

    pub fn organization_id(&self) -> Option<&str> {
        match self {
            Self::SpendApproved { organization_id, .. } => organization_id.as_deref(),
            Self::SpendApprovalRevoked { .. } | Self::SpendApprovalConsumed { .. } => None,
        }
    }

    pub fn timestamp_ms(&self) -> u64 {
        match self {
            Self::SpendApproved { timestamp_ms, .. }
            | Self::SpendApprovalRevoked { timestamp_ms, .. }
            | Self::SpendApprovalConsumed { timestamp_ms, .. } => *timestamp_ms,
        }
    }

    pub fn approval_nonce(&self) -> u64 {
        match self {
            Self::SpendApproved { approval_nonce, .. }
            | Self::SpendApprovalRevoked { approval_nonce, .. }
            | Self::SpendApprovalConsumed { approval_nonce, .. } => *approval_nonce,
        }
    }

    /// JSON merged into the workflow item payload when chain sync transitions the row.
    pub fn workflow_payload_patch(&self) -> serde_json::Value {
        match self {
            Self::SpendApproved {
                approval_nonce,
                max_amount_mist,
                expires_at_ms,
                approved_by_agent_id,
                organization_id,
                timestamp_ms,
                ..
            } => serde_json::json!({
                "chain_event": "spend_approved",
                "approval_nonce": approval_nonce,
                "max_amount_mist": max_amount_mist,
                "expires_at_ms": expires_at_ms,
                "approved_by_agent_id": approved_by_agent_id,
                "organization_id": organization_id,
                "timestamp_ms": timestamp_ms,
            }),
            Self::SpendApprovalRevoked {
                approval_nonce,
                timestamp_ms,
                ..
            } => serde_json::json!({
                "chain_event": "spend_approval_revoked",
                "approval_nonce": approval_nonce,
                "timestamp_ms": timestamp_ms,
            }),
            Self::SpendApprovalConsumed {
                approval_nonce,
                amount_mist,
                timestamp_ms,
                ..
            } => serde_json::json!({
                "chain_event": "spend_approval_consumed",
                "approval_nonce": approval_nonce,
                "amount_mist": amount_mist,
                "timestamp_ms": timestamp_ms,
            }),
        }
    }
}

/// `OrgMemoryPermissionGranted` / `OrgMemoryPermissionRevoked` from
/// `social_contracts::memory`. Consumed by chain sync to close matching
/// `memory_access_request` workflow items after an admin PTB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrgMemoryPermissionChainEvent {
    Granted {
        organization_id: String,
        account_id: String,
        group_id: String,
        member: String,
        permissions_mask: u64,
        granted_by: String,
        timestamp_ms: u64,
    },
    Revoked {
        organization_id: String,
        account_id: String,
        group_id: String,
        member: String,
        permissions_mask: u64,
        revoked_by: String,
        timestamp_ms: u64,
    },
}

impl OrgMemoryPermissionChainEvent {
    pub fn organization_id(&self) -> &str {
        match self {
            Self::Granted { organization_id, .. } | Self::Revoked { organization_id, .. } => {
                organization_id
            }
        }
    }

    pub fn member(&self) -> &str {
        match self {
            Self::Granted { member, .. } | Self::Revoked { member, .. } => member,
        }
    }

    pub fn permissions_mask(&self) -> u64 {
        match self {
            Self::Granted { permissions_mask, .. } | Self::Revoked { permissions_mask, .. } => {
                *permissions_mask
            }
        }
    }

    pub fn actor_address(&self) -> &str {
        match self {
            Self::Granted { granted_by, .. } => granted_by,
            Self::Revoked { revoked_by, .. } => revoked_by,
        }
    }

    pub fn workflow_payload_patch(&self) -> serde_json::Value {
        match self {
            Self::Granted {
                organization_id,
                account_id,
                group_id,
                member,
                permissions_mask,
                granted_by,
                timestamp_ms,
            } => serde_json::json!({
                "chain_event": "org_memory_permission_granted",
                "organization_id": organization_id,
                "account_id": account_id,
                "group_id": group_id,
                "member": member,
                "permissions_mask": permissions_mask,
                "granted_mask": permissions_mask,
                "granted_by": granted_by,
                "timestamp_ms": timestamp_ms,
            }),
            Self::Revoked {
                organization_id,
                account_id,
                group_id,
                member,
                permissions_mask,
                revoked_by,
                timestamp_ms,
            } => serde_json::json!({
                "chain_event": "org_memory_permission_revoked",
                "organization_id": organization_id,
                "account_id": account_id,
                "group_id": group_id,
                "member": member,
                "permissions_mask": permissions_mask,
                "revoked_by": revoked_by,
                "timestamp_ms": timestamp_ms,
            }),
        }
    }
}

/// Org invitation lifecycle from `social_contracts::memory` (social package).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrgInvitationChainEvent {
    Created {
        organization_id: String,
        account_id: String,
        invitee: String,
        role_name: Option<String>,
        permissions_mask: u64,
        invited_by: String,
        expires_at_ms: Option<u64>,
        timestamp_ms: u64,
    },
    Accepted {
        organization_id: String,
        account_id: String,
        group_id: String,
        invitee: String,
        role_name: Option<String>,
        permissions_mask: u64,
        granted_mask: u64,
        accepted_by: String,
        timestamp_ms: u64,
    },
    Declined {
        organization_id: String,
        account_id: String,
        invitee: String,
        declined_by: String,
        timestamp_ms: u64,
    },
}

impl OrgInvitationChainEvent {
    pub fn organization_id(&self) -> &str {
        match self {
            Self::Created { organization_id, .. }
            | Self::Accepted { organization_id, .. }
            | Self::Declined { organization_id, .. } => organization_id,
        }
    }

    pub fn account_id(&self) -> &str {
        match self {
            Self::Created { account_id, .. }
            | Self::Accepted { account_id, .. }
            | Self::Declined { account_id, .. } => account_id,
        }
    }

    pub fn invitee(&self) -> &str {
        match self {
            Self::Created { invitee, .. }
            | Self::Accepted { invitee, .. }
            | Self::Declined { invitee, .. } => invitee,
        }
    }

    pub fn actor_address(&self) -> &str {
        match self {
            Self::Created { invited_by, .. } => invited_by,
            Self::Accepted { accepted_by, .. } => accepted_by,
            Self::Declined { declined_by, .. } => declined_by,
        }
    }

    pub fn timestamp_ms(&self) -> u64 {
        match self {
            Self::Created { timestamp_ms, .. }
            | Self::Accepted { timestamp_ms, .. }
            | Self::Declined { timestamp_ms, .. } => *timestamp_ms,
        }
    }

    pub fn workflow_payload_patch(&self) -> serde_json::Value {
        match self {
            Self::Created {
                organization_id,
                account_id,
                invitee,
                role_name,
                permissions_mask,
                invited_by,
                expires_at_ms,
                timestamp_ms,
            } => serde_json::json!({
                "chain_event": "org_invitation_created",
                "organization_id": organization_id,
                "account_id": account_id,
                "invitee": invitee,
                "role_name": role_name,
                "permissions_mask": permissions_mask,
                "invited_by": invited_by,
                "expires_at_ms": expires_at_ms,
                "timestamp_ms": timestamp_ms,
            }),
            Self::Accepted {
                organization_id,
                account_id,
                group_id,
                invitee,
                role_name,
                permissions_mask,
                granted_mask,
                accepted_by,
                timestamp_ms,
            } => serde_json::json!({
                "chain_event": "org_invitation_accepted",
                "organization_id": organization_id,
                "account_id": account_id,
                "group_id": group_id,
                "invitee": invitee,
                "role_name": role_name,
                "permissions_mask": permissions_mask,
                "granted_mask": granted_mask,
                "accepted_by": accepted_by,
                "timestamp_ms": timestamp_ms,
            }),
            Self::Declined {
                organization_id,
                account_id,
                invitee,
                declined_by,
                timestamp_ms,
            } => serde_json::json!({
                "chain_event": "org_invitation_declined",
                "organization_id": organization_id,
                "account_id": account_id,
                "invitee": invitee,
                "declined_by": declined_by,
                "timestamp_ms": timestamp_ms,
            }),
        }
    }
}

#[derive(Debug, Deserialize)]
struct MemberEventBcs {
    group_id: [u8; 32],
    member: [u8; 32],
}

#[derive(Debug, Deserialize)]
struct PermissionsEventBcs {
    group_id: [u8; 32],
    member: [u8; 32],
    permissions: Vec<TypeNameBcs>,
}

#[derive(Debug, Deserialize)]
struct TypeNameBcs {
    name: String,
}

#[derive(Debug, Deserialize)]
struct BcsMoveObjectId {
    bytes: [u8; 32],
}

#[derive(Debug, Deserialize)]
struct BcsGroupCreated {
    group_id: BcsMoveObjectId,
    creator: [u8; 32],
}

#[derive(Debug, Deserialize)]
struct BcsAgentGroupCreated {
    group_id: BcsMoveObjectId,
    creator_actor: [u8; 32],
    creator_principal: [u8; 32],
    creator_sub_agent_id: Option<BcsMoveObjectId>,
    creator_identity_class: u64,
    organization_id: Option<BcsMoveObjectId>,
    group_name: String,
    group_uuid: String,
    created_at: u64,
}

#[derive(Debug, Deserialize)]
struct BcsPaidMessageSent {
    group_id: BcsMoveObjectId,
    seq: u64,
    payer: [u8; 32],
    recipient: [u8; 32],
    amount: u64,
    created_at_ms: u64,
}

/// Leading fields shared by every `PaymentClaimed*` event; the fee split that follows differs.
#[derive(Debug, Deserialize)]
struct BcsPaymentClaimedPrefix {
    group_id: BcsMoveObjectId,
    _seq: u64,
    recipient: [u8; 32],
    amount: u64,
}

const PAYMENT_CLAIMED_PREFIX_LEN: usize = 32 + 8 + 32 + 8;

#[derive(Debug, Deserialize)]
struct BcsPaidPolicyUpdated {
    wallet: [u8; 32],
    enabled: bool,
    min_cost: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct BcsMessagingConfigUpdated {
    #[allow(dead_code)]
    updated_by: [u8; 32],
    #[allow(dead_code)]
    timestamp: u64,
    paid_msg_platform_fee_bps: u64,
    paid_msg_treasury_fee_bps: u64,
    payment_expiration_ms: u64,
    min_reply_chars: u32,
    max_dedupe_key_bytes: u64,
}

#[derive(Debug, Deserialize)]
struct BcsFollowChanged {
    follower: [u8; 32],
    /// `following` on FollowEvent, `unfollowed` on UnfollowEvent — same layout.
    followee: [u8; 32],
}

#[derive(Debug, Deserialize)]
struct BcsTokenTransferred {
    pool_id: [u8; 32],
    from: [u8; 32],
    to: [u8; 32],
    amount: u64,
}

#[derive(Debug, Deserialize)]
struct BcsAiCreditSpendApproved {
    balance_id: BcsMoveObjectId,
    agent_object_id: BcsMoveObjectId,
    approval_nonce: u64,
    max_amount_mist: u64,
    expires_at_ms: u64,
    approved_by: [u8; 32],
    approved_by_agent_id: Option<BcsMoveObjectId>,
    organization_id: Option<BcsMoveObjectId>,
    timestamp_ms: u64,
}

#[derive(Debug, Deserialize)]
struct BcsAiCreditSpendApprovalRevoked {
    balance_id: BcsMoveObjectId,
    agent_object_id: BcsMoveObjectId,
    approval_nonce: u64,
    revoked_by: [u8; 32],
    timestamp_ms: u64,
}

#[derive(Debug, Deserialize)]
struct BcsAiCreditSpendApprovalConsumed {
    balance_id: BcsMoveObjectId,
    agent_object_id: BcsMoveObjectId,
    approval_nonce: u64,
    amount_mist: u64,
    approved_by: [u8; 32],
    timestamp_ms: u64,
}

#[derive(Debug, Deserialize)]
struct BcsOrgMemoryPermissionEvent {
    organization_id: BcsMoveObjectId,
    account_id: BcsMoveObjectId,
    group_id: BcsMoveObjectId,
    member: [u8; 32],
    permissions_mask: u64,
    /// `granted_by` on Granted, `revoked_by` on Revoked — same layout.
    actor: [u8; 32],
    timestamp_ms: u64,
}

#[derive(Debug, Deserialize)]
struct BcsOrgInvitationCreated {
    organization_id: BcsMoveObjectId,
    account_id: BcsMoveObjectId,
    invitee: [u8; 32],
    role_name: Option<String>,
    permissions_mask: u64,
    invited_by: [u8; 32],
    expires_at_ms: Option<u64>,
    timestamp_ms: u64,
}

#[derive(Debug, Deserialize)]
struct BcsOrgInvitationAccepted {
    organization_id: BcsMoveObjectId,
    account_id: BcsMoveObjectId,
    group_id: BcsMoveObjectId,
    invitee: [u8; 32],
    role_name: Option<String>,
    permissions_mask: u64,
    granted_mask: u64,
    accepted_by: [u8; 32],
    timestamp_ms: u64,
}

#[derive(Debug, Deserialize)]
struct BcsOrgInvitationDeclined {
    organization_id: BcsMoveObjectId,
    account_id: BcsMoveObjectId,
    invitee: [u8; 32],
    declined_by: [u8; 32],
    timestamp_ms: u64,
}

/// Returns true when the event type uses the messaging witness generic.
pub fn is_messaging_witness_event(event_type: &str) -> bool {
    event_type.contains("::messaging::Messaging>")
}

/// Parses a GroupCreated event from BCS bytes (object::ID wrapper for group_id).
pub fn parse_group_created(bcs_bytes: &[u8]) -> Option<GroupCreatedEvent> {
    let event_data: BcsGroupCreated = bcs::from_bytes(bcs_bytes)
        .map_err(|e| warn!("Failed to parse GroupCreated BCS: {}", e))
        .ok()?;

    Some(GroupCreatedEvent {
        group_id: format!("0x{}", hex::encode(event_data.group_id.bytes)),
        creator: format!("0x{}", hex::encode(event_data.creator)),
    })
}

/// Parses PermissionsGranted retaining full permission type name strings.
pub fn parse_raw_permissions_granted(bcs_bytes: &[u8]) -> Option<RawPermissionsGrantedEvent> {
    let event_data: PermissionsEventBcs = bcs::from_bytes(bcs_bytes)
        .map_err(|e| warn!("Failed to parse PermissionsGranted BCS: {}", e))
        .ok()?;

    Some(RawPermissionsGrantedEvent {
        group_id: format!("0x{}", hex::encode(event_data.group_id)),
        member: format!("0x{}", hex::encode(event_data.member)),
        permissions: event_data
            .permissions
            .into_iter()
            .map(|tn| tn.name)
            .collect(),
    })
}

/// Parses agent-detection events from a MySo event (GroupCreated, PermissionsGranted).
pub fn parse_agent_detection_event(
    event: &Event,
    groups_package_id: &str,
) -> Option<AgentDetectionEvent> {
    let event_type = event.event_type.as_ref()?;
    if !is_groups_package_event(event_type, groups_package_id) {
        return None;
    }
    if !is_messaging_witness_event(event_type) {
        return None;
    }

    let contents = event.contents.as_ref()?;
    let bcs_bytes = contents.value.as_ref()?;

    if event_type.contains("::GroupCreated<") {
        parse_group_created(bcs_bytes).map(AgentDetectionEvent::GroupCreated)
    } else if event_type.contains("::PermissionsGranted<") {
        parse_raw_permissions_granted(bcs_bytes).map(AgentDetectionEvent::PermissionsGranted)
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub enum AgentDetectionEvent {
    GroupCreated(GroupCreatedEvent),
    PermissionsGranted(RawPermissionsGrantedEvent),
}

fn format_address(bytes: [u8; 32]) -> String {
    format!("0x{}", hex::encode(bytes))
}

fn format_object_id(id: &BcsMoveObjectId) -> String {
    format!("0x{}", hex::encode(id.bytes))
}

/// Address hex without `0x` or leading zeros, so `0x2` == `0x000…0002`.
fn canonical_address(addr: &str) -> String {
    let hex = addr.trim();
    let hex = hex
        .strip_prefix("0x")
        .or_else(|| hex.strip_prefix("0X"))
        .unwrap_or(hex);
    let trimmed = hex.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

/// True when the event type (`<address>::module::Name<...>`) is defined in `package_id`.
///
/// Compares the defining address exactly after normalizing, so a short configured id
/// (`0x2`) matches the full-length form the gRPC stream reports, and `0x2` does not
/// match an unrelated package such as `0x2abc…`.
fn is_event_from_package(event_type: &str, package_id: &str) -> bool {
    let Some((address, _)) = event_type.split_once("::") else {
        return false;
    };
    canonical_address(address) == canonical_address(package_id)
}

/// Parses AgentGroupCreated from BCS bytes (messaging package event).
pub fn parse_agent_group_created_bcs(bcs_bytes: &[u8]) -> Option<AgentGroupCreatedEvent> {
    let event_data: BcsAgentGroupCreated = bcs::from_bytes(bcs_bytes)
        .map_err(|e| warn!("Failed to parse AgentGroupCreated BCS: {}", e))
        .ok()?;

    Some(AgentGroupCreatedEvent {
        group_id: format_object_id(&event_data.group_id),
        creator_actor: format_address(event_data.creator_actor),
        creator_principal: format_address(event_data.creator_principal),
        creator_sub_agent_id: event_data
            .creator_sub_agent_id
            .as_ref()
            .map(format_object_id),
        creator_identity_class: event_data.creator_identity_class,
        organization_id: event_data
            .organization_id
            .as_ref()
            .map(format_object_id),
        group_name: event_data.group_name,
        group_uuid: event_data.group_uuid,
        created_at_ms: event_data.created_at,
    })
}

/// Parses AgentGroupCreated from a MySo checkpoint event.
pub fn parse_agent_group_created_event(
    event: &Event,
    messaging_package_id: &str,
) -> Option<AgentGroupCreatedEvent> {
    let event_type = event.event_type.as_ref()?;
    if !event_type.contains("::messaging::AgentGroupCreated") {
        return None;
    }
    if !is_event_from_package(event_type, messaging_package_id) {
        return None;
    }
    let contents = event.contents.as_ref()?;
    let bcs_bytes = contents.value.as_ref()?;
    parse_agent_group_created_bcs(bcs_bytes)
}

/// Parses PaidMessageSent from BCS bytes (paid DM escrow index).
pub fn parse_paid_message_sent_bcs(bcs_bytes: &[u8]) -> Option<PaidMessageSentEvent> {
    let event_data: BcsPaidMessageSent = bcs::from_bytes(bcs_bytes)
        .map_err(|e| warn!("Failed to parse PaidMessageSent BCS: {}", e))
        .ok()?;

    Some(PaidMessageSentEvent {
        group_id: format_object_id(&event_data.group_id),
        seq: event_data.seq,
        payer: format_address(event_data.payer),
        recipient: format_address(event_data.recipient),
        amount: event_data.amount,
        created_at_ms: event_data.created_at_ms,
    })
}

/// Parses PaidMessageSent from a MySo checkpoint event (messaging package).
pub fn parse_paid_message_sent_event(
    event: &Event,
    messaging_package_id: &str,
) -> Option<PaidMessageSentEvent> {
    let event_type = event.event_type.as_ref()?;
    if !event_type.contains("::message_log::PaidMessageSent") {
        return None;
    }
    if !is_event_from_package(event_type, messaging_package_id) {
        return None;
    }
    let contents = event.contents.as_ref()?;
    let bcs_bytes = contents.value.as_ref()?;
    parse_paid_message_sent_bcs(bcs_bytes)
}

/// Parses the shared prefix of PaymentClaimed, PaymentClaimedSettled and
/// PaymentClaimedSettledWithPlatformTreasury.
pub fn parse_escrow_claimed_event(
    event: &Event,
    messaging_package_id: &str,
) -> Option<EscrowClaimedEvent> {
    let event_type = event.event_type.as_ref()?;
    if !event_type.contains("::message_log::PaymentClaimed") {
        return None;
    }
    if !is_event_from_package(event_type, messaging_package_id) {
        return None;
    }
    let prefix = event
        .contents
        .as_ref()?
        .value
        .as_ref()?
        .get(..PAYMENT_CLAIMED_PREFIX_LEN)?;
    let event_data: BcsPaymentClaimedPrefix = bcs::from_bytes(prefix)
        .map_err(|e| warn!("Failed to parse PaymentClaimed BCS: {}", e))
        .ok()?;
    Some(EscrowClaimedEvent {
        group_id: format_object_id(&event_data.group_id),
        recipient: format_address(event_data.recipient),
        amount: event_data.amount,
    })
}

/// Parses PaidMessagingPolicyUpdated from BCS bytes (gate cache refresh).
pub fn parse_paid_policy_updated_bcs(bcs_bytes: &[u8]) -> Option<PaidPolicyUpdatedEvent> {
    let event_data: BcsPaidPolicyUpdated = bcs::from_bytes(bcs_bytes)
        .map_err(|e| warn!("Failed to parse PaidMessagingPolicyUpdated BCS: {}", e))
        .ok()?;

    Some(PaidPolicyUpdatedEvent {
        wallet: format_address(event_data.wallet),
        enabled: event_data.enabled,
        min_cost: event_data.min_cost,
    })
}

/// Parses PaidMessagingPolicyUpdated from a MySo checkpoint event (messaging package).
pub fn parse_paid_policy_updated_event(
    event: &Event,
    messaging_package_id: &str,
) -> Option<PaidPolicyUpdatedEvent> {
    let event_type = event.event_type.as_ref()?;
    if !event_type.contains("::paid_messaging_policy::PaidMessagingPolicyUpdated") {
        return None;
    }
    if !is_event_from_package(event_type, messaging_package_id) {
        return None;
    }
    let contents = event.contents.as_ref()?;
    let bcs_bytes = contents.value.as_ref()?;
    parse_paid_policy_updated_bcs(bcs_bytes)
}

/// Parses MessagingConfigUpdated from BCS bytes (gate cache refresh).
pub fn parse_messaging_config_updated_bcs(
    bcs_bytes: &[u8],
) -> Option<MessagingConfigUpdatedEvent> {
    let event_data: BcsMessagingConfigUpdated = bcs::from_bytes(bcs_bytes)
        .map_err(|e| warn!("Failed to parse MessagingConfigUpdated BCS: {}", e))
        .ok()?;

    Some(MessagingConfigUpdatedEvent {
        paid_msg_platform_fee_bps: event_data.paid_msg_platform_fee_bps,
        paid_msg_treasury_fee_bps: event_data.paid_msg_treasury_fee_bps,
        payment_expiration_ms: event_data.payment_expiration_ms,
        min_reply_chars: event_data.min_reply_chars,
        max_dedupe_key_bytes: event_data.max_dedupe_key_bytes,
    })
}

/// Parses MessagingConfigUpdated from a MySo checkpoint event (messaging package).
pub fn parse_messaging_config_updated_event(
    event: &Event,
    messaging_package_id: &str,
) -> Option<MessagingConfigUpdatedEvent> {
    let event_type = event.event_type.as_ref()?;
    if !event_type.contains("::messaging_config::MessagingConfigUpdatedEvent") {
        return None;
    }
    if !is_event_from_package(event_type, messaging_package_id) {
        return None;
    }
    let contents = event.contents.as_ref()?;
    let bcs_bytes = contents.value.as_ref()?;
    parse_messaging_config_updated_bcs(bcs_bytes)
}

/// Parses FollowEvent / UnfollowEvent from a MySo checkpoint event (social package).
/// The `::` prefix in the match keeps `UnfollowEvent` from matching `FollowEvent`.
pub fn parse_follow_changed_event(
    event: &Event,
    social_package_id: &str,
) -> Option<FollowChangedEvent> {
    let event_type = event.event_type.as_ref()?;
    let following = if event_type.contains("::social_graph::FollowEvent") {
        true
    } else if event_type.contains("::social_graph::UnfollowEvent") {
        false
    } else {
        return None;
    };
    if !is_event_from_package(event_type, social_package_id) {
        return None;
    }
    let contents = event.contents.as_ref()?;
    let bcs_bytes = contents.value.as_ref()?;
    let event_data: BcsFollowChanged = bcs::from_bytes(bcs_bytes)
        .map_err(|e| warn!("Failed to parse Follow/UnfollowEvent BCS: {}", e))
        .ok()?;

    Some(FollowChangedEvent {
        follower: format_address(event_data.follower),
        followee: format_address(event_data.followee),
        following,
    })
}

/// Parses `social_proof_tokens::TokenTransferredEvent` (social package).
pub fn parse_token_transferred_event(
    event: &Event,
    social_package_id: &str,
) -> Option<TokenTransferredEvent> {
    let event_type = event.event_type.as_ref()?;
    if !event_type.contains("::social_proof_tokens::TokenTransferredEvent") {
        return None;
    }
    if !is_event_from_package(event_type, social_package_id) {
        return None;
    }
    let contents = event.contents.as_ref()?;
    let bcs_bytes = contents.value.as_ref()?;
    parse_token_transferred_bcs(bcs_bytes)
}

pub fn parse_token_transferred_bcs(bcs_bytes: &[u8]) -> Option<TokenTransferredEvent> {
    let data: BcsTokenTransferred = bcs::from_bytes(bcs_bytes)
        .map_err(|e| warn!("Failed to parse TokenTransferredEvent BCS: {}", e))
        .ok()?;
    Some(TokenTransferredEvent {
        pool_id: format_address(data.pool_id),
        from: format_address(data.from),
        to: format_address(data.to),
        amount: data.amount,
    })
}

/// Parses ai_credit spend approval lifecycle events from the social package.
pub fn parse_ai_credit_approval_event(
    event: &Event,
    social_package_id: &str,
) -> Option<AiCreditApprovalEvent> {
    let event_type = event.event_type.as_ref()?;
    if !is_event_from_package(event_type, social_package_id) {
        return None;
    }
    let contents = event.contents.as_ref()?;
    let bcs_bytes = contents.value.as_ref()?;

    if event_type.contains("::ai_credit::AiCreditSpendApproved") {
        let event_data: BcsAiCreditSpendApproved = bcs::from_bytes(bcs_bytes)
            .map_err(|e| warn!("Failed to parse AiCreditSpendApproved BCS: {}", e))
            .ok()?;
        return Some(AiCreditApprovalEvent::SpendApproved {
            balance_id: format_object_id(&event_data.balance_id),
            agent_object_id: format_object_id(&event_data.agent_object_id),
            approval_nonce: event_data.approval_nonce,
            max_amount_mist: event_data.max_amount_mist,
            expires_at_ms: event_data.expires_at_ms,
            approved_by: format_address(event_data.approved_by),
            approved_by_agent_id: event_data
                .approved_by_agent_id
                .as_ref()
                .map(format_object_id),
            organization_id: event_data
                .organization_id
                .as_ref()
                .map(format_object_id),
            timestamp_ms: event_data.timestamp_ms,
        });
    }
    if event_type.contains("::ai_credit::AiCreditSpendApprovalRevoked") {
        let event_data: BcsAiCreditSpendApprovalRevoked = bcs::from_bytes(bcs_bytes)
            .map_err(|e| warn!("Failed to parse AiCreditSpendApprovalRevoked BCS: {}", e))
            .ok()?;
        return Some(AiCreditApprovalEvent::SpendApprovalRevoked {
            balance_id: format_object_id(&event_data.balance_id),
            agent_object_id: format_object_id(&event_data.agent_object_id),
            approval_nonce: event_data.approval_nonce,
            revoked_by: format_address(event_data.revoked_by),
            timestamp_ms: event_data.timestamp_ms,
        });
    }
    if event_type.contains("::ai_credit::AiCreditSpendApprovalConsumed") {
        let event_data: BcsAiCreditSpendApprovalConsumed = bcs::from_bytes(bcs_bytes)
            .map_err(|e| warn!("Failed to parse AiCreditSpendApprovalConsumed BCS: {}", e))
            .ok()?;
        return Some(AiCreditApprovalEvent::SpendApprovalConsumed {
            balance_id: format_object_id(&event_data.balance_id),
            agent_object_id: format_object_id(&event_data.agent_object_id),
            approval_nonce: event_data.approval_nonce,
            amount_mist: event_data.amount_mist,
            approved_by: format_address(event_data.approved_by),
            timestamp_ms: event_data.timestamp_ms,
        });
    }
    None
}

/// Parses org memory permission grant/revoke events from the social package.
pub fn parse_org_memory_permission_chain_event(
    event: &Event,
    social_package_id: &str,
) -> Option<OrgMemoryPermissionChainEvent> {
    let event_type = event.event_type.as_ref()?;
    if !is_event_from_package(event_type, social_package_id) {
        return None;
    }
    let contents = event.contents.as_ref()?;
    let bcs_bytes = contents.value.as_ref()?;

    if event_type.contains("::memory::OrgMemoryPermissionGranted") {
        let event_data: BcsOrgMemoryPermissionEvent = bcs::from_bytes(bcs_bytes)
            .map_err(|e| warn!("Failed to parse OrgMemoryPermissionGranted BCS: {}", e))
            .ok()?;
        return Some(OrgMemoryPermissionChainEvent::Granted {
            organization_id: format_object_id(&event_data.organization_id),
            account_id: format_object_id(&event_data.account_id),
            group_id: format_object_id(&event_data.group_id),
            member: format_address(event_data.member),
            permissions_mask: event_data.permissions_mask,
            granted_by: format_address(event_data.actor),
            timestamp_ms: event_data.timestamp_ms,
        });
    }
    if event_type.contains("::memory::OrgMemoryPermissionRevoked") {
        let event_data: BcsOrgMemoryPermissionEvent = bcs::from_bytes(bcs_bytes)
            .map_err(|e| warn!("Failed to parse OrgMemoryPermissionRevoked BCS: {}", e))
            .ok()?;
        return Some(OrgMemoryPermissionChainEvent::Revoked {
            organization_id: format_object_id(&event_data.organization_id),
            account_id: format_object_id(&event_data.account_id),
            group_id: format_object_id(&event_data.group_id),
            member: format_address(event_data.member),
            permissions_mask: event_data.permissions_mask,
            revoked_by: format_address(event_data.actor),
            timestamp_ms: event_data.timestamp_ms,
        });
    }
    None
}

/// Parses org invitation create/accept/decline events from the social package.
pub fn parse_org_invitation_chain_event(
    event: &Event,
    social_package_id: &str,
) -> Option<OrgInvitationChainEvent> {
    let event_type = event.event_type.as_ref()?;
    if !is_event_from_package(event_type, social_package_id) {
        return None;
    }
    let contents = event.contents.as_ref()?;
    let bcs_bytes = contents.value.as_ref()?;

    if event_type.contains("::memory::OrgInvitationCreated") {
        let event_data: BcsOrgInvitationCreated = bcs::from_bytes(bcs_bytes)
            .map_err(|e| warn!("Failed to parse OrgInvitationCreated BCS: {}", e))
            .ok()?;
        return Some(OrgInvitationChainEvent::Created {
            organization_id: format_object_id(&event_data.organization_id),
            account_id: format_object_id(&event_data.account_id),
            invitee: format_address(event_data.invitee),
            role_name: event_data.role_name,
            permissions_mask: event_data.permissions_mask,
            invited_by: format_address(event_data.invited_by),
            expires_at_ms: event_data.expires_at_ms,
            timestamp_ms: event_data.timestamp_ms,
        });
    }
    if event_type.contains("::memory::OrgInvitationAccepted") {
        let event_data: BcsOrgInvitationAccepted = bcs::from_bytes(bcs_bytes)
            .map_err(|e| warn!("Failed to parse OrgInvitationAccepted BCS: {}", e))
            .ok()?;
        return Some(OrgInvitationChainEvent::Accepted {
            organization_id: format_object_id(&event_data.organization_id),
            account_id: format_object_id(&event_data.account_id),
            group_id: format_object_id(&event_data.group_id),
            invitee: format_address(event_data.invitee),
            role_name: event_data.role_name,
            permissions_mask: event_data.permissions_mask,
            granted_mask: event_data.granted_mask,
            accepted_by: format_address(event_data.accepted_by),
            timestamp_ms: event_data.timestamp_ms,
        });
    }
    if event_type.contains("::memory::OrgInvitationDeclined") {
        let event_data: BcsOrgInvitationDeclined = bcs::from_bytes(bcs_bytes)
            .map_err(|e| warn!("Failed to parse OrgInvitationDeclined BCS: {}", e))
            .ok()?;
        return Some(OrgInvitationChainEvent::Declined {
            organization_id: format_object_id(&event_data.organization_id),
            account_id: format_object_id(&event_data.account_id),
            invitee: format_address(event_data.invitee),
            declined_by: format_address(event_data.declined_by),
            timestamp_ms: event_data.timestamp_ms,
        });
    }
    None
}

fn is_groups_package_event(event_type: &str, groups_package_id: &str) -> bool {
    is_event_from_package(event_type, groups_package_id)
}

/// Parses a MySo event into a GroupsEvent if it's from our Groups SDK package.
pub fn parse_myso_event(event: &Event, groups_package_id: &str) -> Option<GroupsEvent> {
    // Get the event type string ("0x...::permissioned_group::PermissionsGranted<0x...::messaging::Messaging>")
    let event_type = event.event_type.as_ref()?;

    if !is_groups_package_event(event_type, groups_package_id) {
        return None;
    }

    debug!("Matched event from Groups SDK package: {}", event_type);

    let contents = event.contents.as_ref()?;
    let bcs_bytes = contents.value.as_ref()?;

    let result = if event_type.contains("::PermissionsGranted<") {
        parse_permissions_granted(bcs_bytes)
    } else if event_type.contains("::PermissionsRevoked<") {
        parse_permissions_revoked(bcs_bytes)
    } else if event_type.contains("::MemberAdded<") {
        parse_member_added(bcs_bytes)
    } else if event_type.contains("::MemberRemoved<") {
        parse_member_removed(bcs_bytes)
    } else {
        debug!("Unknown event type from Groups SDK: {}", event_type);
        None
    };

    if let Some(ref evt) = result {
        debug!("Successfully parsed event: {:?}", evt);
    }

    result
}

fn filter_messaging_permissions(
    permission_type_names: &[TypeNameBcs],
) -> Vec<MessagingPermission> {
    let mut permissions = Vec::new();
    for tn in permission_type_names {
        if let Some(perm) = MessagingPermission::from_type_name(&tn.name) {
            permissions.push(perm);
        } else {
            trace!(
                "Ignoring non-messaging API permission in Groups event: {}",
                tn.name
            );
        }
    }
    permissions
}

/// Parses a PermissionsGranted event from BCS bytes
fn parse_permissions_granted(bcs_bytes: &[u8]) -> Option<GroupsEvent> {
    let event_data: PermissionsEventBcs = bcs::from_bytes(bcs_bytes)
        .map_err(|e| warn!("Failed to parse PermissionsGranted BCS: {}", e))
        .ok()?;

    let group_id = format!("0x{}", hex::encode(event_data.group_id));
    let member = format!("0x{}", hex::encode(event_data.member));

    let permissions = filter_messaging_permissions(&event_data.permissions);

    Some(GroupsEvent::PermissionsGranted {
        group_id,
        member,
        permissions,
    })
}

/// Parses a PermissionsRevoked event from BCS bytes
fn parse_permissions_revoked(bcs_bytes: &[u8]) -> Option<GroupsEvent> {
    let event_data: PermissionsEventBcs = bcs::from_bytes(bcs_bytes)
        .map_err(|e| warn!("Failed to parse PermissionsRevoked BCS: {}", e))
        .ok()?;

    let group_id = format!("0x{}", hex::encode(event_data.group_id));
    let member = format!("0x{}", hex::encode(event_data.member));

    let permissions = filter_messaging_permissions(&event_data.permissions);

    Some(GroupsEvent::PermissionsRevoked {
        group_id,
        member,
        permissions,
    })
}

/// Parses a MemberAdded event from BCS bytes
fn parse_member_added(bcs_bytes: &[u8]) -> Option<GroupsEvent> {
    let event_data: MemberEventBcs = bcs::from_bytes(bcs_bytes)
        .map_err(|e| warn!("Failed to parse MemberAdded BCS: {}", e))
        .ok()?;

    let group_id = format!("0x{}", hex::encode(event_data.group_id));
    let member = format!("0x{}", hex::encode(event_data.member));

    Some(GroupsEvent::MemberAdded { group_id, member })
}

/// Parses a MemberRemoved event from BCS bytes
fn parse_member_removed(bcs_bytes: &[u8]) -> Option<GroupsEvent> {
    let event_data: MemberEventBcs = bcs::from_bytes(bcs_bytes)
        .map_err(|e| warn!("Failed to parse MemberRemoved BCS: {}", e))
        .ok()?;

    let group_id = format!("0x{}", hex::encode(event_data.group_id));
    let member = format!("0x{}", hex::encode(event_data.member));

    Some(GroupsEvent::MemberRemoved { group_id, member })
}

// === Public groups ===

/// Chain events that drive the public-group mirror (`public_group`, handle registry, metadata,
/// and `PermissionsAdmin` grants on messaging groups).
#[derive(Debug, Clone, PartialEq)]
pub enum PublicGroupChainEvent {
    Created {
        group_id: String,
        creator: String,
        name: String,
        uuid: String,
    },
    Joined {
        group_id: String,
        member: String,
        member_count: u64,
    },
    Left {
        group_id: String,
        member: String,
        member_count: u64,
    },
    Banned {
        group_id: String,
        member: String,
    },
    ModeratorUpdated {
        group_id: String,
        member: String,
        is_moderator: bool,
    },
    ConfigUpdated {
        group_id: String,
        join_mode: u8,
        slow_mode_secs: u32,
        posting_mode: u8,
        member_cap: u64,
    },
    HandleSet {
        group_id: String,
        handle: String,
    },
    HandleCleared {
        group_id: String,
    },
    NameUpdated {
        group_id: String,
        name: String,
    },
    DataUpdated {
        group_id: String,
        key: String,
        value: Option<String>,
    },
    AdminGranted {
        group_id: String,
        member: String,
    },
    AdminRevoked {
        group_id: String,
        member: String,
    },
}

impl PublicGroupChainEvent {
    pub fn group_id(&self) -> &str {
        match self {
            Self::Created { group_id, .. }
            | Self::Joined { group_id, .. }
            | Self::Left { group_id, .. }
            | Self::Banned { group_id, .. }
            | Self::ModeratorUpdated { group_id, .. }
            | Self::ConfigUpdated { group_id, .. }
            | Self::HandleSet { group_id, .. }
            | Self::HandleCleared { group_id }
            | Self::NameUpdated { group_id, .. }
            | Self::DataUpdated { group_id, .. }
            | Self::AdminGranted { group_id, .. }
            | Self::AdminRevoked { group_id, .. } => group_id,
        }
    }
}

#[derive(Debug, Deserialize)]
struct BcsPublicGroupCreated {
    group_id: BcsMoveObjectId,
    creator: [u8; 32],
    name: String,
    uuid: String,
}

#[derive(Debug, Deserialize)]
struct BcsPublicGroupMembership {
    group_id: BcsMoveObjectId,
    member: [u8; 32],
    member_count: u64,
}

#[derive(Debug, Deserialize)]
struct BcsPublicGroupBanned {
    group_id: BcsMoveObjectId,
    member: [u8; 32],
    _until_ms: u64,
    _by: [u8; 32],
}

#[derive(Debug, Deserialize)]
struct BcsPublicGroupModeratorUpdated {
    group_id: BcsMoveObjectId,
    member: [u8; 32],
    is_moderator: bool,
    _by: [u8; 32],
}

#[derive(Debug, Deserialize)]
struct BcsPublicGroupConfigUpdated {
    group_id: BcsMoveObjectId,
    join_mode: u8,
    slow_mode_secs: u32,
    posting_mode: u8,
    member_cap: u64,
    _by: [u8; 32],
}

#[derive(Debug, Deserialize)]
struct BcsGroupHandle {
    group_id: BcsMoveObjectId,
    handle: String,
}

#[derive(Debug, Deserialize)]
struct BcsGroupNameUpdated {
    group_id: BcsMoveObjectId,
    name: String,
}

#[derive(Debug, Deserialize)]
struct BcsGroupDataUpdated {
    group_id: BcsMoveObjectId,
    key: String,
    value: Option<String>,
}

fn decode<T: serde::de::DeserializeOwned>(bcs_bytes: &[u8], name: &str) -> Option<T> {
    bcs::from_bytes(bcs_bytes)
        .map_err(|e| warn!("Failed to parse {name} BCS: {e}"))
        .ok()
}

/// Parses a public-group-related event. Messaging-package events come from `public_group`,
/// `group_handle_registry` and `messaging`; admin grants come from the groups package.
pub fn parse_public_group_event(
    event: &Event,
    messaging_package_id: &str,
    groups_package_id: &str,
) -> Option<PublicGroupChainEvent> {
    let event_type = event.event_type.as_ref()?;
    let bcs_bytes = event.contents.as_ref()?.value.as_ref()?;

    let granted = event_type.contains("::PermissionsGranted<");
    if (granted || event_type.contains("::PermissionsRevoked<"))
        && is_groups_package_event(event_type, groups_package_id)
    {
        if !is_messaging_witness_event(event_type) {
            return None;
        }
        let data: PermissionsEventBcs = decode(bcs_bytes, "Permissions")?;
        if !data.permissions.iter().any(|p| p.name.ends_with("::PermissionsAdmin")) {
            return None;
        }
        let group_id = format_address(data.group_id);
        let member = format_address(data.member);
        return Some(if granted {
            PublicGroupChainEvent::AdminGranted { group_id, member }
        } else {
            PublicGroupChainEvent::AdminRevoked { group_id, member }
        });
    }

    if !is_event_from_package(event_type, messaging_package_id) {
        return None;
    }
    // `<package>::<module>::<Name>`, generics excluded.
    let mut parts = event_type.split('<').next()?.rsplit("::");
    let name = parts.next()?;
    let module = parts.next()?;

    match (module, name) {
        ("public_group", "PublicGroupCreated") => {
            let d: BcsPublicGroupCreated = decode(bcs_bytes, name)?;
            Some(PublicGroupChainEvent::Created {
                group_id: format_object_id(&d.group_id),
                creator: format_address(d.creator),
                name: d.name,
                uuid: d.uuid,
            })
        }
        ("public_group", "PublicGroupJoined") => {
            let d: BcsPublicGroupMembership = decode(bcs_bytes, name)?;
            Some(PublicGroupChainEvent::Joined {
                group_id: format_object_id(&d.group_id),
                member: format_address(d.member),
                member_count: d.member_count,
            })
        }
        ("public_group", "PublicGroupLeft") => {
            let d: BcsPublicGroupMembership = decode(bcs_bytes, name)?;
            Some(PublicGroupChainEvent::Left {
                group_id: format_object_id(&d.group_id),
                member: format_address(d.member),
                member_count: d.member_count,
            })
        }
        ("public_group", "PublicGroupMemberBanned") => {
            let d: BcsPublicGroupBanned = decode(bcs_bytes, name)?;
            Some(PublicGroupChainEvent::Banned {
                group_id: format_object_id(&d.group_id),
                member: format_address(d.member),
            })
        }
        ("public_group", "PublicGroupModeratorUpdated") => {
            let d: BcsPublicGroupModeratorUpdated = decode(bcs_bytes, name)?;
            Some(PublicGroupChainEvent::ModeratorUpdated {
                group_id: format_object_id(&d.group_id),
                member: format_address(d.member),
                is_moderator: d.is_moderator,
            })
        }
        ("public_group", "PublicGroupConfigUpdated") => {
            let d: BcsPublicGroupConfigUpdated = decode(bcs_bytes, name)?;
            Some(PublicGroupChainEvent::ConfigUpdated {
                group_id: format_object_id(&d.group_id),
                join_mode: d.join_mode,
                slow_mode_secs: d.slow_mode_secs,
                posting_mode: d.posting_mode,
                member_cap: d.member_cap,
            })
        }
        ("group_handle_registry", "GroupHandleSet") => {
            let d: BcsGroupHandle = decode(bcs_bytes, name)?;
            Some(PublicGroupChainEvent::HandleSet {
                group_id: format_object_id(&d.group_id),
                handle: d.handle,
            })
        }
        ("group_handle_registry", "GroupHandleCleared") => {
            let d: BcsGroupHandle = decode(bcs_bytes, name)?;
            Some(PublicGroupChainEvent::HandleCleared {
                group_id: format_object_id(&d.group_id),
            })
        }
        ("messaging", "GroupNameUpdated") => {
            let d: BcsGroupNameUpdated = decode(bcs_bytes, name)?;
            Some(PublicGroupChainEvent::NameUpdated {
                group_id: format_object_id(&d.group_id),
                name: d.name,
            })
        }
        ("messaging", "GroupDataUpdated") => {
            let d: BcsGroupDataUpdated = decode(bcs_bytes, name)?;
            Some(PublicGroupChainEvent::DataUpdated {
                group_id: format_object_id(&d.group_id),
                key: d.key,
                value: d.value,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn package_match_normalizes_short_and_full_addresses() {
        let full = "0x0000000000000000000000000000000000000000000000000000000000000002\
                    ::permissioned_group::MemberAdded<0x000000000000000000000000000000000000000000000000000000000000e110::messaging::Messaging>";
        let short = "0x2::permissioned_group::MemberAdded<0xe110::messaging::Messaging>";
        for pkg in ["0x2", "0x0000000000000000000000000000000000000000000000000000000000000002", "2"] {
            assert!(super::is_groups_package_event(full, pkg), "{pkg} vs full");
            assert!(super::is_groups_package_event(short, pkg), "{pkg} vs short");
        }
        assert!(!super::is_groups_package_event("0x2abc::m::E", "0x2"));
        assert!(!super::is_groups_package_event(full, "0xe110"));
        assert!(super::is_event_from_package(short.split_once('<').unwrap().1, "0x000000000000000000000000000000000000000000000000000000000000e110"));
    }

    use super::*;

    #[derive(serde::Serialize)]
    struct BcsMoveObjectId {
        bytes: [u8; 32],
    }

    #[derive(serde::Serialize)]
    struct BcsGroupCreated {
        group_id: BcsMoveObjectId,
        creator: [u8; 32],
    }

    fn event(event_type: &str, bcs_bytes: Vec<u8>) -> Event {
        let mut contents = myso_rpc::proto::myso::rpc::v2::Bcs::default();
        contents.value = Some(bcs_bytes.into());
        let mut event = Event::default();
        event.event_type = Some(event_type.to_string());
        event.contents = Some(contents);
        event
    }

    #[test]
    fn parses_public_group_created_and_config() {
        #[derive(serde::Serialize)]
        struct Created {
            group_id: BcsMoveObjectId,
            creator: [u8; 32],
            name: String,
            uuid: String,
        }
        #[derive(serde::Serialize)]
        struct Config {
            group_id: BcsMoveObjectId,
            join_mode: u8,
            slow_mode_secs: u32,
            posting_mode: u8,
            member_cap: u64,
            by: [u8; 32],
        }
        let created = event(
            "0xe110::public_group::PublicGroupCreated",
            bcs::to_bytes(&Created {
                group_id: BcsMoveObjectId { bytes: [7; 32] },
                creator: [1; 32],
                name: "Room".into(),
                uuid: "u".into(),
            })
            .unwrap(),
        );
        assert_eq!(
            parse_public_group_event(&created, "0xe110", "0x2"),
            Some(PublicGroupChainEvent::Created {
                group_id: format!("0x{}", hex::encode([7u8; 32])),
                creator: format!("0x{}", hex::encode([1u8; 32])),
                name: "Room".into(),
                uuid: "u".into(),
            })
        );
        assert_eq!(parse_public_group_event(&created, "0xbeef", "0x2"), None);

        let config = event(
            "0xe110::public_group::PublicGroupConfigUpdated",
            bcs::to_bytes(&Config {
                group_id: BcsMoveObjectId { bytes: [7; 32] },
                join_mode: 2,
                slow_mode_secs: 30,
                posting_mode: 1,
                member_cap: 100,
                by: [1; 32],
            })
            .unwrap(),
        );
        assert!(matches!(
            parse_public_group_event(&config, "0xe110", "0x2"),
            Some(PublicGroupChainEvent::ConfigUpdated { join_mode: 2, slow_mode_secs: 30, posting_mode: 1, member_cap: 100, .. })
        ));
    }

    #[test]
    fn parses_group_data_removal_and_admin_grants() {
        #[derive(serde::Serialize)]
        struct Data {
            group_id: BcsMoveObjectId,
            key: String,
            value: Option<String>,
        }
        let data = event(
            "0xe110::messaging::GroupDataUpdated",
            bcs::to_bytes(&Data {
                group_id: BcsMoveObjectId { bytes: [7; 32] },
                key: "rules".into(),
                value: None,
            })
            .unwrap(),
        );
        assert!(matches!(
            parse_public_group_event(&data, "0xe110", "0x2"),
            Some(PublicGroupChainEvent::DataUpdated { value: None, .. })
        ));

        #[derive(serde::Serialize)]
        struct TypeName {
            name: String,
        }
        #[derive(serde::Serialize)]
        struct Perms {
            group_id: [u8; 32],
            member: [u8; 32],
            permissions: Vec<TypeName>,
        }
        let bytes = |name: &str| {
            bcs::to_bytes(&Perms {
                group_id: [7; 32],
                member: [2; 32],
                permissions: vec![TypeName { name: name.into() }],
            })
            .unwrap()
        };
        let admin = event(
            "0x2::permissioned_group::PermissionsGranted<0xe110::messaging::Messaging>",
            bytes("0x2::permissioned_group::PermissionsAdmin"),
        );
        assert!(matches!(
            parse_public_group_event(&admin, "0xe110", "0x2"),
            Some(PublicGroupChainEvent::AdminGranted { .. })
        ));
        let sender = event(
            "0x2::permissioned_group::PermissionsGranted<0xe110::messaging::Messaging>",
            bytes("0xe110::messaging::MessagingSender"),
        );
        assert_eq!(parse_public_group_event(&sender, "0xe110", "0x2"), None);
    }

    #[test]
    fn parse_group_created_uses_object_id_wrapper() {
        let group_bytes = [0x11u8; 32];
        let creator_bytes = [0x22u8; 32];
        let bcs = bcs::to_bytes(&BcsGroupCreated {
            group_id: BcsMoveObjectId { bytes: group_bytes },
            creator: creator_bytes,
        })
        .unwrap();

        let parsed = parse_group_created(&bcs).expect("GroupCreated should parse");
        assert_eq!(parsed.group_id, format!("0x{}", hex::encode(group_bytes)));
        assert_eq!(parsed.creator, format!("0x{}", hex::encode(creator_bytes)));
    }

    #[test]
    fn parse_raw_permissions_granted_keeps_admin_type_name() {
        #[derive(serde::Serialize)]
        struct TypeName {
            name: String,
        }

        #[derive(serde::Serialize)]
        struct PermissionsEventBcs {
            group_id: [u8; 32],
            member: [u8; 32],
            permissions: Vec<TypeName>,
        }

        let bcs = bcs::to_bytes(&PermissionsEventBcs {
            group_id: [0x33u8; 32],
            member: [0x44u8; 32],
            permissions: vec![TypeName {
                name: "0x2::permissioned_group::PermissionsAdmin".to_string(),
            }],
        })
        .unwrap();

        let parsed = parse_raw_permissions_granted(&bcs).expect("PermissionsGranted should parse");
        assert!(parsed
            .permissions
            .iter()
            .any(|p| p.ends_with("::PermissionsAdmin")));
    }

    #[test]
    fn parse_agent_group_created_bcs_round_trip() {
        #[derive(serde::Serialize)]
        struct BcsAgentGroupCreated {
            group_id: BcsMoveObjectId,
            creator_actor: [u8; 32],
            creator_principal: [u8; 32],
            creator_sub_agent_id: Option<BcsMoveObjectId>,
            creator_identity_class: u64,
            organization_id: Option<BcsMoveObjectId>,
            group_name: String,
            group_uuid: String,
            created_at: u64,
        }

        let sub_agent = [0x55u8; 32];
        let org_id = [0x66u8; 32];
        let bcs = bcs::to_bytes(&BcsAgentGroupCreated {
            group_id: BcsMoveObjectId { bytes: [0x11u8; 32] },
            creator_actor: [0x22u8; 32],
            creator_principal: [0x33u8; 32],
            creator_sub_agent_id: Some(BcsMoveObjectId { bytes: sub_agent }),
            creator_identity_class: 1,
            organization_id: Some(BcsMoveObjectId { bytes: org_id }),
            group_name: "Support".to_string(),
            group_uuid: "uuid-1".to_string(),
            created_at: 1_700_000_000_000,
        })
        .unwrap();

        let parsed = parse_agent_group_created_bcs(&bcs).expect("AgentGroupCreated should parse");
        assert_eq!(parsed.group_name, "Support");
        assert_eq!(parsed.group_uuid, "uuid-1");
        assert_eq!(
            parsed.creator_sub_agent_id,
            Some(format!("0x{}", hex::encode(sub_agent)))
        );
        assert_eq!(
            parsed.organization_id,
            Some(format!("0x{}", hex::encode(org_id)))
        );
        assert_eq!(parsed.creator_identity_class, 1);
    }

    #[test]
    fn parse_ai_credit_spend_approved_event() {
        #[derive(serde::Serialize)]
        struct BcsApproved {
            balance_id: BcsMoveObjectId,
            agent_object_id: BcsMoveObjectId,
            approval_nonce: u64,
            max_amount_mist: u64,
            expires_at_ms: u64,
            approved_by: [u8; 32],
            approved_by_agent_id: Option<BcsMoveObjectId>,
            organization_id: Option<BcsMoveObjectId>,
            timestamp_ms: u64,
        }

        let balance = [0x11u8; 32];
        let agent = [0x22u8; 32];
        let approver = [0x33u8; 32];
        let bcs = bcs::to_bytes(&BcsApproved {
            balance_id: BcsMoveObjectId { bytes: balance },
            agent_object_id: BcsMoveObjectId { bytes: agent },
            approval_nonce: 1,
            max_amount_mist: 1_000,
            expires_at_ms: 9_999_999,
            approved_by: approver,
            approved_by_agent_id: None,
            organization_id: None,
            timestamp_ms: 1,
        })
        .unwrap();

        let mut bcs_msg = myso_rpc::proto::myso::rpc::v2::Bcs::default();
        bcs_msg.value = Some(bcs.into());
        let mut event = myso_rpc::proto::myso::rpc::v2::Event::default();
        event.event_type = Some("0x50c1::ai_credit::AiCreditSpendApproved".to_string());
        event.contents = Some(bcs_msg);

        let parsed = parse_ai_credit_approval_event(&event, "0x50c1")
            .expect("approval event should parse");
        assert_eq!(
            parsed,
            AiCreditApprovalEvent::SpendApproved {
                balance_id: format!("0x{}", hex::encode(balance)),
                agent_object_id: format!("0x{}", hex::encode(agent)),
                approval_nonce: 1,
                max_amount_mist: 1_000,
                expires_at_ms: 9_999_999,
                approved_by: format!("0x{}", hex::encode(approver)),
                approved_by_agent_id: None,
                organization_id: None,
                timestamp_ms: 1,
            }
        );
        assert_eq!(parsed.approval_nonce(), 1);
        assert_eq!(parsed.workflow_payload_patch()["max_amount_mist"], 1_000);
    }
    #[test]
    fn parses_token_transferred_event() {
        // Same layout as the Move struct: pool_id, from, to (32-byte addresses), amount (u64).
        let bcs = bcs::to_bytes(&([1u8; 32], [2u8; 32], [3u8; 32], 5u64)).unwrap();
        let mut bcs_msg = myso_rpc::proto::myso::rpc::v2::Bcs::default();
        bcs_msg.value = Some(bcs.into());
        let mut event = myso_rpc::proto::myso::rpc::v2::Event::default();
        event.event_type =
            Some("0x50c1::social_proof_tokens::TokenTransferredEvent".to_string());
        event.contents = Some(bcs_msg);

        let parsed = parse_token_transferred_event(&event, "0x50c1").expect("should parse");
        assert_eq!(parsed.from, format!("0x{}", hex::encode([2u8; 32])));
        assert_eq!(parsed.to, format!("0x{}", hex::encode([3u8; 32])));
        assert_eq!(parsed.amount, 5);
        assert!(parse_token_transferred_event(&event, "0xdead").is_none());
    }
}
