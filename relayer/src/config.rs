//! Application configuration loaded from environment variables.

use std::env;
use tracing::info;

use crate::archive::ArchiveBackendKind;
use crate::auth::MembershipStoreType;
use crate::storage::StorageType;

const DEFAULT_FILE_STORAGE_PUBLISHER_URL: &str = "https://publisher.file-storage-testnet.mysocial.network";
const DEFAULT_FILE_STORAGE_AGGREGATOR_URL: &str = "https://aggregator.file-storage-testnet.mysocial.network";
const GENESIS_FRAMEWORK_PACKAGE_ID: &str =
    "0x0000000000000000000000000000000000000000000000000000000000000002";
const GENESIS_MESSAGING_PACKAGE_ID: &str =
    "0x000000000000000000000000000000000000000000000000000000000000e110";
const GENESIS_SOCIAL_PACKAGE_ID: &str =
    "0x00000000000000000000000000000000000000000000000000000000000050c1";

#[derive(Debug, Clone)]
pub struct Config {
    /// Server port (default: 3000)
    pub port: u16,

    /// default: 900 = 15 minutes
    pub request_ttl_seconds: i64,

    /// Set via STORAGE_TYPE env var: "memory" (default) or "postgres"
    pub storage_type: StorageType,

    /// Set via MEMBERSHIP_STORE_TYPE env var: "memory" (default)
    pub membership_store_type: MembershipStoreType,

    /// MySo fullnode gRPC URL for checkpoint streaming
    pub myso_rpc_url: String,

    /// Groups SDK package ID on MySo
    pub groups_package_id: String,

    /// Messaging stack package ID (AgentGroupCreated events).
    pub messaging_package_id: String,

    /// MessagingNamespace shared object ID — used to derive GroupLeaver/GroupManager.
    pub messaging_namespace_id: Option<String>,

    /// JSON-RPC URL for optional on-chain attribution verification.
    pub myso_json_rpc_url: Option<String>,

    /// GraphQL URL for resolving genesis shared objects (MessagingConfig).
    pub myso_graphql_url: Option<String>,

    /// When true, verify sub_agent_id object matches sender and principal on-chain.
    pub attribution_strict_verify: bool,

    /// File Storage Configuration
    /// File Storage publisher URL for storing blobs/quilts.
    /// Default: File Storage testnet public publisher
    #[allow(dead_code)]
    pub file_storage_publisher_url: String,

    /// File Storage aggregator URL for reading blobs.
    /// Default: File Storage testnet public aggregator
    #[allow(dead_code)]
    pub file_storage_aggregator_url: String,

    /// Number of File Storage epochs to store blobs
    /// Default: 5 epochs
    #[allow(dead_code)]
    pub file_storage_storage_epochs: u32,

    /// How often the File Storage sync worker runs (in seconds).
    /// Default: 3600 (1 hour)
    pub file_storage_sync_interval_secs: u64,

    /// Max number of messages to batch per sync cycle.
    /// Default: 100, capped at 666 (File Storage quilt size limit)
    pub file_storage_sync_batch_size: usize,

    /// Number of new messages that trigger an immediate File Storage sync.
    /// Default: 50, set via FILE_STORAGE_SYNC_MESSAGE_THRESHOLD env var.
    /// Set to 0 to disable message-count-based syncing (interval-only).
    pub file_storage_sync_message_threshold: usize,

    /// Active archive backend: `r2` or `file_storage` (`cloudflare` alias → `r2`).
    /// Default: `file_storage` (behavior-preserving).
    pub archive_backend: ArchiveBackendKind,

    /// Platform namespace for archive isolation (e.g. `mysocial`).
    /// Required when `archive_backend=r2`; also tagged on File Storage patches when set.
    pub archive_namespace: Option<String>,

    /// R2 bucket name (required for r2 backend).
    pub r2_bucket: Option<String>,
    /// R2 S3 API endpoint (required for r2 backend).
    pub r2_endpoint: Option<String>,
    /// R2 access key id (required for r2 backend).
    pub r2_access_key_id: Option<String>,
    /// R2 secret access key (required for r2 backend).
    pub r2_secret_access_key: Option<String>,
    /// R2 region (default: `auto`).
    pub r2_region: String,

