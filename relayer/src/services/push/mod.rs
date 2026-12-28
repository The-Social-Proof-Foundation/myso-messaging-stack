//! Optional APNs / FCM / web push notifications (metadata-only payloads).

mod apns;
mod fcm;
pub mod retry_queue;
mod web_push;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use chrono::{DateTime, Utc};
use futures_util::stream::{self, StreamExt};
use tracing::{debug, info, warn};

use crate::auth::MembershipStore;
use crate::config::Config;
use crate::models::PushTokenRecord;
use crate::services::notification_push_store::{NotificationPushStore, WalletNotificationMode};
use crate::storage::StorageAdapter;

pub use apns::{ApnsClient, ApnsEnvironment, ApnsSendError};
pub use fcm::FcmClient;
pub use web_push::WebPushClient;
pub use retry_queue::PushRetryJob;

/// The message a push is about.
#[derive(Clone, Copy)]
pub struct PushMessage<'a> {
    pub group_id: &'a str,
    pub message_id: uuid::Uuid,
    pub sender: &'a str,
    pub attribution: &'a crate::models::MessageAttribution,
    pub message_kind: &'a str,
    pub message_wire: Option<&'a serde_json::Value>,
    pub paid_title: Option<&'a str>,
}

#[derive(Clone)]
pub struct PushService {
    enabled: bool,
    visible_alerts: bool,
    presence_ttl_secs: u64,
    notify_concurrency: usize,
    large_group_warn_members: usize,
    apns: Option<ApnsClient>,
    fcm: Option<FcmClient>,
    web_push: Option<WebPushClient>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PushSendOutcome {
    Sent,
    Pruned,
    Failed,
}

struct PushSendJob {
    member: String,
    token: PushTokenRecord,
    device_id: Option<String>,
    wallet_mode: WalletNotificationMode,
}

impl PushService {
    pub fn from_config(config: &Config) -> Self {
        let apns = if config.push_enabled {
            ApnsClient::from_config(config)
        } else {
            None
        };
        let fcm = if config.push_enabled {
            FcmClient::from_env()
        } else {
            None
        };
        let web_push = if config.push_enabled {
            WebPushClient::from_env()
        } else {
            None
        };
        if config.push_enabled && apns.is_none() && fcm.is_none() && web_push.is_none() {
            warn!("PUSH_ENABLED but no push credentials — push disabled");
        }
        Self {
            enabled: config.push_enabled
                && (apns.is_some() || fcm.is_some() || web_push.is_some()),
            visible_alerts: config.push_visible_alerts,
            presence_ttl_secs: config.presence_ttl_secs,
            notify_concurrency: config.push_notify_concurrency,
            large_group_warn_members: config.push_large_group_warn_members,
            apns,
            fcm,
            web_push,
        }
    }

