//! HTTP server bootstrap and route wiring.

use std::sync::Arc;

use axum::{
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use tower_http::cors::{Any, CorsLayer};
use tracing::info;

use crate::archive::ArchiveSyncService;
use crate::auth::{
    auth_middleware, create_membership_store_async, internal_sync_middleware,
    signed_request_middleware, wallet_auth_middleware, AuthState, InternalSyncState,
};
use crate::config::Config;
use crate::handlers::agent_groups;
use crate::handlers::attachments;
use crate::handlers::archive::get_archive_messages;
use crate::handlers::dm_gate;
use crate::handlers::group_features;
use crate::handlers::health::health_check;
use crate::handlers::messages::payments::respond_to_payment_request;
use crate::handlers::messages::{create_message, delete_message, get_messages, update_message};
use crate::handlers::notification_push;
use crate::handlers::presence::{
    get_privacy_prefs, get_user_presence, post_presence, put_privacy_prefs,
};
use crate::handlers::public_groups;
use crate::handlers::push_devices::{delete_push_token, post_push_token};
use crate::handlers::reports::post_report;
use crate::handlers::unread_counts::post_unread_counts;
use crate::handlers::user_read_state::{get_read_state, put_read_state};
use crate::handlers::user_ws::user_ws_handler;
use crate::handlers::workflow::{
    ack_workflow_item, dismiss_workflow_item, ingest_workflow_item_internal, list_workflow_items,
    workflow_badge,
};
use crate::handlers::ws::ws_handler;
use crate::services::{
    bootstrap_messaging_config_cache, fallback_messaging_config_cache, AttributionVerifyService,
    BlockCheckService, MembershipSyncService, MessageGateService, PgListenerService, PushService,
    RealtimeHub,
};
use crate::services::public_groups::PublicGroupRegistry;
use crate::state::AppState;
use crate::storage::{
    create_agent_group_store_async, create_public_group_store_async, create_storage_async,
    create_workflow_store_async,
};

pub async fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    dotenvy::dotenv().ok();

    tracing_subscriber::fmt::init();

    let config = Config::from_env();

    let storage = create_storage_async(config.storage_type.clone()).await;

    let (sync_tx, sync_rx) = tokio::sync::mpsc::unbounded_channel::<()>();

    let database_url = std::env::var("DATABASE_URL").ok();
    let membership_store = create_membership_store_async(
        config.membership_store_type.clone(),
        database_url.as_deref(),
    )
    .await;
    let agent_group_store = create_agent_group_store_async(
        config.membership_store_type.clone(),
        database_url.as_deref(),
    )
    .await;
    let workflow_store = create_workflow_store_async(
        config.membership_store_type.clone(),
        database_url.as_deref(),
        config.workflow_enabled,
    )
    .await;
    let public_groups = Arc::new(PublicGroupRegistry::new(
        create_public_group_store_async(
            config.membership_store_type.clone(),
            database_url.as_deref(),
        )
        .await,
    ));
    if let Err(e) = public_groups.load().await {
        tracing::error!("public groups: load failed: {e}");
    }
    let block_check = BlockCheckService::from_config(&config);
    let message_gate = MessageGateService::from_config(&config);
    let messaging_config = match bootstrap_messaging_config_cache(&config).await {
        Ok(cache) => cache,
        Err(e) => {
            tracing::warn!("Failed to bootstrap MessagingConfig: {e}; using defaults");
            fallback_messaging_config_cache()
        }
    };
    let push_service = PushService::from_config(&config);
    let realtime_hub = Arc::new(RealtimeHub::from_config(&config));

    let (mut archive_sync_service, archive_read) =
        match ArchiveSyncService::from_config(&config, storage.clone(), sync_rx).await {
            Ok(stack) => stack,
            Err(e) => {
                tracing::error!("Failed to start archive sync service: {e}");
                return Err(Box::new(e));
            }
        };

    let begin_chat_notify = crate::services::BeginChatNotify::new(
        std::time::Duration::from_secs(config.begin_chat_notify_debounce_secs),
        realtime_hub.clone(),
        push_service.clone(),
        storage.clone(),
        membership_store.clone(),
    );

    let mut app_state = AppState::new_with_archive(
        storage.clone(),
        sync_tx,
        membership_store.clone(),
        agent_group_store.clone(),
        workflow_store.clone(),
        config.workflow_enabled,
        AttributionVerifyService::from_config(&config),
        block_check,
        message_gate.clone(),
        messaging_config.clone(),
        push_service.clone(),
        realtime_hub.clone(),
        config.realtime_enabled,
        config.inline_realtime_publish(),
        config.ws_ping_interval_secs,
        config.presence_offline_grace_secs,
        config.request_ttl_seconds,
        archive_read,
        begin_chat_notify.clone(),
    );

    app_state.public_groups = public_groups.clone();
    app_state.account_age = crate::services::account_age::AccountAgeService::from_config(&config);
    if let Some(redis_url) = config.redis_url.as_deref() {
        match crate::services::public_limits::RedisLimitStore::connect(redis_url).await {
            Ok(store) => {
                app_state.public_limits = Arc::new(
                    crate::services::public_limits::PublicLimits::with_store(Arc::new(store)),
                );
                info!("public groups: rate limits shared through Redis");
            }
            Err(e) => tracing::error!("public groups: Redis limits unavailable ({e}); per-instance"),
        }
        match crate::services::public_push::RedisPushLoadStore::connect(redis_url).await {
            Ok(store) => {
                app_state.public_push = Arc::new(
                    crate::services::public_push::PublicPush::with_store(Arc::new(store)),
                );
                info!("public groups: push load shared through Redis");
            }
            Err(e) => tracing::error!("public groups: Redis push load unavailable ({e}); per-instance"),
        }
        match crate::services::public_online::PublicOnline::redis(redis_url).await {
            Ok(online) => {
                let online = Arc::new(online);
                app_state.public_online = online.clone();
                tokio::spawn(online.run(realtime_hub.clone(), public_groups.clone()));
            }
            Err(e) => tracing::error!("public groups: Redis online count unavailable ({e})"),
        }
    }

    // Encrypted chat attachments live in the same R2 bucket as the archive (own prefix).
    match (
        config.r2_endpoint.as_deref(),
        config.r2_bucket.as_deref(),
        config.r2_access_key_id.as_deref(),
        config.r2_secret_access_key.as_deref(),
    ) {
        (Some(endpoint), Some(bucket), Some(key_id), Some(secret)) => {
            match crate::archive::R2ObjectStore::from_config(endpoint, bucket, key_id, secret, &config.r2_region) {
                Ok(store) => {
                    app_state.attachment_store = Some(Arc::new(store));
                    info!("chat attachments: R2 bucket={bucket}");
                }
                Err(e) => tracing::error!("chat attachments: R2 init failed: {e}"),
            }
        }
        _ => tracing::warn!("chat attachments disabled: R2_ENDPOINT/R2_BUCKET/R2 keys not configured"),
    }

    // Durable notification keys / prefs: survive deploys so senders can keep sealing
    // E2E previews for every recipient device.
    if let Some(database_url) = config.postgres_database_url() {
        match sqlx::postgres::PgPoolOptions::new()
            .max_connections(3)
            .connect(&database_url)
            .await
        {
            Ok(pool) => {
                app_state.mls.attach_postgres(pool.clone());
                // Durable retry/dead-letter for transient push failures (migration 029).
                crate::services::push::retry_queue::init(pool.clone());
                let retry_push = app_state.push_service.clone();
                let retry_storage = storage.clone();
                tokio::spawn(async move {
                    crate::services::push::retry_queue::run_retry_worker(retry_push, retry_storage)
                        .await;
                });
                if let Err(e) = app_state.notification_push.attach_postgres(pool).await {
                    tracing::error!("notification push store load failed: {e}");
                }
            }
            Err(e) => tracing::error!("notification push store postgres connect failed: {e}"),
        }
    }

    if config.realtime_enabled && config.uses_postgres_storage() {
        if let Some(database_url) = config.postgres_database_url() {
            let listener = PgListenerService::new(
                database_url,
                storage.clone(),
                realtime_hub.clone(),
                membership_store.clone(),
                public_groups.clone(),
            );
            tokio::spawn(async move {
                listener.run().await;
            });
        }
    }

    let sync_push_service = PushService::from_config(&config);
    let mut sync_service = MembershipSyncService::new(
        &config,
        membership_store.clone(),
        agent_group_store.clone(),
        workflow_store.clone(),
        config.workflow_enabled,
        storage.clone(),
        message_gate,
        messaging_config,
        realtime_hub,
        sync_push_service,
        begin_chat_notify,
        public_groups,
    );
    tokio::spawn(async move {
        sync_service.run().await;
    });

    tokio::spawn(async move {
        archive_sync_service.run().await;
    });

    crate::services::transfer_confirmation::init(
        crate::services::transfer_confirmation::ConfirmationConfig {
            rpc_url: config.myso_rpc_url.clone(),
            social_package_id: config.social_package_id.clone(),
        },
    );
    if config.public_groups_enabled && app_state.push_service.is_enabled() {
        tokio::spawn(crate::handlers::public_groups::run_public_digests(app_state.clone()));
        tokio::spawn(crate::handlers::public_groups::run_moderation_digests(app_state.clone()));
    }

    let confirmation_state = app_state.clone();
    tokio::spawn(async move {
        crate::services::transfer_confirmation::run_confirmation_sweep(confirmation_state, 30)
            .await;
    });

    if config.workflow_enabled {
        let sweep_store = workflow_store.clone();
        let sweep_interval_secs = config.workflow_expiry_sweep_interval_secs;
        let sweep_max = config.workflow_expiry_sweep_max_rows;
        tokio::spawn(async move {
            crate::services::workflow_expiry::run_expiry_sweep(
                sweep_store,
                sweep_interval_secs,
                sweep_max,
            )
            .await;
        });
    }

    let auth_state = AuthState {
        membership_store,
        config: config.clone(),
    };

    let app = build_router(app_state, auth_state, &config);

    let addr = format!("0.0.0.0:{}", config.port);

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|e| format!("Failed to bind to {}: {}", addr, e))?;

    info!("Messaging Relayer listening on {}", listener.local_addr()?);

    axum::serve(listener, app.into_make_service()).await?;

    Ok(())
}