    /// Base URL for myso-social-server block checks (optional).
    pub social_server_url: Option<String>,
    /// Enable DM block checks (default: true when SOCIAL_SERVER_URL is set).
    pub block_check_enabled: bool,
    /// `ACCOUNT_AGE_RULES_ENABLED`: public-group new-account rules, using profile age from the
    /// social server (default: true when SOCIAL_SERVER_URL is set).
    pub account_age_rules_enabled: bool,
    /// Block cache TTL in seconds (default: 300).
    pub block_cache_ttl_secs: u64,
    /// Block cache max entries (default: 100000).
    pub block_cache_max_entries: usize,

    /// Enable the paid-DM gate (default: true when SOCIAL_SERVER_URL is set).
    pub paid_gate_enabled: bool,
    /// Paid gate follow/policy cache TTL in seconds (default: 300).
    pub paid_gate_cache_ttl_secs: u64,
    /// Paid gate cache max entries per cache (default: 100000).
    pub paid_gate_cache_max_entries: usize,
    /// myso-social framework package ID (FollowEvent/UnfollowEvent gate cache refresh).
    pub social_package_id: String,

    /// Enable push notifications (default: false).
    pub push_enabled: bool,
    /// Skip push if wallet presence seen within this many seconds (default: 45).
    pub presence_ttl_secs: u64,
    /// Max concurrent APNs sends per group message (default: 50).
    pub push_notify_concurrency: usize,
    /// Log a warning when push fan-out targets at least this many members (default: 500).
    pub push_large_group_warn_members: usize,
    /// APNs key id (optional).
    pub apns_key_id: Option<String>,
    /// APNs team id (optional).
    pub apns_team_id: Option<String>,
    /// APNs bundle id (optional).
    pub apns_bundle_id: Option<String>,
    pub apns_extra_bundle_ids: Vec<String>,
    /// Path to APNs .p8 auth key (optional). Ignored when `apns_auth_key` is set.
    pub apns_auth_key_path: Option<String>,
    /// APNs .p8 auth key contents from `APNS_AUTH_KEY` (optional). Lets hosted deploys
    /// (Railway) pass the key as a variable instead of mounting a file. Never printed.
    pub apns_auth_key: Option<RedactedString>,
    /// APNs environment: sandbox or production (default: sandbox).
    pub apns_environment: String,
    /// Send visible alert + mutable-content pushes (default: false).
    pub push_visible_alerts: bool,

    /// Enable WebSocket realtime + Postgres LISTEN worker (default: true).
    pub realtime_enabled: bool,
    /// `REDIS_URL`: shares public-group rate limits and online counts across instances.
    /// Unset = per-instance.
    pub redis_url: Option<String>,
    /// `PUBLIC_GROUPS_ENABLED`: serve public-group routes (default: false).
    pub public_groups_enabled: bool,
    /// `PUBLIC_GROUP_BUFFER_SIZE`: broadcast buffer per public group (default: 4096). Readers
    /// that fall further behind are disconnected and catch up from history.
    pub public_group_buffer_size: usize,
    /// Per-group broadcast channel buffer size (default: 256).
    pub realtime_group_buffer_size: usize,
    /// Global user-feed broadcast channel buffer size (default: 512).
    pub realtime_user_feed_buffer_size: usize,
    /// WebSocket presence refresh interval in seconds (default: 30).
    pub ws_ping_interval_secs: u64,
    /// Delay before broadcasting Offline after the last WS closes (default: 3).
    /// Covers brief reconnects; intentional away (tab blur) shows Offline sooner.
    pub presence_offline_grace_secs: u64,

    /// Enable workflow inbox domain (default: false until producers deploy).
    pub workflow_enabled: bool,
    /// Shared secret for internal ingest routes (`x-internal-sync-secret`).
    pub internal_sync_secret: Option<String>,
    /// Interval between workflow expiry sweeps (default: 300s).
    pub workflow_expiry_sweep_interval_secs: u64,
    /// Max items transitioned per expiry sweep tick (default: 500).
    pub workflow_expiry_sweep_max_rows: i64,

    /// Debounce window for invitee join activity/push when no human message
    /// follows (default: 3s). First message within the window cancels it.
    pub begin_chat_notify_debounce_secs: u64,
}