    /// Test-only constructor with a pre-built APNs client.
    #[doc(hidden)]
    pub fn new_for_test(apns: ApnsClient, presence_ttl_secs: u64) -> Self {
        Self {
            enabled: true,
            visible_alerts: false,
            presence_ttl_secs,
            notify_concurrency: 50,
            large_group_warn_members: 500,
            apns: Some(apns),
            fcm: None,
            web_push: None,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn visible_alerts(&self) -> bool {
        self.visible_alerts
    }

    /// Notify offline group members about a new message (metadata-only).
    /// `only_recipient` narrows the fan-out to one member (reaction pushes go to the
    /// reacted-to message's author only, like Messages tapbacks).
    pub async fn notify_new_message(
        &self,
        storage: &Arc<dyn StorageAdapter>,
        membership_store: &Arc<dyn MembershipStore>,
        notification_push: &NotificationPushStore,
        push_visible_alerts: bool,
        group_id: &str,
        message_id: uuid::Uuid,
        sender: &str,
        attribution: &crate::models::MessageAttribution,
        message_kind: &str,
        only_recipient: Option<&str>,
        message_wire: Option<&serde_json::Value>,
        paid_title: Option<&str>,
    ) {
        if !self.is_enabled() || self.apns.is_none() {
            return;
        }

        let members = membership_store.list_member_addresses(group_id);
        let member_count = members.len();

        if member_count >= self.large_group_warn_members {
            warn!(
                "large group push fan-out: group={} members={} threshold={}",
                group_id, member_count, self.large_group_warn_members
            );
        }

        let recipients: Vec<String> = members
            .into_iter()
            .filter(|member| member != sender)
            .filter(|member| only_recipient.map_or(true, |only| only.eq_ignore_ascii_case(member)))
            .collect();

        let message = PushMessage {
            group_id,
            message_id,
            sender,
            attribution,
            message_kind,
            message_wire,
            paid_title,
        };
        self.push_to_recipients(
            storage,
            notification_push,
            push_visible_alerts,
            &message,
            recipients,
            member_count,
        )
        .await;
    }

    /// Pushes `recipients` that aren't recently active and haven't set the group to `none`.
    /// Public groups pick their own recipients (mentions, replies, announcements).
    pub async fn push_to_recipients(
        &self,
        storage: &Arc<dyn StorageAdapter>,
        notification_push: &NotificationPushStore,
        push_visible_alerts: bool,
        message: &PushMessage<'_>,
        recipients: Vec<String>,
        member_count: usize,
    ) {
        let PushMessage {
            group_id,
            message_id,
            sender,
            attribution,
            message_kind,
            message_wire,
            paid_title,
        } = *message;
        if !self.is_enabled() {
            return;
        }
        let Some(apns) = self.apns.as_ref() else {
            return;
        };
        let started = Instant::now();

        let presence = match storage
            .get_presence_last_seen_for_wallets(&recipients)
            .await
        {
            Ok(presence) => presence,
            Err(err) => {
                warn!("batch presence lookup failed for group {group_id}: {err}");
                HashMap::new()
            }
        };

        let inactive: Vec<String> = recipients
            .iter()
            .filter(|wallet| {
                !presence
                    .get(*wallet)
                    .map(|last_seen| self.is_recently_active_at(*last_seen))
                    .unwrap_or(false)
            })
            .cloned()
            .collect();
        let members_skipped_active = recipients.len().saturating_sub(inactive.len());
        let inactive_count = inactive.len();

        // Prefs after presence — only query mute for push-eligible wallets.
        let muted = match storage
            .list_notification_modes(group_id, &inactive)
            .await
        {
            Ok(modes) => modes
                .into_iter()
                .filter(|(_, mode)| mode == "none")
                .map(|(wallet, _)| wallet)
                .collect::<std::collections::HashSet<_>>(),
            Err(err) => {
                warn!("batch notification prefs lookup failed for group {group_id}: {err}");
                std::collections::HashSet::new()
            }
        };
        let push_recipients: Vec<String> = inactive
            .into_iter()
            .filter(|wallet| !muted.contains(wallet))
            .collect();



        let tokens_by_wallet = match storage.list_push_tokens_for_wallets(&push_recipients).await {
            Ok(tokens) => tokens,
            Err(err) => {
                warn!("batch push token lookup failed for group {group_id}: {err}");
                return;
            }
        };

        let mut jobs = Vec::new();
        for member in &push_recipients {
            let wallet_mode = notification_push.get_wallet_mode(member);
            if wallet_mode == WalletNotificationMode::None {
                continue;
            }
            let device_keys = notification_push.list_device_keys_for_wallets(&[member.clone()]);
            let Some(tokens) = tokens_by_wallet.get(member) else {
                continue;
            };
            for token in tokens {
                if !ApnsClient::is_ios_token(token) {
                    debug!("skip push token for {} — platform {}", member, token.platform);
                    continue;
                }
                if !apns.supports_token_environment(token) {
                    debug!(
                        "skip push token for {} — environment {} not supported by server {:?}",
                        member,
                        token.environment,
                        apns.environment()
                    );
                    continue;
                }
                let device_id = token
                    .device_id
                    .clone()
                    .or_else(|| {
                        if device_keys.len() == 1 {
                            Some(device_keys[0].device_id.clone())
                        } else {
                            None
                        }
                    });
                jobs.push(PushSendJob {
                    member: member.clone(),
                    token: token.clone(),
                    device_id,
                    wallet_mode,
                });
            }
        }

        let token_count = jobs.len();
        let concurrency = self.notify_concurrency.max(1);
        let apns = apns.clone();
        let storage = Arc::clone(storage);
        let notification_push = notification_push.clone();
        let group_id_owned = group_id.to_string();
        let attribution = attribution.clone();
        let sender_wallet = sender.to_string();
        // Shared across the fan-out; each job only borrows it.
        let message_wire = message_wire.cloned().map(Arc::new);

        let outcomes: Vec<PushSendOutcome> = stream::iter(jobs)
            .map(|job| {
                let apns = apns.clone();
                let storage = Arc::clone(&storage);
                let notification_push = notification_push.clone();
                let group_id = group_id_owned.clone();
                let attribution = attribution.clone();
                let sender_wallet = sender_wallet.clone();
                let message_wire = message_wire.clone();
                async move {
                    let encrypted_notification = job
                        .device_id
                        .as_deref()
                        .and_then(|device_id| {
                            notification_push
                                .get_envelope(message_id, device_id)
                                .map(|bytes| {
                                    base64::Engine::encode(
                                        &base64::engine::general_purpose::STANDARD,
                                        bytes,
                                    )
                                })
                        });
                    let send_alert = push_visible_alerts
                        && job.wallet_mode == WalletNotificationMode::All;
                    let result = if send_alert {
                        send_with_topic_fallback(&storage, &apns, &job.token, |token| {
                            let apns = &apns;
                            let group_id = &group_id;
                            let sender_wallet = &sender_wallet;
                            let encrypted_notification = encrypted_notification.as_deref();
                            let message_wire = message_wire.as_deref();
                            let attribution = &attribution;
                            async move {
                                apns.send_new_message_alert(
                                    &token,
                                    group_id,
                                    message_id,
                                    sender_wallet,
                                    message_kind,
                                    encrypted_notification,
                                    message_wire,
                                    attribution,
                                    paid_title,
                                )
                                .await
                            }
                        })
                        .await
                    } else {
                        send_with_topic_fallback(&storage, &apns, &job.token, |token| {
                            let apns = &apns;
                            let group_id = &group_id;
                            let attribution = &attribution;
                            async move { apns.send_new_message(&token, group_id, attribution).await }
                        })
                        .await
                    };
                    match result {
                        Ok(()) => PushSendOutcome::Sent,
                        Err(ApnsSendError::Unregistered) => {
                            info!(
                                "pruning unregistered APNs token for wallet {} token {}",
                                job.member, job.token.token
                            );
                            if let Err(err) = storage
                                .delete_push_token(&job.member, &job.token.token)
                                .await
                            {
                                warn!(
                                    "failed to delete unregistered push token for {}: {}",
                                    job.member, err
                                );
                            }
                            PushSendOutcome::Pruned
                        }
                        Err(ApnsSendError::InvalidToken) => {
                            warn!("invalid APNs token for {}: {}", job.member, job.token.token);
                            PushSendOutcome::Failed
                        }
                        Err(ApnsSendError::WrongTopic) => {
                            warn!(
                                "APNs token for {} matches no configured app topic: {}",
                                job.member, job.token.token
                            );
                            PushSendOutcome::Failed
                        }
                        Err(ApnsSendError::Transient(err)) => {
                            warn!(
                                "transient APNs send failure for {} (queued for retry): {}",
                                job.member, err
                            );
                            let retry = if send_alert {
                                PushRetryJob::NewMessageAlert {
                                    group_id: group_id.clone(),
                                    message_id,
                                    sender: sender_wallet.clone(),
                                    message_kind: message_kind.to_string(),
                                    encrypted_notification: encrypted_notification.clone(),
                                    message_wire: message_wire.as_deref().cloned(),
                                    attribution: attribution.clone(),
                                    paid_title: paid_title.map(str::to_string),
                                }
                            } else {
                                PushRetryJob::NewMessage {
                                    group_id: group_id.clone(),
                                    attribution: attribution.clone(),
                                }
                            };
                            retry_queue::enqueue(&job.member, &job.token, &retry, &err).await;
                            PushSendOutcome::Failed
                        }
                        Err(ApnsSendError::EnvironmentMismatch) => {
                            debug!("skip push token for {} — environment mismatch", job.member);
                            PushSendOutcome::Failed
                        }
                        Err(ApnsSendError::Other(err)) => {
                            warn!("APNs send failed for {}: {}", job.member, err);
                            PushSendOutcome::Failed
                        }
                    }
                }
            })
            .buffer_unordered(concurrency)
            .collect()
            .await;

        let mut tokens_sent = 0usize;
        let mut tokens_pruned = 0usize;
        let mut tokens_failed = 0usize;
        for outcome in outcomes {
            match outcome {
                PushSendOutcome::Sent => tokens_sent += 1,
                PushSendOutcome::Pruned => tokens_pruned += 1,
                PushSendOutcome::Failed => tokens_failed += 1,
            }
        }

        info!(
            "push notify complete group={} members={} inactive={} tokens={} duration_ms={} sent={} pruned={} failed={} skipped_active={}",
            group_id,
            member_count,
            inactive_count,
            token_count,
            started.elapsed().as_millis(),
            tokens_sent,
            tokens_pruned,
            tokens_failed,
            members_skipped_active
        );
    }

    /// Notify an offline wallet about a new workflow inbox item (metadata-only).
    pub async fn notify_workflow_item(
        &self,
        storage: &Arc<dyn StorageAdapter>,
        recipient: &str,
        item_type: &str,
        item_id: &str,
    ) {
        if !self.is_enabled() {
            return;
        }
        if self.is_recently_active(storage, recipient).await {
            debug!("skip workflow push for {recipient} — recently active");
            return;
        }
        let tokens = match storage.list_push_tokens_for_wallet(recipient).await {
            Ok(tokens) => tokens,
            Err(err) => {
                warn!("list push tokens for {recipient} failed: {err}");
                return;
            }
        };
        for token in tokens {
            if let Some(apns) = self.apns.as_ref() {
                if ApnsClient::is_ios_token(&token) && apns.supports_token_environment(&token) {
                    let sent = send_with_topic_fallback(storage, apns, &token, |token| async move {
                        apns.send_workflow_item(&token, item_type, item_id).await
                    })
                    .await;
                    match sent {
                        Ok(()) => {}
                        Err(ApnsSendError::Unregistered) => {
                            let _ = storage.delete_push_token(recipient, &token.token).await;
                        }
                        Err(ApnsSendError::Transient(err)) => {
                            warn!("workflow APNs send failed for {recipient} (queued for retry): {err}");
                            let retry = PushRetryJob::WorkflowItem {
                                item_type: item_type.to_string(),
                                item_id: item_id.to_string(),
                            };
                            retry_queue::enqueue(recipient, &token, &retry, &err).await;
                        }
                        Err(err) => warn!("workflow APNs send failed for {recipient}: {err}"),
                    }
                }
            }
            if let Some(fcm) = self.fcm.as_ref() {
                if FcmClient::is_fcm_token(&token) {
                    if let Err(err) = fcm.send_workflow_item(&token, item_type, item_id).await {
                        warn!("workflow FCM send failed for {recipient}: {err}");
                    }
                }
            }
            if let Some(web) = self.web_push.as_ref() {
                if WebPushClient::is_web_token(&token) {
                    if let Err(err) = web.send_workflow_item(&token, item_type, item_id).await {
                        warn!("workflow web push failed for {recipient}: {err}");
                    }
                }
            }
        }
    }

    /// Repeats a queued APNs send (called by [`retry_queue::run_retry_worker`]). A recipient
    /// who came back online since the first attempt already has the message, so that counts
    /// as delivered.
    pub(crate) async fn redeliver(
        &self,
        storage: &Arc<dyn StorageAdapter>,
        wallet: &str,
        token: &PushTokenRecord,
        job: &PushRetryJob,
    ) -> Result<(), ApnsSendError> {
        let Some(apns) = self.apns.as_ref().filter(|_| self.enabled) else {
            return Err(ApnsSendError::Other("push disabled".to_string()));
        };
        if self.is_recently_active(storage, wallet).await {
            debug!("drop push retry for {wallet} — recipient active again");
            return Ok(());
        }
        send_with_topic_fallback(storage, apns, token, |token| async move {
            Self::redeliver_once(apns, &token, job).await
        })
        .await
    }

    async fn redeliver_once(
        apns: &ApnsClient,
        token: &PushTokenRecord,
        job: &PushRetryJob,
    ) -> Result<(), ApnsSendError> {
        match job {
            PushRetryJob::NewMessage { group_id, attribution } => {
                apns.send_new_message(token, group_id, attribution).await
            }
            PushRetryJob::NewMessageAlert {
                group_id,
                message_id,
                sender,
                message_kind,
                encrypted_notification,
                message_wire,
                attribution,
                paid_title,
            } => {
                apns.send_new_message_alert(
                    token,
                    group_id,
                    *message_id,
                    sender,
                    message_kind,
                    encrypted_notification.as_deref(),
                    message_wire.as_ref(),
                    attribution,
                    paid_title.as_deref(),
                )
                .await
            }
            PushRetryJob::WorkflowItem { item_type, item_id } => {
                apns.send_workflow_item(token, item_type, item_id).await
            }
        }
    }

    fn is_recently_active_at(&self, last_seen: DateTime<Utc>) -> bool {
        is_wallet_recently_active(last_seen, self.presence_ttl_secs)
    }

    async fn is_recently_active(
        &self,
        storage: &Arc<dyn StorageAdapter>,
        wallet: &str,
    ) -> bool {
        let Ok(Some(last_seen)) = storage.get_presence_last_seen(wallet).await else {
            return false;
        };
        self.is_recently_active_at(last_seen)
    }
}

async fn send_with_topic_fallback<F, Fut>(
    storage: &Arc<dyn StorageAdapter>,
    apns: &ApnsClient,
    token: &PushTokenRecord,
    send: F,
) -> Result<(), ApnsSendError>
where
    F: Fn(PushTokenRecord) -> Fut,
    Fut: std::future::Future<Output = Result<(), ApnsSendError>>,
{
    match send(token.clone()).await {
        Err(ApnsSendError::WrongTopic) => {}
        other => return other,
    }
    for topic in apns.alternate_topics(token) {
        let mut retry = token.clone();
        retry.app_bundle_id = Some(topic.clone());
        match send(retry.clone()).await {
            Ok(()) => {
                info!(
                    "APNs token for {} belongs to {}; remembering it",
                    token.wallet, topic
                );
                if let Err(err) = storage.upsert_push_token(retry).await {
                    warn!("failed to save APNs topic for {}: {}", token.wallet, err);
                }
                return Ok(());
            }
            Err(ApnsSendError::WrongTopic) => continue,
            Err(err) => return Err(err),
        }
    }
    Err(ApnsSendError::WrongTopic)
}

fn is_wallet_recently_active(last_seen: DateTime<Utc>, presence_ttl_secs: u64) -> bool {
    let elapsed = Utc::now().signed_duration_since(last_seen);
    elapsed.num_seconds() >= 0 && (elapsed.num_seconds() as u64) < presence_ttl_secs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_disabled_by_default() {
        let service = PushService::from_config(&Config::default());
        assert!(!service.is_enabled());
    }

    #[test]
    fn push_enabled_without_credentials_stays_disabled() {
        let mut config = Config::default();
        config.push_enabled = true;
        let service = PushService::from_config(&config);
        assert!(!service.is_enabled());
    }

    #[test]
    fn push_reads_concurrency_from_config() {
        let mut config = Config::default();
        config.push_notify_concurrency = 25;
        config.push_large_group_warn_members = 1000;
        let service = PushService::from_config(&config);
        assert_eq!(service.notify_concurrency, 25);
        assert_eq!(service.large_group_warn_members, 1000);
    }

    #[tokio::test]
    async fn wrong_topic_retries_other_app_and_remembers_it() {
        let storage: Arc<dyn StorageAdapter> = Arc::new(crate::storage::InMemoryStorage::new());
        let apns = ApnsClient::from_test_http(
            "http://127.0.0.1:1".to_string(),
            "com.projectyz.dev".to_string(),
            ApnsEnvironment::Production,
        )
        .with_extra_topics(vec!["com.projectyz.app".to_string()]);
        let token = PushTokenRecord {
            wallet: "0xabc".to_string(),
            platform: "ios".to_string(),
            token: "a".repeat(64),
            environment: "production".to_string(),
            device_id: None,
            app_bundle_id: None,
            updated_at: Utc::now(),
        };
        storage.upsert_push_token(token.clone()).await.unwrap();
        let attempts = std::sync::Mutex::new(Vec::new());

        let result = send_with_topic_fallback(&storage, &apns, &token, |t| {
            attempts.lock().unwrap().push(t.app_bundle_id.clone());
            let ok = t.app_bundle_id.as_deref() == Some("com.projectyz.app");
            async move { if ok { Ok(()) } else { Err(ApnsSendError::WrongTopic) } }
        })
        .await;

        assert!(result.is_ok());
        assert_eq!(
            *attempts.lock().unwrap(),
            vec![None, Some("com.projectyz.app".to_string())]
        );
        let saved = storage.list_push_tokens_for_wallet("0xabc").await.unwrap();
        assert_eq!(saved[0].app_bundle_id.as_deref(), Some("com.projectyz.app"));
    }

    #[tokio::test]
    async fn wrong_topic_with_no_alternative_reports_wrong_topic() {
        let storage: Arc<dyn StorageAdapter> = Arc::new(crate::storage::InMemoryStorage::new());
        let apns = ApnsClient::from_test_http(
            "http://127.0.0.1:1".to_string(),
            "com.projectyz.dev".to_string(),
            ApnsEnvironment::Production,
        );
        let token = PushTokenRecord {
            wallet: "0xabc".to_string(),
            platform: "ios".to_string(),
            token: "a".repeat(64),
            environment: "production".to_string(),
            device_id: None,
            app_bundle_id: None,
            updated_at: Utc::now(),
        };
        let result = send_with_topic_fallback(&storage, &apns, &token, |_| async {
            Err(ApnsSendError::WrongTopic)
        })
        .await;
        assert_eq!(result, Err(ApnsSendError::WrongTopic));
    }

    #[test]
    fn recently_active_respects_ttl() {
        let recent = Utc::now() - chrono::Duration::seconds(10);
        assert!(is_wallet_recently_active(recent, 45));
        let stale = Utc::now() - chrono::Duration::seconds(60);
        assert!(!is_wallet_recently_active(stale, 45));
    }
}
