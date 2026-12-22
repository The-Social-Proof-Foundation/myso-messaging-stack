//! Public-group fan-out load test: one relayer (in-process, in-memory storage), N live readers
//! on `/v1/public-groups/{id}/ws`, and a pool of ML-DSA-65 members posting at a fixed rate.
//! Reports delivery latency (server `created_at` → frame received) and missed / dropped readers.
//!
//! ```text
//! SUBSCRIBERS=10000 RATE=50 DURATION_SECS=30 POSTERS=150 \
//!   cargo run --release --example public_group_load
//! ```
//!
//! Readers and posters share the machine with the relayer, so latencies are pessimistic.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use myso_crypto::mldsa65::MlDsa65PrivateKey;
use myso_crypto::MySoRandomizedSigner;
use myso_sdk_types::{PersonalMessage, SimpleSignature, UserSignature};
use serde_json::json;

use messaging_relayer::auth::{AuthState, InMemoryMembershipStore, MembershipStore, MessagingPermission};
use messaging_relayer::config::Config;
use messaging_relayer::handlers::public_groups::{canonical_v3, CanonicalFields};
use messaging_relayer::server::build_router;
use messaging_relayer::services::block_check::BlockCheckService;
use messaging_relayer::services::event_parser::PublicGroupChainEvent;
use messaging_relayer::services::push::PushService;
use messaging_relayer::state::AppState;
use messaging_relayer::storage::{create_storage, StorageType};

const GROUP: &str = "0x00000000000000000000000000000000000000000000000000000000000000aa";

fn env_or<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn sign(key: &MlDsa65PrivateKey, message: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let UserSignature::Simple(SimpleSignature::MlDsa65 {
        signature,
        public_key,
    }) = key
        .sign_personal_message_with_rng(
            &mut rand::thread_rng(),
            &PersonalMessage(Cow::Borrowed(message)),
        )
        .expect("sign")
    else {
        unreachable!("ml-dsa-65 key signs ml-dsa-65");
    };
    (signature.inner().to_vec(), public_key.inner().to_vec())
}

/// A signed POST /v1/public-messages request.
fn post_request(client: &reqwest::Client, base: &str, key: &MlDsa65PrivateKey, text: &str) -> reqwest::RequestBuilder {
    let address = key.public_key().derive_address().to_string();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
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
    let (message_signature, _) = sign(key, canonical.as_bytes());
    let body = serde_json::to_vec(&json!({
        "group_id": GROUP,
        "sender_address": address,
        "timestamp": Utc::now().timestamp(),
        "text": text,
        "nonce": nonce,
        "created_at_ms": created_at_ms,
        "message_signature": base64::engine::general_purpose::STANDARD.encode(message_signature),
        "signature_version": 3,
    }))
    .expect("json");
    let (request_signature, public_key) = sign(key, &body);
    let mut flagged = vec![0x07];
    flagged.extend_from_slice(&public_key);
    client
        .post(format!("{base}/v1/public-messages"))
        .header("content-type", "application/json")
        .header("x-signature", hex::encode(request_signature))
        .header("x-public-key", hex::encode(flagged))
        .body(body)
}

/// The string value after `prefix` (e.g. `"created_at":"`), up to the closing quote.
fn field<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let start = text.find(prefix)? + prefix.len();
    let len = text[start..].find('"')?;
    Some(&text[start..start + len])
}

fn percentile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx]
}

