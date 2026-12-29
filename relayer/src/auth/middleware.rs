//! Authentication middleware for Axum.
//! Intercepts GET/POST/PUT/DELETE requests and verifies:
//! 1. Timestamp is within TTL window (replay protection)
//! 2. Signature is valid (Ed25519, Secp256k1, or Secp256r1)
//! 3. Derived MySo address matches claimed sender_address
//! 4. Sender has required permission for the action
//!
//! ## Auth Headers (all authenticated requests)
//!
//! - `X-Signature`: hex-encoded 64-byte raw signature
//! - `X-Public-Key`: hex-encoded (flag_byte || public_key_bytes)
//!
//! ## Requests with a body (POST, PUT)
//!
//! Auth fields (`group_id`, `sender_address`, `timestamp`) are in the JSON body.
//! The signed message is the raw request body bytes.
//!
//! ## Bodyless requests (GET, DELETE)
//!
//! Auth fields come from additional headers:
//! - `X-Group-Id`, `X-Sender-Address`, `X-Timestamp`

use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, Method, Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use http_body_util::BodyExt;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use super::{
    permissions::MessagingPermission,
    address_alias,
    request_sender::{parse_request_key, verify_request_sender_or_alias},
    signature::{strip_hex_prefix, validate_timestamp},
    types::{AuthContext, AuthError},
    MembershipStore,
};
use crate::config::Config;

/// Auth fields extracted from the request body (POST/PUT).
/// Signature and public_key come from headers instead.
#[derive(Debug, Deserialize)]
struct BodyAuthFields {
    group_id: String,
    sender_address: String,
    timestamp: i64,
}

#[derive(Serialize)]
struct AuthErrorResponse {
    error: String,
    code: String,
}

#[derive(Clone)]
pub struct AuthState {
    pub membership_store: Arc<dyn MembershipStore>,
    pub config: Config,
}

/// Extracts a header value as a trimmed String.
pub(crate) fn get_header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
}

pub async fn auth_middleware(
    State(state): State<AuthState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let method = request.method().clone();
    let required_permission = match method {
        Method::GET => MessagingPermission::MessagingReader,
        Method::POST => MessagingPermission::MessagingSender,
        Method::PUT => MessagingPermission::MessagingEditor,
        Method::DELETE => MessagingPermission::MessagingDeleter,
        _ => return next.run(request).await,
    };

    let (parts, body) = request.into_parts();
    let (auth_context, body_bytes) = match authenticate(&state, &parts, body, &method).await {
        Ok(authenticated) => authenticated,
        Err(response) => return response,
    };
    let group_id = auth_context
        .authorized_group
        .clone()
        .expect("authenticate sets the group");

    // 10. Check permission in membership store
    if !state
        .membership_store
        .has_permission(&group_id, &auth_context.sender_address, required_permission)
    {
        return auth_error_response(
            StatusCode::FORBIDDEN,
            AuthError::NotGroupMember {
                address: auth_context.sender_address,
                group_id,
            },
        );
    }

    // Sends are gated in `create_message` (MLS commits stay exempt there).
    if method == Method::GET {
        if let Err(err) = crate::services::agent_owner::gate_agent(
            state.membership_store.as_ref(),
            &group_id,
            &auth_context.sender_address,
        )
        .await
        {
            return axum::response::IntoResponse::into_response(err);
        }
    }

    let mut request = Request::from_parts(parts, Body::from(body_bytes));
    request.extensions_mut().insert(auth_context);
    next.run(request).await
}

