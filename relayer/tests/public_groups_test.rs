//! Public groups through the real router: ML-DSA-65 posting, signed-out reads, signature fetch,
//! moderation deletes, and the guards that keep private-group paths and classical keys out.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use base64::Engine;
use chrono::Utc;
use myso_crypto::ed25519::Ed25519PrivateKey;
use myso_crypto::mldsa65::MlDsa65PrivateKey;
use myso_crypto::{MySoRandomizedSigner, MySoSigner};
use myso_sdk_types::{PersonalMessage, SimpleSignature, UserSignature};
use serde_json::{json, Value};
use tower::ServiceExt;

use messaging_relayer::{
    auth::{AuthState, InMemoryMembershipStore, MembershipStore, MessagingPermission},
    config::Config,
    handlers::public_groups::{canonical_v3, CanonicalFields},
    server::build_router,
    services::block_check::BlockCheckService,
    services::event_parser::PublicGroupChainEvent,
    services::push::PushService,
    state::AppState,
    storage::{create_storage, StorageType},
};

const GROUP: &str = "0x00000000000000000000000000000000000000000000000000000000000000aa";

struct Signer {
    key: MlDsa65PrivateKey,
}

impl Signer {
    fn new(seed: u8) -> Self {
        Self {
            key: MlDsa65PrivateKey::new([seed; 32]),
        }
    }

    fn address(&self) -> String {
        self.key.public_key().derive_address().to_string()
    }

    /// Raw ML-DSA-65 signature and public key over `message` as a personal message.
    fn sign(&self, message: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let UserSignature::Simple(SimpleSignature::MlDsa65 {
            signature,
            public_key,
        }) = self
            .key
            .sign_personal_message_with_rng(
                &mut rand::thread_rng(),
                &PersonalMessage(Cow::Borrowed(message)),
            )
            .unwrap()
        else {
            panic!("ml-dsa-65 key signs ml-dsa-65");
        };
        (signature.inner().to_vec(), public_key.inner().to_vec())
    }
}

const REVIEW_SECRET: &str = "review-secret";

fn app() -> (Router, AppState, Arc<InMemoryMembershipStore>) {
    app_with_social_server(None)
}

/// `social_server`: base URL answering `GET /profiles/address/:address` (account age rules).
fn app_with_social_server(social_server: Option<String>) -> (Router, AppState, Arc<InMemoryMembershipStore>) {
    let config = Config {
        public_groups_enabled: true,
        internal_sync_secret: Some(REVIEW_SECRET.into()),
        ..Config::default()
    };
    app_with_config(config, social_server)
}

