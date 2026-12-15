//! Hands each new public-group message to dripdrop-backend for automatic moderation.
//! The backend answers later through the `/internal/public-*` routes; posting never waits.

use std::sync::Arc;
use std::time::Duration;

use reqwest::Client;
use serde::Serialize;
use tracing::warn;
use uuid::Uuid;

const INTERNAL_SYNC_HEADER: &str = "x-internal-sync-secret";
const ATTEMPTS: u32 = 4;

#[derive(Clone, Default)]
pub struct PublicModerationNotifier {
    inner: Option<Arc<Inner>>,
}

struct Inner {
    client: Client,
    url: String,
    secret: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicAttachmentScan {
    pub id: Uuid,
    pub mime_type: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicScanJob {
    pub message_id: Uuid,
    pub group_id: String,
    pub sender: String,
    pub kind: String,
    pub text: String,
    pub attachments: Vec<PublicAttachmentScan>,
    pub link_hosts: Vec<String>,
    pub created_at: String,
}

impl PublicModerationNotifier {
    pub fn disabled() -> Self {
        Self { inner: None }
    }

    /// Needs `PUBLIC_MODERATION_URL` and `INTERNAL_SYNC_SECRET`; otherwise nothing is sent.
    pub fn from_env() -> Self {
        let url = env_value("PUBLIC_MODERATION_URL");
        let secret = env_value("INTERNAL_SYNC_SECRET");
        match (url, secret) {
            (Some(url), Some(secret)) => {
                let client = Client::builder()
                    .timeout(Duration::from_secs(10))
                    .build()
                    .unwrap_or_else(|_| Client::new());
                Self {
                    inner: Some(Arc::new(Inner {
                        client,
                        url,
                        secret,
                    })),
                }
            }
            (Some(_), None) => {
                warn!("public moderation DISABLED: PUBLIC_MODERATION_URL is set but INTERNAL_SYNC_SECRET is missing");
                Self::disabled()
            }
            _ => Self::disabled(),
        }
    }

    pub fn is_active(&self) -> bool {
        self.inner.is_some()
    }

    pub fn submit(&self, job: PublicScanJob) {
        let Some(inner) = self.inner.clone() else {
            return;
        };
        tokio::spawn(async move {
            for attempt in 0..ATTEMPTS {
                match post_once(&inner, &job).await {
                    Ok(()) => return,
                    Err(e) => {
                        warn!(attempt, message_id = %job.message_id, "public moderation submit failed: {e}");
                        tokio::time::sleep(Duration::from_millis(500 * 2u64.pow(attempt))).await;
                    }
                }
            }
            warn!(message_id = %job.message_id, "public moderation submit gave up");
        });
    }
}

async fn post_once(inner: &Inner, job: &PublicScanJob) -> Result<(), String> {
    let res = inner
        .client
        .post(&inner.url)
        .header(INTERNAL_SYNC_HEADER, &inner.secret)
        .json(job)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = res.status();
    if status.is_success() {
        Ok(())
    } else {
        let body = res.text().await.unwrap_or_default();
        Err(format!("HTTP {status}: {body}"))
    }
}

fn env_value(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_does_nothing() {
        let notifier = PublicModerationNotifier::disabled();
        assert!(!notifier.is_active());
    }
}
