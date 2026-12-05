//! Response data transfer objects for the messages API.

use serde::Serialize;
use uuid::Uuid;

use crate::models::{
    Attachment, Message, MessageKind, SyncStatus, SystemMessageWire, SystemMetadataV1, SystemType,
};

/// Wire-format attachment with hex-encoded binary fields.
#[derive(Debug, Clone, Serialize)]
pub struct AttachmentResponse {
    pub storage_id: String,
    pub nonce: String,
    pub encrypted_metadata: String,
    pub metadata_nonce: String,
}

impl From<Attachment> for AttachmentResponse {
    fn from(att: Attachment) -> Self {
        Self {
            storage_id: att.storage_id,
            nonce: hex::encode(&att.nonce),
            encrypted_metadata: hex::encode(&att.encrypted_metadata),
            metadata_nonce: hex::encode(&att.metadata_nonce),
        }
    }
}

/// Response for a single message
#[derive(Debug, Clone, Serialize)]
pub struct MessageResponse {
    pub message_id: Uuid,
    pub group_id: String,
    pub order: i64,
    pub encrypted_text: String,
    pub nonce: String,
    pub key_version: i64,
    pub sender_address: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub attachments: Vec<AttachmentResponse>,
    pub is_edited: bool,
    pub is_deleted: bool,
    pub sync_status: String,
    pub quilt_patch_id: Option<String>,
    /// Hex-encoded 64-byte message signature for independent sender verification
    pub signature: String,
    /// Canonical signature payload version; legacy rows are v1.
    pub signature_version: i16,
    /// Hex-encoded sender public key (flag byte + key bytes)
    pub public_key: String,
    /// Human principal owner when the sender is a sub-agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal_owner: Option<String>,
    /// On-chain SubAgent object ID for agent senders.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_agent_id: Option<String>,
    /// Identity class: 0=human, 1=delegated AI, 2=organization.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity_class: Option<i16>,
    /// Timeline kind. Omitted for legacy clients when `text` (still always set).
    pub kind: String,
    /// Typed system event — present only when `kind == "system"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<SystemMessageWire>,
    /// Relayer-owned cleartext payment metadata (digest, status, payer). Present only for
    /// `token_transfer` and `request_payment`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

fn system_wire_from_message(msg: &Message) -> Option<SystemMessageWire> {
    if msg.kind != MessageKind::System {
        return None;
    }
    let system_type = msg.system_type?;
    let meta: SystemMetadataV1 = msg
        .metadata
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_else(|| SystemMetadataV1::new(msg.sender_wallet_addr.clone(), None));
    Some(SystemMessageWire::from_parts(system_type, &meta))
}

impl From<Message> for MessageResponse {
    fn from(msg: Message) -> Self {
        // Message is considered deleted if sync_status is DeletePending or Deleted
        let is_deleted = matches!(
            msg.sync_status,
            SyncStatus::DeletePending | SyncStatus::Deleted
        );

        let system = system_wire_from_message(&msg);
        let payment_metadata = if msg.kind.has_payment_metadata() {
            msg.metadata.clone()
        } else {
            None
        };
        let kind = msg.kind.as_str().to_string();
        // Explicit flag from update_content — never inferred from updated_at (archival bumps it).
        let is_edited = msg.is_edited && !msg.is_system();

        Self {
            message_id: msg.id,
            group_id: msg.group_id,
            order: msg.order.unwrap_or(0),
            encrypted_text: hex::encode(&msg.encrypted_msg),
            nonce: hex::encode(&msg.nonce),
            key_version: msg.key_version,
            sender_address: msg.sender_wallet_addr,
            created_at: msg.created_at.timestamp(),
            updated_at: msg.updated_at.timestamp(),
            attachments: msg.attachments.into_iter().map(Into::into).collect(),
            is_edited,
            is_deleted,
            // Expose File Storage archival state so clients can track sync progress
            sync_status: msg.sync_status.to_string(),
            quilt_patch_id: msg.quilt_patch_id,
            signature: hex::encode(&msg.signature),
            signature_version: msg.signature_version,
            public_key: hex::encode(&msg.public_key),
            principal_owner: msg.attribution.principal_owner.clone(),
            sub_agent_id: msg.attribution.sub_agent_id.clone(),
            identity_class: msg.attribution.identity_class,
            kind,
            system,
            metadata: payment_metadata,
        }
    }
}

/// Response for POST /messages
#[derive(Debug, Serialize)]
pub struct CreateMessageResponse {
    pub message_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<MessageResponse>,
}

impl CreateMessageResponse {
    pub fn of(message: &crate::models::message::Message) -> Self {
        Self {
            message_id: message.id,
            message: Some(message.clone().into()),
        }
    }
}

/// Response for GET /messages with pagination
#[derive(Debug, Serialize)]
pub struct MessagesListResponse {
    pub messages: Vec<MessageResponse>,
    #[serde(rename = "hasNext")]
    pub has_next: bool,
}

/// Generic empty response for PUT/DELETE operations
#[derive(Debug, Serialize)]
pub struct EmptyResponse {}

/// Response enum for GET /messages endpoint
/// Uses untagged to serialize as either a single message or a list
#[derive(Debug, Serialize)]
#[serde(untagged)]
#[allow(clippy::large_enum_variant)]
pub enum GetMessagesResponse {
    /// Single message response (when message_id is provided)
    Single(MessageResponse),
    /// Paginated list response
    List(MessagesListResponse),
}

#[allow(dead_code)]
fn _assert_system_type_used(_: SystemType) {}