#[tokio::main(worker_threads = 6)]
async fn main() {
    let subscribers: usize = env_or("SUBSCRIBERS", 1000);
    let rate: u64 = env_or("RATE", 50);
    let duration = Duration::from_secs(env_or("DURATION_SECS", 20));
    let posters: usize = env_or("POSTERS", 150);

    // Relayer.
    let mut config = Config::default();
    config.public_groups_enabled = true;
    config.public_group_buffer_size = env_or("PUBLIC_GROUP_BUFFER_SIZE", 4096);
    let membership = Arc::new(InMemoryMembershipStore::new());
    let (sync_tx, _rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let mut state = AppState::new_for_tests(
        create_storage(StorageType::InMemory),
        sync_tx,
        membership.clone(),
        BlockCheckService::from_config(&config),
        PushService::from_config(&config),
    );
    state.realtime_hub = Arc::new(messaging_relayer::services::RealtimeHub::from_config(&config));
    state
        .public_groups
        .apply(
            &PublicGroupChainEvent::Created {
                group_id: GROUP.into(),
                creator: "0xcreator".into(),
                name: "Load".into(),
                uuid: "u".into(),
            },
            "tx:0", &HashSet::new(),
            || 0,
            Utc::now(),
        )
        .await;
    let keys: Vec<MlDsa65PrivateKey> = (0..posters)
        .map(|i| {
            let mut seed = [0u8; 32];
            seed[..8].copy_from_slice(&(i as u64 + 1).to_le_bytes());
            MlDsa65PrivateKey::new(seed)
        })
        .collect();
    for key in &keys {
        membership
            .grant_permissions(
                GROUP,
                &key.public_key().derive_address().to_string(),
                vec![MessagingPermission::MessagingReader, MessagingPermission::MessagingSender],
            )
            .expect("grant");
    }
    let auth = AuthState {
        membership_store: membership.clone(),
        config: config.clone(),
    };
    let app = build_router(state.clone(), auth, &config);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    let base = format!("http://{addr}");
    println!("relayer on {base}; connecting {subscribers} readers…");

    // Readers.
    let latencies = Arc::new(Mutex::new(Vec::<u64>::with_capacity(1 << 20)));
    let received = Arc::new(AtomicU64::new(0));
    let resyncs = Arc::new(AtomicU64::new(0));
    let connected = Arc::new(AtomicU64::new(0));
    let connect_started = Instant::now();
    let mut readers = Vec::with_capacity(subscribers);
    // macOS's listen backlog is small; bound concurrent handshakes.
    let handshakes = Arc::new(tokio::sync::Semaphore::new(env_or("HANDSHAKES", 64)));
    // Readers get their own runtimes (each has its own I/O driver), so the relayer's runtime
    // only drives its own sockets, as it would with readers on other machines.
    let reader_runtimes: Vec<tokio::runtime::Runtime> = (0..env_or("READER_RUNTIMES", 6usize))
        .map(|_| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("reader runtime")
        })
        .collect();
    for i in 0..subscribers {
        let url = format!("ws://{addr}/v1/public-groups/{GROUP}/ws");
        let latencies = latencies.clone();
        let received = received.clone();
        let resyncs = resyncs.clone();
        let connected = connected.clone();
        let handshakes = handshakes.clone();
        let runtime = &reader_runtimes[i % reader_runtimes.len()];
        readers.push(runtime.spawn(async move {
            let permit = handshakes.acquire_owned().await.expect("semaphore");
            use tokio_tungstenite::tungstenite::client::IntoClientRequest;
            let mut request = url.into_client_request().expect("request");
            // Distinct client addresses, as the edge proxy would report them.
            let ip = format!("10.{}.{}.{}", (i >> 16) & 255, (i >> 8) & 255, i & 255);
            request
                .headers_mut()
                .insert("x-forwarded-for", ip.parse().expect("header"));
            let attempt = tokio::time::timeout(
                Duration::from_secs(10),
                tokio_tungstenite::connect_async(request),
            )
            .await;
            drop(permit);
            let attempt = attempt.map_err(|_| "handshake timed out".to_string()).and_then(|r| r.map_err(|e| e.to_string()));
            let mut socket = match attempt {
                Ok((socket, _)) => socket,
                Err(e) => {
                    if i % 1000 == 0 || i < 3 {
                        eprintln!("reader {i} connect failed: {e}");
                    }
                    return;
                }
            };
            connected.fetch_add(1, Ordering::Relaxed);
            let mut local = Vec::new();
            while let Some(Ok(frame)) = socket.next().await {
                let tokio_tungstenite::tungstenite::Message::Text(text) = frame else {
                    continue;
                };
                let now = Utc::now();
                // Cheap field scan instead of a full parse: thousands of readers share this
                // process with the relayer.
                if text.starts_with(r#"{"type":"public_message.created""#) {
                    if let Some(at) = field(&text, "\"created_at\":\"")
                        .and_then(|s| s.parse::<DateTime<Utc>>().ok())
                    {
                        local.push(u64::try_from((now - at).num_milliseconds()).unwrap_or(0));
                    }
                    received.fetch_add(1, Ordering::Relaxed);
                } else if text.contains(r#""type":"resync""#) {
                    resyncs.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                if local.len() >= 256 {
                    latencies.lock().expect("lat").append(&mut local);
                }
            }
            latencies.lock().expect("lat").append(&mut local);
        }));
    }
    while connected.load(Ordering::Relaxed) < subscribers as u64
        && connect_started.elapsed() < Duration::from_secs(60)
    {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    println!(
        "{} readers connected in {:.1}s (relayer counts {})",
        connected.load(Ordering::Relaxed),
        connect_started.elapsed().as_secs_f64(),
        state.realtime_hub.subscriber_count(GROUP),
    );

    // Posters.
    let client = reqwest::Client::new();
    let sent = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(AtomicU64::new(0));
    let interval = Duration::from_micros(1_000_000 / rate.max(1));
    let mut tick = tokio::time::interval(interval);
    let started = Instant::now();
    let mut n = 0usize;
    let mut posts = Vec::new();
    while started.elapsed() < duration {
        tick.tick().await;
        let key = keys[n % keys.len()].clone();
        let request = post_request(&client, &base, &key, &format!("load message {n}"));
        let sent = sent.clone();
        let failed = failed.clone();
        posts.push(tokio::spawn(async move {
            match request.send().await {
                Ok(r) if r.status().is_success() => {
                    sent.fetch_add(1, Ordering::Relaxed);
                }
                Ok(r) => {
                    if failed.fetch_add(1, Ordering::Relaxed) < 3 {
                        eprintln!("post failed: {} {}", r.status(), r.text().await.unwrap_or_default());
                    }
                }
                Err(e) => {
                    failed.fetch_add(1, Ordering::Relaxed);
                    eprintln!("post error: {e}");
                }
            }
        }));
        n += 1;
    }
    for p in posts {
        let _ = p.await;
    }
    tokio::time::sleep(Duration::from_secs(3)).await;

    let sent = sent.load(Ordering::Relaxed);
    let readers_up = connected.load(Ordering::Relaxed);
    let expected = sent * readers_up;
    let got = received.load(Ordering::Relaxed);
    let mut lat = latencies.lock().expect("lat").clone();
    lat.sort_unstable();
    println!("posted {sent} ({} failed) at {rate}/s for {}s", failed.load(Ordering::Relaxed), duration.as_secs());
    println!(
        "delivered {got}/{expected} frames ({:.2}%), {} readers told to resync",
        if expected == 0 { 0.0 } else { got as f64 * 100.0 / expected as f64 },
        resyncs.load(Ordering::Relaxed),
    );
    println!(
        "latency ms: p50 {} p95 {} p99 {} max {}",
        percentile(&lat, 0.50),
        percentile(&lat, 0.95),
        percentile(&lat, 0.99),
        lat.last().copied().unwrap_or(0),
    );
    for runtime in reader_runtimes {
        runtime.shutdown_background();
    }
    std::process::exit(0);
}