/// Every route with its auth layers, as served in production. Also used by the MLS end-to-end
/// test server (`examples/mls_e2e_server.rs`) so integration tests hit the real routing.
pub fn build_router(app_state: AppState, auth_state: AuthState, config: &Config) -> Router {
    let message_routes = Router::new()
        .route(
            "/messages",
            get(get_messages).post(create_message).put(update_message),
        )
        .route("/messages/respond", post(respond_to_payment_request))
        .route("/messages/:message_id", delete(delete_message));

    let v1_group_routes = Router::new()
        .route(
            "/groups/:group_id/pins",
            get(group_features::list_pins).post(group_features::set_pin),
        )
        .route(
            "/groups/:group_id/receipts",
            get(group_features::get_receipts).post(group_features::post_receipts),
        )
        .route(
            "/groups/:group_id/prefs",
            get(group_features::get_prefs).put(group_features::put_prefs),
        )
        .route(
            "/groups/:group_id/typing",
            post(group_features::post_typing),
        )
        .route(
            "/groups/:group_id/presence",
            get(group_features::get_group_presence),
        )
        .route(
            "/groups/:group_id/notification-keys",
            get(notification_push::get_group_notification_keys),
        )
        .route(
            "/groups/:group_id/attachments",
            post(attachments::upload_attachment).layer(axum::extract::DefaultBodyLimit::max(
                attachments::max_attachment_request_bytes(),
            )),
        )
        .route(
            "/groups/:group_id/attachments/:attachment_id",
            get(attachments::download_attachment),
        )
        .route(
            "/groups/:group_id/push-previews",
            post(attachments::upload_push_preview).layer(axum::extract::DefaultBodyLimit::max(
                attachments::max_push_preview_request_bytes(),
            )),
        )
        .route(
            "/groups/:group_id/mls/welcomes",
            post(crate::handlers::mls::post_welcome),
        )
        .route(
            "/groups/:group_id/mls/epoch-key",
            post(crate::handlers::mls::post_epoch_key),
        )
        .route(
            "/groups/:group_id/mls/group-info",
            get(crate::handlers::mls::get_group_info).post(crate::handlers::mls::put_group_info),
        )
        .route(
            "/archive/groups/:group_id/messages",
            get(get_archive_messages),
        );

    let v1_wallet_routes = Router::new()
        .route("/users/read-state", get(get_read_state).put(put_read_state))
        .route("/users/unread-counts", post(post_unread_counts))
        .route("/devices/push-tokens", post(post_push_token))
        .route("/devices/push-tokens/:token", delete(delete_push_token))
        .route("/devices/presence", post(post_presence))
        .route("/users/presence", get(get_user_presence))
        .route(
            "/users/privacy-prefs",
            get(get_privacy_prefs).put(put_privacy_prefs),
        )
        .route(
            "/devices/notification-keys",
            put(notification_push::put_notification_key),
        )
        .route(
            "/users/notification-prefs",
            get(notification_push::get_notification_prefs)
                .put(notification_push::put_notification_prefs),
        )
        .route("/messaging/dm-gate", get(dm_gate::get_dm_gate))
        .route(
            "/users/archived-groups",
            get(group_features::list_archived_groups),
        )
        .route("/mls/key-packages", post(crate::handlers::mls::put_key_packages))
        .route("/mls/key-packages/claim", post(crate::handlers::mls::claim_key_packages))
        .route("/mls/welcomes", get(crate::handlers::mls::take_welcomes))
        .route(
            "/mls/self/group-info",
            get(crate::handlers::mls::get_self_group_info).put(crate::handlers::mls::put_self_group_info),
        )
        .route(
            "/mls/self/messages",
            get(crate::handlers::mls::get_self_messages).post(crate::handlers::mls::post_self_message),
        )
        .route("/mls/devices", get(crate::handlers::mls::list_devices))
        .route(
            "/mls/backup/segments",
            get(crate::handlers::mls::get_backup_segments).post(crate::handlers::mls::post_backup_segment),
        )
        .route("/mls/backup/:key_id", delete(crate::handlers::mls::delete_backup))
        .route("/mls/devices/:device_id", delete(crate::handlers::mls::delete_device))
        .route("/reports", post(post_report))
        .route("/users/public-groups", get(public_groups::list_joined_public_groups))
        .route(
            "/agent-conversations",
            get(agent_groups::list_agent_conversations),
        )
        .route(
            "/member-conversations",
            get(agent_groups::list_member_conversations),
        )
        .route(
            "/agent-conversations/by-agent/:derived_address",
            get(agent_groups::list_groups_for_agent),
        )
        .route("/workflow/items", get(list_workflow_items))
        .route("/workflow/items/:id/ack", post(ack_workflow_item))
        .route("/workflow/items/:id/dismiss", post(dismiss_workflow_item))
        .route("/workflow/badge", get(workflow_badge));

    let realtime_routes = Router::new()
        .route("/ws", get(ws_handler))
        .route("/users/ws", get(user_ws_handler))
        .with_state(app_state.clone());

    let wallet_auth_state = auth_state.clone();
    let wallet_authenticated_routes = Router::new()
        .nest("/v1", v1_wallet_routes)
        .layer(middleware::from_fn_with_state(
            wallet_auth_state,
            wallet_auth_middleware,
        ))
        .with_state(app_state.clone());

    let group_authenticated_routes = Router::new()
        .merge(message_routes.clone())
        .nest("/v1", message_routes.clone().merge(v1_group_routes))
        .layer(middleware::from_fn_with_state(
            auth_state.clone(),
            auth_middleware,
        ))
        .with_state(app_state.clone());

    let mut authenticated_routes = group_authenticated_routes
        .merge(wallet_authenticated_routes)
        .nest("/v1", realtime_routes);

    if config.public_groups_enabled {
        let public_reads = Router::new()
            .route("/v1/public-groups", get(public_groups::list_public_groups))
            .route(
                "/v1/public-groups/suggested",
                post(public_groups::suggested_public_groups),
            )
            .route(
                "/v1/public-groups/by-handle/:handle",
                get(public_groups::get_public_group_by_handle),
            )
            .route("/v1/public-groups/:group_id", get(public_groups::get_public_group))
            .route(
                "/v1/public-groups/:group_id/messages",
                get(public_groups::get_public_messages),
            )
            .route(
                "/v1/public-groups/:group_id/members",
                get(public_groups::get_public_members),
            )
            .route(
                "/v1/public-groups/:group_id/media",
                get(public_groups::get_public_media),
            )
            .route(
                "/v1/public-groups/:group_id/members/:address",
                get(public_groups::get_public_membership),
            )
            .route(
                "/v1/public-groups/:group_id/addressed/:address",
                get(public_groups::get_public_addressed_count),
            )
            .route(
                "/v1/public-groups/:group_id/unread/:address",
                get(public_groups::get_public_unread_count),
            )
            .route(
                "/v1/public-groups/:group_id/online-count",
                get(public_groups::get_public_online_count),
            )
            .route(
                "/v1/public-groups/:group_id/online-members",
                get(public_groups::get_public_online_members),
            )
            .route("/v1/public-groups/:group_id/ws", get(public_groups::public_ws))
            .route(
                "/v1/public-messages/:message_id/signature",
                get(public_groups::get_public_signature),
            )
            .route(
                "/v1/public-attachments/:attachment_id",
                get(public_groups::download_public_attachment),
            )
            .with_state(app_state.clone());
        let public_writes = Router::new()
            .route("/v1/public-messages", post(public_groups::create_public_message))
            .route(
                "/v1/public-messages/delete",
                post(public_groups::delete_public_message),
            )
            .route("/v1/public-messages/report", post(public_groups::report_public))
            .route("/v1/public-messages/react", post(public_groups::react_public_message))
            .route(
                "/v1/public-attachments",
                post(public_groups::upload_public_attachment).layer(
                    axum::extract::DefaultBodyLimit::max(attachments::max_attachment_request_bytes()),
                ),
            )
            .layer(middleware::from_fn_with_state(
                auth_state.clone(),
                signed_request_middleware,
            ))
            .with_state(app_state.clone());
        // Report review queue for the operator (service secret).
        let public_review = Router::new()
            .route("/internal/public-reports", get(public_groups::list_public_reports))
            .route(
                "/internal/public-reports/resolve",
                post(public_groups::resolve_public_reports),
            )
            .route(
                "/internal/public-messages/hide",
                post(public_groups::moderation_hide_message),
            )
            .route(
                "/internal/public-restrictions",
                post(public_groups::moderation_set_restriction),
            )
            .route(
                "/internal/public-groups/takedown",
                post(public_groups::moderation_takedown_group),
            )
            .layer(middleware::from_fn_with_state(
                InternalSyncState {
                    config: config.clone(),
                },
                internal_sync_middleware,
            ))
            .with_state(app_state.clone());
        authenticated_routes = authenticated_routes
            .merge(public_reads)
            .merge(public_writes)
            .merge(public_review);
    }

    let public_routes = Router::new()
        .route("/health_check", get(health_check))
        .route(
            "/v1/push-previews/:preview_id",
            get(attachments::download_push_preview),
        )
        .route(
            "/v1/messages/sealed",
            post(crate::handlers::messages::sealed::create_sealed_message),
        )
        .route(
            "/v1/push/delivered",
            post(notification_push::post_push_delivered),
        )
        .with_state(app_state.clone());

    let internal_routes = Router::new()
        .route(
            "/internal/workflow/items",
            post(ingest_workflow_item_internal),
        )
        .layer(middleware::from_fn_with_state(
            InternalSyncState {
                config: config.clone(),
            },
            internal_sync_middleware,
        ))
        .with_state(app_state.clone());

    // WARNING: This permissive CORS configuration is for development/demo purposes only.
    // In production, restrict allow_origin to specific trusted domains.
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    // Each authenticated router's middleware also wraps its fallback, so without this an unknown
    // path (e.g. the public-group reads when PUBLIC_GROUPS_ENABLED is off) answers 401
    // "Missing X-Signature header" instead of 404.
    Router::new()
        .merge(public_routes)
        .merge(internal_routes)
        .merge(authenticated_routes)
        .fallback(route_not_found)
        .layer(cors)
}

async fn route_not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({"error": "Not found", "code": "NOT_FOUND"})),
    )
        .into_response()
}