/// Verifies who signed the request but not their group permissions: handlers behind it check
/// permissions themselves (public groups, where e.g. authors delete their own messages without
/// `MessagingDeleter`). `AuthContext.authorized_group` is the group the request names. A key the
/// sender lists as an on-chain alias signs for the sender here (a rotated recovery-phrase key).
pub async fn signed_request_middleware(
    State(state): State<AuthState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let method = request.method().clone();
    if !matches!(method, Method::GET | Method::POST | Method::PUT | Method::DELETE) {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let (auth_context, body_bytes) = match authenticate(&state, &parts, body, &method).await {
        Ok(authenticated) => authenticated,
        Err(response) => return response,
    };
    let mut request = Request::from_parts(parts, Body::from(body_bytes));
    request.extensions_mut().insert(auth_context);
    next.run(request).await
}

/// Steps 1–9: reads the auth headers and fields, checks the timestamp and verifies that the
/// signature belongs to `sender_address`. Returns the context and the body bytes to replay.
async fn authenticate(
    state: &AuthState,
    parts: &axum::http::request::Parts,
    body: Body,
    method: &Method,
) -> Result<(AuthContext, axum::body::Bytes), Response> {
    // 1. Extract signature from X-Signature header
    let signature_hex = match get_header(&parts.headers, "x-signature") {
        Some(v) => v,
        None => {
            return Err(error_response(
                StatusCode::UNAUTHORIZED,
                "Missing X-Signature header",
                "MISSING_SIGNATURE",
            ));
        }
    };

    // 2. Extract public key from X-Public-Key header
    let public_key_hex = match get_header(&parts.headers, "x-public-key") {
        Some(v) => v,
        None => {
            return Err(error_response(
                StatusCode::UNAUTHORIZED,
                "Missing X-Public-Key header",
                "MISSING_PUBLIC_KEY",
            ));
        }
    };

    // 3. Decode public key (first byte is the scheme flag)
    let public_key_with_flag = match hex::decode(strip_hex_prefix(&public_key_hex)) {
        Ok(bytes) => bytes,
        Err(e) => {
            return Err(auth_error_response(
                StatusCode::UNAUTHORIZED,
                AuthError::InvalidPublicKeyFormat(e.to_string()),
            ));
        }
    };

    // Scheme flag + key (Ed25519, Secp256k1, Secp256r1), or `05` for a zkLogin signature.
    let request_key = match parse_request_key(&public_key_with_flag) {
        Ok(key) => key,
        Err(e) => return Err(auth_error_response(StatusCode::UNAUTHORIZED, e)),
    };

    // 4. Decode signature from hex
    let signature_bytes = match hex::decode(strip_hex_prefix(&signature_hex)) {
        Ok(bytes) => bytes,
        Err(e) => {
            return Err(auth_error_response(
                StatusCode::UNAUTHORIZED,
                AuthError::InvalidSignatureFormat(e.to_string()),
            ));
        }
    };

    // 5. Read request body bytes
    let body_bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => {
            return Err(error_response(
                StatusCode::BAD_REQUEST,
                "Failed to read request body",
                "BODY_READ_ERROR",
            ));
        }
    };

    // 6. Extract auth fields and determine what was signed by HTTP method
    //    (not body emptiness — a GET with a stray body must not use body auth).
    //    - POST/PUT: auth fields in JSON body; signed message = raw body bytes
    //    - GET/DELETE: auth fields in headers; signed message = canonical string
    let use_body_auth = matches!(*method, Method::POST | Method::PUT);
    let (group_id, sender_address, timestamp, message_bytes) = if use_body_auth {
        let body_auth: BodyAuthFields = match serde_json::from_slice(&body_bytes) {
            Ok(fields) => fields,
            Err(e) => {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("Invalid request body: {}", e),
                    "INVALID_BODY",
                ));
            }
        };

        // Entire body is the signed message (must match client bytes exactly).
        let message = body_bytes.to_vec();
        (
            body_auth.group_id,
            body_auth.sender_address,
            body_auth.timestamp,
            message,
        )
    } else {
        let sender_address = match get_header(&parts.headers, "x-sender-address") {
            Some(v) => v,
            None => {
                return Err(error_response(
                    StatusCode::UNAUTHORIZED,
                    "Missing X-Sender-Address header",
                    "MISSING_SENDER_ADDRESS",
                ));
            }
        };
        let timestamp_str = match get_header(&parts.headers, "x-timestamp") {
            Some(v) => v,
            None => {
                return Err(error_response(
                    StatusCode::UNAUTHORIZED,
                    "Missing X-Timestamp header",
                    "MISSING_TIMESTAMP",
                ));
            }
        };
        let group_id = match get_header(&parts.headers, "x-group-id") {
            Some(v) => v,
            None => {
                return Err(error_response(
                    StatusCode::UNAUTHORIZED,
                    "Missing X-Group-Id header",
                    "MISSING_GROUP_ID",
                ));
            }
        };
        let timestamp: i64 = match timestamp_str.parse() {
            Ok(t) => t,
            Err(_) => {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    "Invalid X-Timestamp header: must be a unix timestamp",
                    "INVALID_TIMESTAMP",
                ));
            }
        };

        // Clients sign lowercase address + groupId; normalize before rebuild.
        let sender_address = sender_address.to_ascii_lowercase();
        let group_id = group_id.to_ascii_lowercase();
        let canonical = format!("{}:{}:{}", timestamp, sender_address, group_id);
        let message = canonical.into_bytes();
        (group_id, sender_address, timestamp, message)
    };

    // 7. Validate timestamp (replay protection)
    if let Err(e) = validate_timestamp(timestamp, state.config.request_ttl_seconds) {
        return Err(auth_error_response(StatusCode::UNAUTHORIZED, e));
    }

    // 8-9. Verify the signature and that it belongs to sender_address
    //      (key derivation, or a chain-verified zkLogin proof).
    let aliases = address_alias::shared();
    let verified = match verify_request_sender_or_alias(
        &message_bytes,
        &signature_bytes,
        &request_key,
        &sender_address,
        aliases,
    )
    .await
    {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("Signature verification failed: {}", e);
                return Err(auth_error_response(StatusCode::UNAUTHORIZED, e));
            }
        };

    // Normalize identities for membership + auth context (body path may be mixed-case).
    let group_id = group_id.to_ascii_lowercase();
    let sender_address = sender_address.to_ascii_lowercase();

    Ok((
        AuthContext {
            sender_address,
            public_key: verified.public_key,
            scheme: verified.scheme,
            authorized_group: Some(group_id),
            zklogin: verified.zklogin,
            multisig: verified.multisig,
        },
        body_bytes,
    ))
}

/// Creates an error response for auth failures.
pub(crate) fn auth_error_response(status: StatusCode, error: AuthError) -> Response {
    let code = match &error {
        AuthError::RequestExpired { .. } => "REQUEST_EXPIRED",
        AuthError::InvalidSignatureFormat(_) => "INVALID_SIGNATURE_FORMAT",
        AuthError::InvalidPublicKeyFormat(_) => "INVALID_PUBLIC_KEY_FORMAT",
        AuthError::SignatureVerificationFailed(_) => "SIGNATURE_VERIFICATION_FAILED",
        AuthError::AddressMismatch { .. } => "ADDRESS_MISMATCH",
        AuthError::NotGroupMember { .. } => "NOT_GROUP_MEMBER",
        AuthError::MissingSignature => "MISSING_SIGNATURE",
        AuthError::MissingPublicKey => "MISSING_PUBLIC_KEY",
        AuthError::MissingTimestamp => "MISSING_TIMESTAMP",
        AuthError::InvalidTimestamp(_) => "INVALID_TIMESTAMP",
    };

    error_response(status, &error.to_string(), code)
}

pub(crate) fn error_response(status: StatusCode, message: &str, code: &str) -> Response {
    let body = AuthErrorResponse {
        error: message.to_string(),
        code: code.to_string(),
    };

    (status, Json(body)).into_response()
}