impl Config {
    /// Loads configuration from environment variables.
    /// - `PORT`: Server port (default: 3000)
    /// - `REQUEST_TTL_SECONDS`: Request TTL for replay protection (default: 900)
    /// - `STORAGE_TYPE`: Storage backend type (default: "memory")
    /// - `MEMBERSHIP_STORE_TYPE`: Membership store type (default: "memory")
    /// - `MYSO_RPC_URL`: MySo fullnode gRPC URL
    /// - `GROUPS_PACKAGE_ID`: Groups SDK package ID
    /// - `FILE_STORAGE_PUBLISHER_URL`: File Storage publisher URL (default: testnet)
    /// - `FILE_STORAGE_AGGREGATOR_URL`: File Storage aggregator URL (default: testnet)
    /// - `FILE_STORAGE_STORAGE_EPOCHS`: How many epochs to store blobs (default: 5)
    pub fn from_env() -> Self {
        let port = env::var("PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3000);

        let request_ttl_seconds = env::var("REQUEST_TTL_SECONDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(900); // 15 minutes default

        // Parse storage type from STORAGE_TYPE env var
        let storage_type = match env::var("STORAGE_TYPE")
            .unwrap_or_else(|_| "memory".to_string())
            .to_lowercase()
            .as_str()
        {
            "postgres" => StorageType::Postgres(
                env::var("DATABASE_URL").expect("DATABASE_URL required for postgres storage"),
            ),
            _ => StorageType::InMemory,
        };

        // Parse membership store type from MEMBERSHIP_STORE_TYPE env var
        let membership_store_type = match env::var("MEMBERSHIP_STORE_TYPE")
            .unwrap_or_else(|_| "memory".to_string())
            .to_lowercase()
            .as_str()
        {
            "postgres" => MembershipStoreType::Postgres,
            _ => MembershipStoreType::InMemory,
        };

        // MySo event subscription config
        let myso_rpc_url =
            env::var("MYSO_RPC_URL").expect("MYSO_RPC_URL environment variable is required");
        let groups_package_id = env::var("GROUPS_PACKAGE_ID")
            .unwrap_or_else(|_| GENESIS_FRAMEWORK_PACKAGE_ID.to_string());
        let messaging_package_id = env::var("MESSAGING_PACKAGE_ID")
            .unwrap_or_else(|_| GENESIS_MESSAGING_PACKAGE_ID.to_string());
        let messaging_namespace_id = env::var("MESSAGING_NAMESPACE_ID")
            .ok()
            .filter(|s| !s.is_empty());
        let myso_json_rpc_url = env::var("MYSO_JSON_RPC_URL").ok();
        let myso_graphql_url = env::var("MYSO_GRAPHQL_URL").ok();
        let attribution_strict_verify = env::var("ATTRIBUTION_STRICT_VERIFY")
            .ok()
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);

        // Publisher URL: where we send PUT requests to store blobs
        let file_storage_publisher_url = env::var("FILE_STORAGE_PUBLISHER_URL")
            .unwrap_or_else(|_| DEFAULT_FILE_STORAGE_PUBLISHER_URL.to_string());

        // Aggregator URL: where we send GET requests to read blobs
        let file_storage_aggregator_url = env::var("FILE_STORAGE_AGGREGATOR_URL")
            .unwrap_or_else(|_| DEFAULT_FILE_STORAGE_AGGREGATOR_URL.to_string());

        // Storage epochs: how long blobs persist on File Storage
        // parse::<u32>() converts string to unsigned 32-bit integer
        let file_storage_storage_epochs = env::var("FILE_STORAGE_STORAGE_EPOCHS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(5);

        let file_storage_sync_interval_secs = env::var("FILE_STORAGE_SYNC_INTERVAL_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3600);

        let file_storage_sync_batch_size = env::var("FILE_STORAGE_SYNC_BATCH_SIZE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(100)
            .min(666); // File Storage quilt size limit

        // How many new messages trigger an immediate sync (0 = disabled, interval-only)
        let file_storage_sync_message_threshold = env::var("FILE_STORAGE_SYNC_MESSAGE_THRESHOLD")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(50);

        // Archive backend: default file_storage; set r2 for in-process Cloudflare R2.
        let archive_backend = env::var("ARCHIVE_BACKEND")
            .ok()
            .and_then(|v| ArchiveBackendKind::parse(&v))
            .unwrap_or(ArchiveBackendKind::FileStorage);
        let archive_namespace = env::var("ARCHIVE_NAMESPACE").ok().filter(|s| !s.is_empty());
        let r2_bucket = env::var("R2_BUCKET").ok().filter(|s| !s.is_empty());
        let r2_endpoint = env::var("R2_ENDPOINT").ok().filter(|s| !s.is_empty());
        let r2_access_key_id = env::var("R2_ACCESS_KEY_ID").ok().filter(|s| !s.is_empty());
        let r2_secret_access_key = env::var("R2_SECRET_ACCESS_KEY").ok().filter(|s| !s.is_empty());
        let r2_region = env::var("R2_REGION").unwrap_or_else(|_| "auto".to_string());

        let social_server_url = env::var("SOCIAL_SERVER_URL").ok();
        let block_check_enabled = env::var("BLOCK_CHECK_ENABLED")
            .ok()
            .map(|v| v == "true" || v == "1")
            .unwrap_or(social_server_url.is_some());
        let account_age_rules_enabled = env::var("ACCOUNT_AGE_RULES_ENABLED")
            .ok()
            .map(|v| v == "true" || v == "1")
            .unwrap_or(social_server_url.is_some());
        let block_cache_ttl_secs = env::var("BLOCK_CACHE_TTL_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(300);
        let block_cache_max_entries = env::var("BLOCK_CACHE_MAX_ENTRIES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(100_000);

        let paid_gate_enabled = env::var("PAID_GATE_ENABLED")
            .ok()
            .map(|v| v == "true" || v == "1")
            .unwrap_or(social_server_url.is_some());
        let paid_gate_cache_ttl_secs = env::var("PAID_GATE_CACHE_TTL_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(300);
        let paid_gate_cache_max_entries = env::var("PAID_GATE_CACHE_MAX_ENTRIES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(100_000);
        let social_package_id = env::var("SOCIAL_PACKAGE_ID")
            .unwrap_or_else(|_| GENESIS_SOCIAL_PACKAGE_ID.to_string());

        let push_enabled = env::var("PUSH_ENABLED")
            .ok()
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);
        let presence_ttl_secs = env::var("PRESENCE_TTL_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(45);
        let push_notify_concurrency = env::var("PUSH_NOTIFY_CONCURRENCY")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(50)
            .max(1);
        let push_large_group_warn_members = env::var("PUSH_LARGE_GROUP_WARN_MEMBERS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(500);
        let apns_key_id = env::var("APNS_KEY_ID").ok();
        let apns_team_id = env::var("APNS_TEAM_ID").ok();
        let apns_bundle_id = env::var("APNS_BUNDLE_ID").ok();
        let apns_extra_bundle_ids = env::var("APNS_EXTRA_BUNDLE_IDS")
            .ok()
            .map(|raw| {
                raw.split(',')
                    .map(|id| id.trim().to_string())
                    .filter(|id| !id.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let apns_auth_key_path = env::var("APNS_AUTH_KEY_PATH").ok();
        let apns_auth_key = env::var("APNS_AUTH_KEY")
            .ok()
            .and_then(|raw| normalize_pem_env(&raw))
            .map(RedactedString);
        let apns_environment = env::var("APNS_ENVIRONMENT").unwrap_or_else(|_| "sandbox".to_string());
        let push_visible_alerts = env::var("PUSH_VISIBLE_ALERTS")
            .ok()
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);

        let realtime_enabled = env::var("REALTIME_ENABLED")
            .ok()
            .map(|v| v == "true" || v == "1")
            .unwrap_or(true);
        let redis_url = env::var("REDIS_URL").ok().filter(|v| !v.trim().is_empty());
        let public_groups_enabled = env::var("PUBLIC_GROUPS_ENABLED")
            .ok()
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);
        let public_group_buffer_size = env::var("PUBLIC_GROUP_BUFFER_SIZE")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(4096);
        let realtime_group_buffer_size = env::var("REALTIME_GROUP_BUFFER_SIZE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(256)
            .max(1);
        let realtime_user_feed_buffer_size = env::var("REALTIME_USER_FEED_BUFFER_SIZE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(512)
            .max(1);
        let ws_ping_interval_secs = env::var("WS_PING_INTERVAL_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(30);
        let presence_offline_grace_secs = env::var("PRESENCE_OFFLINE_GRACE_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3)
            .max(1);
        let workflow_enabled = env::var("WORKFLOW_ENABLED")
            .ok()
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);
        let internal_sync_secret = env::var("INTERNAL_SYNC_SECRET").ok();
        let workflow_expiry_sweep_interval_secs = env::var("WORKFLOW_EXPIRY_SWEEP_INTERVAL_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(300);
        let workflow_expiry_sweep_max_rows = env::var("WORKFLOW_EXPIRY_SWEEP_MAX_ROWS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(500);
        let begin_chat_notify_debounce_secs = env::var("BEGIN_CHAT_NOTIFY_DEBOUNCE_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3)
            .max(1);

        let config = Self {
            port,
            request_ttl_seconds,
            storage_type,
            membership_store_type,
            myso_rpc_url,
            groups_package_id,
            messaging_package_id,
            messaging_namespace_id,
            myso_json_rpc_url,
            myso_graphql_url,
            attribution_strict_verify,
            file_storage_publisher_url,
            file_storage_aggregator_url,
            file_storage_storage_epochs,
            file_storage_sync_interval_secs,
            file_storage_sync_batch_size,
            file_storage_sync_message_threshold,
            archive_backend,
            archive_namespace,
            r2_bucket,
            r2_endpoint,
            r2_access_key_id,
            r2_secret_access_key,
            r2_region,
            social_server_url,
            block_check_enabled,
            account_age_rules_enabled,
            block_cache_ttl_secs,
            block_cache_max_entries,
            paid_gate_enabled,
            paid_gate_cache_ttl_secs,
            paid_gate_cache_max_entries,
            social_package_id,
            push_enabled,
            presence_ttl_secs,
            push_notify_concurrency,
            push_large_group_warn_members,
            apns_key_id,
            apns_team_id,
            apns_bundle_id,
            apns_extra_bundle_ids,
            apns_auth_key_path,
            apns_auth_key,
            apns_environment,
            push_visible_alerts,
            realtime_enabled,
            redis_url,
            public_groups_enabled,
            public_group_buffer_size,
            realtime_group_buffer_size,
            realtime_user_feed_buffer_size,
            ws_ping_interval_secs,
            presence_offline_grace_secs,
            workflow_enabled,
            internal_sync_secret,
            workflow_expiry_sweep_interval_secs,
            workflow_expiry_sweep_max_rows,
            begin_chat_notify_debounce_secs,
        };

        info!("Configuration loaded: {}", config.redacted_debug());
        config
    }

    /// `Debug` output with every credential value replaced.
    ///
    /// The startup log used to print `{:?}` of the whole config, which put the R2
    /// secret key and the internal sync secret into every log drain. Redacting by
    /// value (rather than by field) means a credential added to `Config` later is
    /// still covered once it is listed here, and the derive stays untouched.
    pub fn redacted_debug(&self) -> String {
        let mut dump = format!("{:?}", self);
        // `apns_auth_key` needs no entry: its `Debug` already prints `<redacted>`.
        let database_url = self.postgres_database_url();
        let secrets = [
            self.r2_access_key_id.as_deref(),
            self.r2_secret_access_key.as_deref(),
            self.internal_sync_secret.as_deref(),
            self.apns_key_id.as_deref(),
            database_url.as_deref().and_then(url_password),
        ];
        for secret in secrets.into_iter().flatten() {
            // Very short values would shred unrelated text; none of the real
            // credentials are this short.
            if secret.len() >= 6 {
                dump = dump.replace(secret, "<redacted>");
            }
        }
        dump
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            port: 3000,
            request_ttl_seconds: 900,
            storage_type: StorageType::InMemory,
            membership_store_type: MembershipStoreType::InMemory,
            myso_rpc_url: String::new(),
            groups_package_id: String::new(),
            messaging_package_id: GENESIS_MESSAGING_PACKAGE_ID.to_string(),
            messaging_namespace_id: None,
            myso_json_rpc_url: None,
            myso_graphql_url: None,
            attribution_strict_verify: false,
            file_storage_publisher_url: DEFAULT_FILE_STORAGE_PUBLISHER_URL.to_string(),
            file_storage_aggregator_url: DEFAULT_FILE_STORAGE_AGGREGATOR_URL.to_string(),
            file_storage_storage_epochs: 5,
            file_storage_sync_interval_secs: 3600,
            file_storage_sync_batch_size: 100,
            file_storage_sync_message_threshold: 50,
            archive_backend: ArchiveBackendKind::FileStorage,
            archive_namespace: None,
            r2_bucket: None,
            r2_endpoint: None,
            r2_access_key_id: None,
            r2_secret_access_key: None,
            r2_region: "auto".to_string(),
            social_server_url: None,
            block_check_enabled: false,
            account_age_rules_enabled: false,
            block_cache_ttl_secs: 300,
            block_cache_max_entries: 100_000,
            paid_gate_enabled: false,
            paid_gate_cache_ttl_secs: 300,
            paid_gate_cache_max_entries: 100_000,
            social_package_id: GENESIS_SOCIAL_PACKAGE_ID.to_string(),
            push_enabled: false,
            presence_ttl_secs: 45,
            push_notify_concurrency: 50,
            push_large_group_warn_members: 500,
            apns_key_id: None,
            apns_team_id: None,
            apns_bundle_id: None,
            apns_extra_bundle_ids: Vec::new(),
            apns_auth_key_path: None,
            apns_auth_key: None,
            apns_environment: "sandbox".to_string(),
            push_visible_alerts: false,
            realtime_enabled: true,
            redis_url: None,
            public_groups_enabled: false,
            public_group_buffer_size: 4096,
            realtime_group_buffer_size: 256,
            realtime_user_feed_buffer_size: 512,
            ws_ping_interval_secs: 30,
            presence_offline_grace_secs: 3,
            workflow_enabled: false,
            internal_sync_secret: None,
            workflow_expiry_sweep_interval_secs: 300,
            workflow_expiry_sweep_max_rows: 500,
            begin_chat_notify_debounce_secs: 3,
        }
    }
}

/// A secret string whose `Debug` never shows the value (`Config` derives `Debug`).
#[derive(Clone, PartialEq, Eq)]
pub struct RedactedString(pub String);

impl std::fmt::Debug for RedactedString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

impl RedactedString {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// PEM from an env var: trimmed, surrounding quotes dropped, and literal `\n` turned into
/// newlines (dashboards often store a multi-line key on one line). `None` when empty.
pub fn normalize_pem_env(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.replace("\\n", "\n"))
}

/// Password inside `scheme://user:password@host/...`, if any.
fn url_password(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let userinfo = rest.split_once('@')?.0;
    let password = userinfo.split_once(':')?.1;
    (!password.is_empty()).then_some(password)
}

impl Config {
    pub fn uses_postgres_storage(&self) -> bool {
        matches!(self.storage_type, StorageType::Postgres(_))
    }

    pub fn inline_realtime_publish(&self) -> bool {
        self.realtime_enabled && !self.uses_postgres_storage()
    }

    pub fn postgres_database_url(&self) -> Option<String> {
        match &self.storage_type {
            StorageType::Postgres(url) => Some(url.clone()),
            StorageType::InMemory => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = Config::default();
        assert_eq!(config.port, 3000);
        assert_eq!(config.request_ttl_seconds, 900);
    }

    #[test]
    fn startup_log_never_contains_credentials() {
        let mut config = Config::default();
        config.r2_access_key_id = Some("AKIA-test-access-key".into());
        config.r2_secret_access_key = Some("super-secret-r2-value".into());
        config.internal_sync_secret = Some("change-me-in-production".into());
        let dump = config.redacted_debug();
        for secret in [
            "AKIA-test-access-key",
            "super-secret-r2-value",
            "change-me-in-production",
        ] {
            assert!(!dump.contains(secret), "{secret} leaked into: {dump}");
        }
        assert!(dump.contains("<redacted>"));
        // Everything else is still there for debugging.
        assert!(dump.contains("port:"));
    }

    #[test]
    fn startup_log_hides_database_password_and_apns_key() {
        let mut config = Config::default();
        config.storage_type = StorageType::Postgres(
            "postgresql://postgres:hunter2-db-password@db.internal:5432/railway".into(),
        );
        config.apns_auth_key = Some(RedactedString(
            "-----BEGIN PRIVATE KEY-----\nMIGTAgEAMBMG\n-----END PRIVATE KEY-----".into(),
        ));
        let dump = config.redacted_debug();
        assert!(!dump.contains("hunter2-db-password"), "db password leaked: {dump}");
        assert!(!dump.contains("BEGIN PRIVATE KEY"), "apns key leaked: {dump}");
        assert!(!dump.contains("MIGTAgEAMBMG"), "apns key leaked: {dump}");
        // Host stays visible for debugging connection issues.
        assert!(dump.contains("db.internal:5432"));
    }

    #[test]
    fn pem_env_accepts_escaped_newlines_and_quotes() {
        assert_eq!(
            normalize_pem_env("\"-----BEGIN PRIVATE KEY-----\\nabc\\n-----END PRIVATE KEY-----\"\n"),
            Some("-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----".to_string())
        );
        assert_eq!(normalize_pem_env("   "), None);
        assert_eq!(url_password("postgresql://u:p4ss@h:5432/db"), Some("p4ss"));
        assert_eq!(url_password("postgresql://h:5432/db"), None);
    }

    #[test]
    fn test_file_storage_defaults() {
        let config = Config::default();
        // Verify File Storage defaults point to testnet
        assert!(config.file_storage_publisher_url.contains("testnet"));
        assert!(config.file_storage_aggregator_url.contains("testnet"));
        assert_eq!(config.file_storage_storage_epochs, 5);
    }
}