fn app_with_config(
    config: Config,
    social_server: Option<String>,
) -> (Router, AppState, Arc<InMemoryMembershipStore>) {
    let membership = Arc::new(InMemoryMembershipStore::new());
    let (sync_tx, _rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let mut state = AppState::new_for_tests(
        create_storage(StorageType::InMemory),
        sync_tx,
        membership.clone(),
        BlockCheckService::from_config(&config),
        PushService::from_config(&config),
    );
    state.attachment_store = Some(Arc::new(messaging_relayer::archive::MemoryObjectStore::new()));
    state.account_age = messaging_relayer::services::account_age::AccountAgeService::new(social_server);
    let auth = AuthState {
        membership_store: membership.clone(),
        config: config.clone(),
    };
    (build_router(state.clone(), auth, &config), state, membership)
}

async fn create_group(state: &AppState, creator: &str) {
    state
        .public_groups
        .apply(
            &PublicGroupChainEvent::Created {
                group_id: GROUP.into(),
                creator: creator.into(),
                name: "Rustaceans".into(),
                uuid: "u".into(),
            },
            "tx:0", &HashSet::new(),
            || 0,
            Utc::now(),
        )
        .await;
}

fn join(membership: &InMemoryMembershipStore, wallet: &str) {
    membership
        .grant_permissions(
            GROUP,
            wallet,
            vec![
                MessagingPermission::MessagingReader,
                MessagingPermission::MessagingSender,
            ],
        )
        .unwrap();
}

fn nonce() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Body for POST /v1/public-messages, with the message signature over the v3 payload.
fn post_body(signer: &Signer, text: &str) -> Value {
    post_body_as(signer, &signer.address(), text)
}

/// `post_body` for `sender`, signed by `signer` (e.g. a key the sender lists as an alias).
fn post_body_as(signer: &Signer, sender: &str, text: &str) -> Value {
    let nonce = nonce();
    let created_at_ms = Utc::now().timestamp_millis();
    let canonical = canonical_v3(&CanonicalFields {
        group_id: GROUP,
        kind: "text",
        text,
        shared_post_address: None,
        reply_to: None,
        mentions: &[],
        attachments: &[],
        nonce: &nonce,
        created_at_ms,
    });
    let (signature, _) = signer.sign(canonical.as_bytes());
    json!({
        "group_id": GROUP,
        "sender_address": sender,
        "timestamp": Utc::now().timestamp(),
        "text": text,
        "nonce": nonce,
        "created_at_ms": created_at_ms,
        "message_signature": base64::engine::general_purpose::STANDARD.encode(signature),
        "signature_version": 3,
    })
}

/// Signs the request body with the ML-DSA-65 key (request auth).
fn signed_post(signer: &Signer, path: &str, body: &Value) -> Request<Body> {
    let bytes = serde_json::to_vec(body).unwrap();
    let (signature, public_key) = signer.sign(&bytes);
    let mut flagged = vec![0x07];
    flagged.extend_from_slice(&public_key);
    Request::post(path)
        .header("content-type", "application/json")
        .header("x-signature", hex::encode(signature))
        .header("x-public-key", hex::encode(flagged))
        .body(Body::from(bytes))
        .unwrap()
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn get(path: &str) -> Request<Body> {
    Request::get(path)
        .header("x-forwarded-for", "10.0.0.1")
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
async fn member_posts_and_signed_out_reader_verifies() {
    let (app, state, membership) = app();
    let alice = Signer::new(1);
    create_group(&state, &alice.address()).await;
    join(&membership, &alice.address());

    let (status, created) = send(
        &app,
        signed_post(&alice, "/v1/public-messages", &post_body(&alice, "hello world")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["order"], 1);
    assert!(created.get("signature").is_none(), "no signature in the message wire");

    let (status, page) = send(&app, get(&format!("/v1/public-groups/{GROUP}/messages"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["messages"][0]["text"], "hello world");

    let id = created["id"].as_str().unwrap();
    let (status, sig) = send(&app, get(&format!("/v1/public-messages/{id}/signature"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(sig["scheme"], "ML-DSA-65");
    let b64 = base64::engine::general_purpose::STANDARD;
    let signature = b64.decode(sig["signature"].as_str().unwrap()).unwrap();
    let public_key = b64.decode(sig["public_key"].as_str().unwrap()).unwrap();
    assert_eq!(signature.len(), 3309);
    messaging_relayer::auth::signature::verify_signature(
        sig["canonical"].as_str().unwrap().as_bytes(),
        &signature,
        &public_key,
        messaging_relayer::auth::schemes::SignatureScheme::MlDsa65,
    )
    .expect("served signature verifies over the served canonical payload");

    let (status, group) = send(&app, get(&format!("/v1/public-groups/{GROUP}"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(group["latest_order"], 1);
}

#[tokio::test]
async fn repeated_nonce_returns_the_same_message() {
    let (app, state, membership) = app();
    let alice = Signer::new(1);
    create_group(&state, &alice.address()).await;
    join(&membership, &alice.address());

    let body = post_body(&alice, "once");
    let (first, a) = send(&app, signed_post(&alice, "/v1/public-messages", &body)).await;
    let (second, b) = send(&app, signed_post(&alice, "/v1/public-messages", &body)).await;
    assert_eq!(first, StatusCode::CREATED);
    assert_eq!(second, StatusCode::OK);
    assert_eq!(a["id"], b["id"]);
}

#[tokio::test]
async fn non_members_and_tampered_text_are_refused() {
    let (app, state, membership) = app();
    let alice = Signer::new(1);
    let bob = Signer::new(2);
    create_group(&state, &alice.address()).await;
    join(&membership, &alice.address());

    let (status, body) = send(
        &app,
        signed_post(&bob, "/v1/public-messages", &post_body(&bob, "let me in")),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "NOT_ALLOWED_TO_POST");

    let mut tampered = post_body(&alice, "original");
    tampered["text"] = json!("changed");
    let (status, _) = send(&app, signed_post(&alice, "/v1/public-messages", &tampered)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn classical_keys_cannot_post() {
    let (app, state, membership) = app();
    let ed = Ed25519PrivateKey::new([9; 32]);
    let address = ed.public_key().derive_address().to_string();
    create_group(&state, &address).await;
    join(&membership, &address);

    let body = json!({
        "group_id": GROUP,
        "sender_address": address,
        "timestamp": Utc::now().timestamp(),
        "text": "hi",
        "nonce": nonce(),
        "created_at_ms": Utc::now().timestamp_millis(),
        "message_signature": "",
        "signature_version": 3,
    });
    let bytes = serde_json::to_vec(&body).unwrap();
    let UserSignature::Simple(SimpleSignature::Ed25519 { signature, public_key }) = ed
        .sign_personal_message(&PersonalMessage(Cow::Borrowed(&bytes)))
        .unwrap()
    else {
        panic!("ed25519 key signs ed25519");
    };
    let mut flagged = vec![0x00];
    flagged.extend_from_slice(public_key.inner());
    let request = Request::post("/v1/public-messages")
        .header("content-type", "application/json")
        .header("x-signature", hex::encode(signature.inner()))
        .header("x-public-key", hex::encode(flagged))
        .body(Body::from(bytes))
        .unwrap();
    let (status, body) = send(&app, request).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "PQ_SIGNATURE_REQUIRED");
}

#[tokio::test]
async fn authors_and_moderators_delete_others_cannot() {
    let (app, state, membership) = app();
    let alice = Signer::new(1);
    let bob = Signer::new(2);
    let carol = Signer::new(3);
    create_group(&state, &alice.address()).await;
    for s in [&alice, &bob, &carol] {
        join(&membership, &s.address());
    }

    let (_, bobs) = send(
        &app,
        signed_post(&bob, "/v1/public-messages", &post_body(&bob, "bob's note")),
    )
    .await;
    let delete_body = |signer: &Signer| {
        json!({
            "group_id": GROUP,
            "sender_address": signer.address(),
            "timestamp": Utc::now().timestamp(),
            "message_id": bobs["id"],
        })
    };

    let (status, _) = send(
        &app,
        signed_post(&carol, "/v1/public-messages/delete", &delete_body(&carol)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Alice created the group, so she's staff.
    let (status, deleted) = send(
        &app,
        signed_post(&alice, "/v1/public-messages/delete", &delete_body(&alice)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deleted["deleted"], true);
    assert!(deleted["text"].is_null());

    let id = bobs["id"].as_str().unwrap();
    let (status, _) = send(&app, get(&format!("/v1/public-messages/{id}/signature"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn slow_mode_and_announcements_only() {
    let (app, state, membership) = app();
    let alice = Signer::new(1);
    let bob = Signer::new(2);
    create_group(&state, &alice.address()).await;
    join(&membership, &alice.address());
    join(&membership, &bob.address());
    state
        .public_groups
        .apply(
            &PublicGroupChainEvent::ConfigUpdated {
                group_id: GROUP.into(),
                join_mode: 0,
                slow_mode_secs: 60,
                posting_mode: 0,
                member_cap: 0,
            },
            "tx:0", &HashSet::new(),
            || 0,
            Utc::now(),
        )
        .await;

    let (status, _) = send(&app, signed_post(&bob, "/v1/public-messages", &post_body(&bob, "one"))).await;
    assert_eq!(status, StatusCode::CREATED);
    let response = app
        .clone()
        .oneshot(signed_post(&bob, "/v1/public-messages", &post_body(&bob, "two")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(response.headers().contains_key("retry-after"));

    state
        .public_groups
        .apply(
            &PublicGroupChainEvent::ConfigUpdated {
                group_id: GROUP.into(),
                join_mode: 0,
                slow_mode_secs: 0,
                posting_mode: 1,
                member_cap: 0,
            },
            "tx:0", &HashSet::new(),
            || 0,
            Utc::now(),
        )
        .await;
    let (status, body) = send(&app, signed_post(&bob, "/v1/public-messages", &post_body(&bob, "three"))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "ANNOUNCEMENTS_ONLY");
    let (status, _) = send(&app, signed_post(&alice, "/v1/public-messages", &post_body(&alice, "news"))).await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
async fn public_reads_are_not_found_when_public_groups_are_off() {
    let (app, _, _) = app_with_config(Config::default(), None);
    let by_id = format!("/v1/public-groups/{GROUP}");
    for path in ["/v1/public-groups", by_id.as_str(), "/v1/public-groups/by-handle/rust"] {
        let (status, body) = send(&app, get(path)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(body["code"], "NOT_FOUND", "{path}");
    }
}

#[tokio::test]
async fn discovery_and_unknown_groups() {
    let (app, state, _) = app();
    create_group(&state, "0xalice").await;
    state
        .public_groups
        .apply(
            &PublicGroupChainEvent::HandleSet { group_id: GROUP.into(), handle: "rust".into() },
            "tx:0", &HashSet::new(),
            || 0,
            Utc::now(),
        )
        .await;

    let (status, list) = send(&app, get("/v1/public-groups?query=rust")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["groups"][0]["handle"], "rust");
    let (status, by_handle) = send(&app, get("/v1/public-groups/by-handle/@rust")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(by_handle["group_id"], GROUP);

    let (status, _) = send(&app, get("/v1/public-groups/0xnope/messages")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(&app, get("/v1/public-groups?sort=bogus")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// Signed body for any public write; `extra` fields are merged in.
fn signed_body(signer: &Signer, extra: Value) -> Value {
    let mut body = json!({
        "group_id": GROUP,
        "sender_address": signer.address(),
        "timestamp": Utc::now().timestamp(),
    });
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    body
}

/// A post body carrying `attachments` (already-uploaded refs, in order).
fn post_with_attachments(signer: &Signer, text: &str, attachments: &[Value]) -> Value {
    use messaging_relayer::models::PublicAttachmentRef;
    let refs: Vec<PublicAttachmentRef> = attachments
        .iter()
        .map(|a| serde_json::from_value(a.clone()).unwrap())
        .collect();
    let nonce = nonce();
    let created_at_ms = Utc::now().timestamp_millis();
    let canonical = canonical_v3(&CanonicalFields {
        group_id: GROUP,
        kind: "text",
        text,
        shared_post_address: None,
        reply_to: None,
        mentions: &[],
        attachments: &refs,
        nonce: &nonce,
        created_at_ms,
    });
    let (signature, _) = signer.sign(canonical.as_bytes());
    signed_body(
        signer,
        json!({
            "text": text,
            "attachments": refs.iter().map(|r| r.id).collect::<Vec<_>>(),
            "nonce": nonce,
            "created_at_ms": created_at_ms,
            "message_signature": base64::engine::general_purpose::STANDARD.encode(signature),
            "signature_version": 3,
        }),
    )
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot-really-an-image";

#[tokio::test]
async fn attachments_upload_post_serve_and_withhold() {
    let (app, state, membership) = app();
    let alice = Signer::new(1);
    let bob = Signer::new(2);
    create_group(&state, &alice.address()).await;
    join(&membership, &alice.address());
    join(&membership, &bob.address());

    let upload = |signer: &Signer, mime: &str, data: &[u8]| {
        signed_post(
            signer,
            "/v1/public-attachments",
            &signed_body(
                signer,
                json!({ "mime_type": mime, "data": base64::engine::general_purpose::STANDARD.encode(data) }),
            ),
        )
    };
    let (status, _) = send(&app, upload(&alice, "image/png", b"<html>")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "content must match the declared type");
    let (status, attachment) = send(&app, upload(&alice, "image/png", PNG)).await;
    assert_eq!(status, StatusCode::CREATED, "{attachment}");
    assert_eq!(attachment["size"], PNG.len());

    // Bob can't post Alice's upload.
    let (status, _) = send(
        &app,
        signed_post(&bob, "/v1/public-messages", &post_with_attachments(&bob, "", &[attachment.clone()])),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, created) = send(
        &app,
        signed_post(&alice, "/v1/public-messages", &post_with_attachments(&alice, "", &[attachment.clone()])),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["attachments"][0]["hash"], attachment["hash"]);

    // An upload can only be posted once.
    let (status, _) = send(
        &app,
        signed_post(&alice, "/v1/public-messages", &post_with_attachments(&alice, "again", &[attachment.clone()])),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let id = attachment["id"].as_str().unwrap();
    let response = app
        .clone()
        .oneshot(get(&format!("/v1/public-attachments/{id}")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/png");
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&bytes[..], PNG);

    let (status, _) = send(
        &app,
        signed_post(
            &alice,
            "/v1/public-messages/delete",
            &signed_body(&alice, json!({ "message_id": created["id"] })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = send(&app, get(&format!("/v1/public-attachments/{id}"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "deleted messages stop serving their files");
}

#[tokio::test]
async fn three_reports_hide_a_message_until_review() {
    let (app, state, membership) = app();
    let author = Signer::new(1);
    let reporters = [Signer::new(2), Signer::new(3), Signer::new(4)];
    create_group(&state, "0xcreator").await;
    join(&membership, &author.address());
    for r in &reporters {
        join(&membership, &r.address());
    }
    let (_, created) = send(
        &app,
        signed_post(&author, "/v1/public-messages", &post_body(&author, "buy my coin")),
    )
    .await;
    let report = |s: &Signer| {
        signed_post(
            s,
            "/v1/public-messages/report",
            &signed_body(s, json!({ "message_id": created["id"], "reason": "spam" })),
        )
    };

    let (status, _) = send(&app, report(&author)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "can't report yourself");
    for (i, r) in reporters.iter().enumerate() {
        let (status, body) = send(&app, report(r)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["message_hidden"], i == 2);
    }
    let (_, repeat) = send(&app, report(&reporters[0])).await;
    assert_eq!(repeat["recorded"], false);

    let (_, page) = send(&app, get(&format!("/v1/public-groups/{GROUP}/messages"))).await;
    assert_eq!(page["messages"][0]["hidden"], true);
    assert!(page["messages"][0]["text"].is_null());

    let review = |path: &str, body: Option<Value>| {
        let builder = Request::builder()
            .uri(path)
            .header("x-internal-sync-secret", REVIEW_SECRET)
            .header("content-type", "application/json");
        match body {
            Some(body) => builder
                .method("POST")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
            None => builder.method("GET").body(Body::empty()).unwrap(),
        }
    };
    let (status, queue) = send(&app, review("/internal/public-reports", None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(queue.as_array().unwrap().len(), 3);

    let (status, resolved) = send(
        &app,
        review(
            "/internal/public-reports/resolve",
            Some(json!({ "group_id": GROUP, "message_id": created["id"], "action": "dismiss" })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resolved["closed"], 3);
    let (_, page) = send(&app, get(&format!("/v1/public-groups/{GROUP}/messages"))).await;
    assert_eq!(page["messages"][0]["text"], "buy my coin");

    let (status, _) = send(
        &app,
        Request::get("/internal/public-reports").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "review queue needs the service secret");
}

#[tokio::test]
async fn group_reports_hide_it_from_discovery_only() {
    let (app, state, membership) = app();
    create_group(&state, "0xcreator").await;
    // 1% of 200 members is 2 reporters; a 3rd crosses it.
    state
        .public_groups
        .apply(
            &PublicGroupChainEvent::Joined { group_id: GROUP.into(), member: "0xm".into(), member_count: 200 },
            "tx:0", &HashSet::new(),
            || 0,
            Utc::now(),
        )
        .await;
    let reporters = [Signer::new(2), Signer::new(3), Signer::new(4)];
    let mut last = Value::Null;
    for r in &reporters {
        join(&membership, &r.address());
        let (_, body) = send(
            &app,
            signed_post(
                r,
                "/v1/public-messages/report",
                &signed_body(r, json!({ "reason": "scam" })),
            ),
        )
        .await;
        last = body;
    }
    assert_eq!(last["group_hidden"], true);
    let (_, list) = send(&app, get("/v1/public-groups")).await;
    assert!(list["groups"].as_array().unwrap().is_empty(), "gone from discovery");
    let (status, _) = send(&app, get(&format!("/v1/public-groups/{GROUP}"))).await;
    assert_eq!(status, StatusCode::OK, "still reachable by link");
}

#[tokio::test]
async fn push_recipients_follow_each_members_notification_mode() {
    use messaging_relayer::handlers::public_groups::{public_push_recipients, PublicMessageResponse};
    use messaging_relayer::models::ConversationPreferencesPatch;

    let (_, state, membership) = app();
    create_group(&state, "0xstaff").await;
    for w in [
        "0xstaff",
        "0xsender",
        "0xmentioned",
        "0xparent",
        "0xfan",
        "0xmentions_only",
        "0xquiet",
        "0xoutsider_left",
    ] {
        join(&membership, w);
    }
    membership.remove_member(GROUP, "0xoutsider_left");
    for (wallet, mode) in [
        ("0xmentioned", "mentions"),
        ("0xparent", "mentions"),
        ("0xmentions_only", "mentions"),
        ("0xquiet", "none"),
    ] {
        state
            .storage
            .upsert_conversation_preferences(
                GROUP,
                wallet,
                ConversationPreferencesPatch {
                    notification_mode: Some(mode.into()),
                    receipt_mode: None,
                    hide_online_presence: None,
                    archived: None,
                },
            )
            .await
            .unwrap();
    }

    let message = PublicMessageResponse {
        id: uuid::Uuid::new_v4(),
        group_id: GROUP.into(),
        order: 1,
        sender: "0xsender".into(),
        kind: "text".into(),
        text: Some("hi".into()),
        shared_post_address: None,
        reply_to: None,
        mentions: vec!["0xmentioned".into(), "0xoutsider_left".into(), "0xsender".into()],
        attachments: vec![],
        nonce: "n".into(),
        client_created_at_ms: 0,
        created_at: Utc::now(),
        key_id: String::new(),
        deleted: false,
        hidden: false,
        reactions: Vec::new(),
    };
    let mut targets = public_push_recipients(&state, &message, Some("0xparent"), false).await;
    targets.sort();
    assert_eq!(
        targets,
        vec!["0xfan", "0xmentioned", "0xparent", "0xstaff"],
        "no preference = every message; mentions-only when addressed; none never"
    );

    let mut all = public_push_recipients(&state, &message, None, true).await;
    all.sort();
    assert_eq!(
        all,
        vec!["0xfan", "0xmentioned", "0xmentions_only", "0xparent", "0xquiet", "0xstaff"]
    );
}

#[tokio::test]
async fn addressed_count_covers_mentions_and_replies_after_the_read_position() {
    use messaging_relayer::models::{PublicMessage, PublicMessageSignature};

    let me = format!("0x{}", "a".repeat(64));
    let other = format!("0x{}", "b".repeat(64));
    let (app, state, _) = app();
    create_group(&state, "0xcreator").await;
    let store = state.public_groups.store();
    let insert = |sender: &str, mentions: Vec<String>, reply_to: Option<uuid::Uuid>| {
        let message = PublicMessage {
            id: uuid::Uuid::new_v4(),
            group_id: GROUP.into(),
            seq: 0,
            sender: sender.into(),
            kind: "text".into(),
            text: "hi".into(),
            shared_post_address: None,
            reply_to,
            mentions,
            nonce: nonce(),
            client_created_at_ms: 0,
            key_id: vec![1; 32],
            created_at: Utc::now(),
            deleted_at: None,
            deleted_by: None,
            hidden_at: None,
            attachments: vec![],
        };
        let store = store.clone();
        async move {
            store
                .insert_message(
                    message,
                    PublicMessageSignature {
                        signature: vec![0; 3309],
                        public_key: vec![0; 1952],
                        multisig_public_key: None,
                        member_index: None,
                    },
                )
                .await
                .unwrap()
                .message
        }
    };
    let mine = insert(&me, vec![], None).await;
    insert(&other, vec![me.clone()], None).await;
    insert(&other, vec![], Some(mine.id)).await;
    insert(&other, vec![], None).await;
    insert(&me, vec![me.clone()], None).await;
    let mention_after = insert(&other, vec![me.clone()], None).await;

    let count = |after: i64| {
        let app = app.clone();
        let me = me.clone();
        async move {
            let (status, body) = send(
                &app,
                get(&format!("/v1/public-groups/{GROUP}/addressed/{me}?after_order={after}")),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            body["count"].as_i64().unwrap()
        }
    };
    assert_eq!(count(0).await, 3, "mention, reply and later mention; not own or unrelated");
    assert_eq!(count(3).await, 1);
    assert_eq!(count(mention_after.seq).await, 0);
}

/// Serves `{created_at}` for `GET /profiles/address/:address`; unknown wallets 404.
async fn fake_social_server(ages_ms: Vec<(String, i64)>) -> String {
    use axum::{extract::Path, routing::get as get_route};
    let app = Router::new().route(
        "/profiles/address/:address",
        get_route(move |Path(address): Path<String>| {
            let ages = ages_ms.clone();
            async move {
                match ages.iter().find(|(w, _)| w.eq_ignore_ascii_case(&address)) {
                    Some((_, age)) => (
                        StatusCode::OK,
                        axum::Json(json!({ "created_at": Utc::now().timestamp_millis() - age })),
                    ),
                    None => (StatusCode::NOT_FOUND, axum::Json(json!({}))),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn new_accounts_cant_link_or_post_fast() {
    let day = 86_400_000;
    let newbie = Signer::new(5);
    let week_old = Signer::new(6);
    let veteran = Signer::new(7);
    let social = fake_social_server(vec![
        (newbie.address(), 60_000),
        (week_old.address(), 3 * day),
        (veteran.address(), 30 * day),
    ])
    .await;
    let (app, state, membership) = app_with_social_server(Some(social));
    create_group(&state, "0xcreator").await;
    for s in [&newbie, &week_old, &veteran] {
        join(&membership, &s.address());
    }
    state
        .public_groups
        .apply(
            &PublicGroupChainEvent::DataUpdated {
                group_id: GROUP.into(),
                key: "link_allowlist".into(),
                value: Some("docs.rs".into()),
            },
            "tx:0", &HashSet::new(),
            || 0,
            Utc::now(),
        )
        .await;

    let post = |s: &Signer, text: &str| signed_post(s, "/v1/public-messages", &post_body(s, text));
    let (status, body) = send(&app, post(&week_old, "see https://scam.xyz")).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::FORBIDDEN, Some("LINKS_NOT_ALLOWED_YET")));
    let (status, _) = send(&app, post(&week_old, "see https://docs.rs/serde")).await;
    assert_eq!(status, StatusCode::CREATED, "allowlisted domains are fine");
    let (status, _) = send(&app, post(&veteran, "see https://scam.xyz")).await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _) = send(&app, post(&newbie, "hello")).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = send(&app, post(&newbie, "again")).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("NEW_ACCOUNT_SLOW")));
}

#[tokio::test]
async fn membership_standing_for_one_wallet() {
    let (app, state, membership) = app();
    let alice = Signer::new(1);
    create_group(&state, &alice.address()).await;
    join(&membership, &alice.address());
    membership
        .grant_permissions(GROUP, "0x00000000000000000000000000000000000000000000000000000000000000bb", vec![MessagingPermission::MessagingReader])
        .unwrap();

    let (status, me) = send(&app, get(&format!("/v1/public-groups/{GROUP}/members/{}", alice.address()))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        me,
        json!({ "member": true, "can_post": true, "muted": false, "staff": true, "admin": true, "moderator": false, "can_delete": true })
    );
    let (_, muted) = send(&app, get(&format!("/v1/public-groups/{GROUP}/members/0xbb"))).await;
    assert_eq!(muted["muted"], true);
    let (_, stranger) = send(&app, get(&format!("/v1/public-groups/{GROUP}/members/0xcc"))).await;
    assert_eq!(stranger["member"], false);
}

/// Wallet-signed GET (`{timestamp}:{sender}`), as for `/v1/users/*` routes.
fn wallet_get(signer: &Signer, path: &str) -> Request<Body> {
    let timestamp = Utc::now().timestamp();
    let address = signer.address().to_lowercase();
    let (signature, public_key) = signer.sign(format!("{timestamp}:{address}").as_bytes());
    let mut flagged = vec![0x07];
    flagged.extend_from_slice(&public_key);
    Request::get(path)
        .header("x-signature", hex::encode(signature))
        .header("x-public-key", hex::encode(flagged))
        .header("x-sender-address", address)
        .header("x-timestamp", timestamp.to_string())
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
async fn joined_public_groups_are_listed_apart_from_encrypted_chats() {
    let (app, state, membership) = app();
    let alice = Signer::new(1);
    create_group(&state, &alice.address()).await;
    join(&membership, &alice.address());
    let private = "0x00000000000000000000000000000000000000000000000000000000000000cc";
    membership
        .grant_permissions(private, &alice.address(), vec![MessagingPermission::MessagingReader])
        .unwrap();

    let (status, joined) = send(&app, wallet_get(&alice, "/v1/users/public-groups")).await;
    assert_eq!(status, StatusCode::OK, "{joined}");
    assert_eq!(joined.as_array().unwrap().len(), 1);
    assert_eq!(joined[0]["group_id"], GROUP);

    let (status, chats) = send(&app, wallet_get(&alice, "/v1/member-conversations")).await;
    assert_eq!(status, StatusCode::OK, "{chats}");
    assert_eq!(chats["group_ids"], json!([private]));
}

fn internal_post(path: &str, body: Value) -> Request<Body> {
    Request::post(path)
        .header("x-internal-sync-secret", REVIEW_SECRET)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap()
}

#[tokio::test]
async fn moderation_hides_and_restores_a_message_and_queues_the_digest() {
    let (app, state, membership) = app();
    let author = Signer::new(1);
    create_group(&state, "0xcreator").await;
    join(&membership, &author.address());
    let (_, created) = send(
        &app,
        signed_post(&author, "/v1/public-messages", &post_body(&author, "bad words")),
    )
    .await;

    let (status, hidden) = send(
        &app,
        internal_post(
            "/internal/public-messages/hide",
            json!({ "message_id": created["id"], "hidden": true, "rule": "Hate", "poster_label": "Ann Lee @ann" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{hidden}");
    assert_eq!(hidden["hidden"], true);
    assert_eq!(hidden["sender"], author.address());
    let (_, page) = send(&app, get(&format!("/v1/public-groups/{GROUP}/messages"))).await;
    assert_eq!(page["messages"][0]["hidden"], true);
    assert!(page["messages"][0]["text"].is_null());

    let (status, _) = send(
        &app,
        internal_post(
            "/internal/public-messages/hide",
            json!({ "message_id": created["id"], "hidden": false }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, page) = send(&app, get(&format!("/v1/public-groups/{GROUP}/messages"))).await;
    assert_eq!(page["messages"][0]["text"], "bad words");
    let store = state.public_groups.store();
    assert!(store.take_undigested_removals().await.unwrap().is_empty(), "restored removals leave the digest");

    send(
        &app,
        internal_post(
            "/internal/public-messages/hide",
            json!({ "message_id": created["id"], "hidden": true, "rule": "Hate", "poster_label": "Ann Lee @ann" }),
        ),
    )
    .await;
    let removals = store.take_undigested_removals().await.unwrap();
    assert_eq!(removals.len(), 1);
    assert_eq!(removals[0].rule, "Hate");
    assert!(store.take_undigested_removals().await.unwrap().is_empty(), "each removal goes out once");

    let (status, _) = send(
        &app,
        Request::post("/internal/public-messages/hide")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "message_id": created["id"], "hidden": true }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "needs the service secret");
}

#[tokio::test]
async fn muted_wallets_wait_and_banned_wallets_cannot_post() {
    let (app, state, membership) = app();
    let author = Signer::new(1);
    create_group(&state, "0xcreator").await;
    join(&membership, &author.address());
    let wallet = author.address();

    let until = Utc::now() + chrono::Duration::hours(24);
    let (status, muted) = send(
        &app,
        internal_post(
            "/internal/public-restrictions",
            json!({ "wallet": wallet, "kind": "muted", "until": until }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{muted}");
    assert_eq!(muted["kind"], "muted");
    let (status, body) = send(
        &app,
        signed_post(&author, "/v1/public-messages", &post_body(&author, "hi")),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "PUBLIC_MUTED");
    assert!(body["error"].as_str().unwrap().ends_with("in 24h"), "{body}");

    state
        .public_groups
        .store()
        .set_restriction(messaging_relayer::models::PublicRestriction {
            wallet: wallet.clone(),
            kind: "muted".into(),
            until: Some(Utc::now() - chrono::Duration::minutes(1)),
            reason: None,
            created_at: Utc::now(),
        })
        .await
        .unwrap();
    let (status, _) = send(
        &app,
        signed_post(&author, "/v1/public-messages", &post_body(&author, "back again")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "an expired mute lets them post");

    send(
        &app,
        internal_post("/internal/public-restrictions", json!({ "wallet": wallet, "kind": "banned" })),
    )
    .await;
    let (_, still_banned) = send(
        &app,
        internal_post(
            "/internal/public-restrictions",
            json!({ "wallet": wallet, "kind": "muted", "until": until }),
        ),
    )
    .await;
    assert_eq!(still_banned["kind"], "banned", "a mute never shortens a ban");
    let (status, body) = send(
        &app,
        signed_post(&author, "/v1/public-messages", &post_body(&author, "hi")),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "PUBLIC_BANNED");

    let (_, lifted) = send(
        &app,
        internal_post("/internal/public-restrictions", json!({ "wallet": wallet, "kind": "none" })),
    )
    .await;
    assert_eq!(lifted["kind"], "none");
    let (status, _) = send(
        &app,
        signed_post(&author, "/v1/public-messages", &post_body(&author, "hi again")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
async fn taken_down_groups_leave_explore_and_stop_serving() {
    let (app, state, membership) = app();
    let author = Signer::new(1);
    create_group(&state, "0xcreator").await;
    join(&membership, &author.address());

    let (status, group) = send(
        &app,
        internal_post("/internal/public-groups/takedown", json!({ "group_id": GROUP, "taken_down": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    assert_eq!(group["taken_down"], true);

    let (_, list) = send(&app, get("/v1/public-groups")).await;
    assert!(list["groups"].as_array().unwrap().is_empty());
    let (status, detail) = send(&app, get(&format!("/v1/public-groups/{GROUP}"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["taken_down"], true);
    let (status, body) = send(&app, get(&format!("/v1/public-groups/{GROUP}/messages"))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "GROUP_REMOVED");
    let (status, body) = send(
        &app,
        signed_post(&author, "/v1/public-messages", &post_body(&author, "hello")),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "GROUP_REMOVED");

    send(
        &app,
        internal_post("/internal/public-groups/takedown", json!({ "group_id": GROUP, "taken_down": false })),
    )
    .await;
    let (_, list) = send(&app, get("/v1/public-groups")).await;
    assert_eq!(list["groups"].as_array().unwrap().len(), 1);
}

#[test]
fn digest_summary_names_rule_and_poster_not_content() {
    use messaging_relayer::handlers::public_groups::moderation_digest_summary;
    use messaging_relayer::models::PublicRemoval;
    let removal = |rule: &str, label: Option<&str>| PublicRemoval {
        message_id: uuid::Uuid::new_v4(),
        group_id: GROUP.into(),
        sender: "0x1234567890abcdef".into(),
        poster_label: label.map(str::to_string),
        rule: rule.into(),
        removed_at: Utc::now(),
    };
    let summary = moderation_digest_summary(&[
        removal("Spam", Some("Ann Lee @ann")),
        removal("Spam", Some("Ann Lee @ann")),
        removal("Hate", None),
    ]);
    assert_eq!(summary, "3 messages removed: Spam by Ann Lee @ann (2), Hate by 0x1234…cdef");
    assert_eq!(
        moderation_digest_summary(&[removal("Spam", Some("Bo @bo"))]),
        "1 message removed: Spam by Bo @bo"
    );
}

#[test]
fn short_duration_rounds_up() {
    use messaging_relayer::handlers::public_groups::short_duration;
    assert_eq!(short_duration(chrono::Duration::hours(24)), "24h");
    assert_eq!(short_duration(chrono::Duration::minutes(61)), "2h");
    assert_eq!(short_duration(chrono::Duration::minutes(45)), "45m");
    assert_eq!(short_duration(chrono::Duration::seconds(5)), "1m");
}

const ALIASED_ACCOUNT: &str = "0x00000000000000000000000000000000000000000000000000000000000c0ffe";

struct ListedAliases(Vec<String>);

#[async_trait::async_trait]
impl messaging_relayer::auth::address_alias::AliasLookup for ListedAliases {
    async fn aliases(&self, owner: &str) -> Result<Option<Vec<String>>, String> {
        Ok((owner == ALIASED_ACCOUNT).then(|| self.0.clone()))
    }
}

#[tokio::test]
async fn an_accounts_alias_key_posts_for_it_and_other_keys_cannot() {
    use messaging_relayer::auth::address_alias::{install, AliasVerifier, CACHE_TTL};
    let rotated = Signer::new(42);
    let stranger = Signer::new(43);
    install(AliasVerifier::new(
        Arc::new(ListedAliases(vec![rotated.address()])),
        CACHE_TTL,
    ));
    let (app, state, membership) = app();
    create_group(&state, ALIASED_ACCOUNT).await;
    join(&membership, ALIASED_ACCOUNT);

    let (status, created) = send(
        &app,
        signed_post(
            &rotated,
            "/v1/public-messages",
            &post_body_as(&rotated, ALIASED_ACCOUNT, "posted with a rotated phrase"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["sender"], ALIASED_ACCOUNT);

    let (status, refused) = send(
        &app,
        signed_post(
            &stranger,
            "/v1/public-messages",
            &post_body_as(&stranger, ALIASED_ACCOUNT, "not my account"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{refused}");
    assert_eq!(refused["code"], "ADDRESS_MISMATCH");
}
