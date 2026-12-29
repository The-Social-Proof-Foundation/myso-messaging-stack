//! Which addresses are agents, and who owns them, from the social server's index of on-chain
//! sub-agent registrations. The relayer trusts this, not what a request says about itself, to
//! keep an agent out of any chat its owner can't read (`messaging::ensure_agent_oversight`).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use tracing::warn;

use crate::auth::MembershipStore;
use crate::auth::MessagingPermission;
use crate::handlers::messages::ApiError;

/// Registrations are rare, so a lookup (agent or not) is reused for this long.
const CACHE_TTL: Duration = Duration::from_secs(300);
const CACHE_MAX_ENTRIES: usize = 50_000;

#[derive(Debug, thiserror::Error)]
#[error("agent owner lookup failed: {0}")]
pub struct LookupError(pub String);

#[async_trait]
pub trait AgentOwnerLookup: Send + Sync {
    /// The owner of `address` when it is a registered agent; `None` for anyone else.
    async fn owner_of(&self, address: &str) -> Result<Option<String>, LookupError>;
}

/// `GET {social}/sub-agents/:address/owner` (404 = not an agent).
pub struct SocialServerLookup {
    base_url: String,
    client: Client,
}

impl SocialServerLookup {
    pub fn new(base_url: String) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            client: Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap_or_default(),
        }
    }
}

#[derive(Deserialize)]
struct OwnerResponse {
    principal_owner: String,
}

#[async_trait]
impl AgentOwnerLookup for SocialServerLookup {
    async fn owner_of(&self, address: &str) -> Result<Option<String>, LookupError> {
        let url = format!("{}/sub-agents/{address}/owner", self.base_url);
        let response = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| LookupError(e.to_string()))?;
        match response.status() {
            StatusCode::NOT_FOUND => Ok(None),
            status if status.is_success() => response
                .json::<OwnerResponse>()
                .await
                .map(|body| Some(body.principal_owner.to_ascii_lowercase()))
                .map_err(|e| LookupError(e.to_string())),
            status => Err(LookupError(format!("social server returned {status}"))),
        }
    }
}

pub struct AgentOwners {
    lookup: Arc<dyn AgentOwnerLookup>,
    cache: RwLock<HashMap<String, (Option<String>, Instant)>>,
}

impl AgentOwners {
    pub fn new(lookup: Arc<dyn AgentOwnerLookup>) -> Self {
        Self {
            lookup,
            cache: RwLock::new(HashMap::new()),
        }
    }

    pub async fn owner_of(&self, address: &str) -> Result<Option<String>, LookupError> {
        let key = address.to_ascii_lowercase();
        if let Ok(cache) = self.cache.read() {
            if let Some((owner, at)) = cache.get(&key) {
                if at.elapsed() <= CACHE_TTL {
                    return Ok(owner.clone());
                }
            }
        }
        let owner = self.lookup.owner_of(&key).await?;
        if let Ok(mut cache) = self.cache.write() {
            if cache.len() >= CACHE_MAX_ENTRIES {
                cache.retain(|_, (_, at)| at.elapsed() <= CACHE_TTL);
                if cache.len() >= CACHE_MAX_ENTRIES {
                    cache.clear();
                }
            }
            cache.insert(key, (owner.clone(), Instant::now()));
        }
        Ok(owner)
    }
}

static SHARED: OnceLock<Option<AgentOwners>> = OnceLock::new();

/// From `SOCIAL_SERVER_URL`; `None` (no lookups) when unset.
pub fn shared() -> Option<&'static AgentOwners> {
    SHARED
        .get_or_init(|| {
            std::env::var("SOCIAL_SERVER_URL")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .map(|url| AgentOwners::new(Arc::new(SocialServerLookup::new(url))))
        })
        .as_ref()
}

/// Installs the process-wide lookup before first use (tests). False when already set.
pub fn install(owners: AgentOwners) -> bool {
    SHARED.set(Some(owners)).is_ok()
}

/// The owner of `address` if it is an agent. A failed lookup counts as "not an agent" so a
/// social-server outage can't stop messaging; sends still fall back to message attribution.
pub async fn known_owner(address: &str) -> Option<String> {
    let owners = shared()?;
    match owners.owner_of(address).await {
        Ok(owner) => owner,
        Err(err) => {
            warn!(%address, "agent owner lookup failed, not gating: {err}");
            None
        }
    }
}

/// 403 `AGENT_OVERSIGHT_REQUIRED` unless `owner` can read `group_id`.
pub fn require_oversight(
    membership: &dyn MembershipStore,
    group_id: &str,
    owner: Option<&str>,
) -> Result<(), ApiError> {
    if owner.is_some_and(|owner| {
        membership.has_permission(group_id, owner, MessagingPermission::MessagingReader)
    }) {
        return Ok(());
    }
    Err(ApiError::ForbiddenWithCode {
        code: "AGENT_OVERSIGHT_REQUIRED",
        message: "Call messaging::ensure_agent_oversight before the agent acts in this group"
            .to_string(),
    })
}

/// Gates a request from `sender` in `group_id`: agents need their owner to be able to read it.
pub async fn gate_agent(
    membership: &dyn MembershipStore,
    group_id: &str,
    sender: &str,
) -> Result<(), ApiError> {
    match known_owner(sender).await {
        Some(owner) => require_oversight(membership, group_id, Some(&owner)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fixed {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl AgentOwnerLookup for Fixed {
        async fn owner_of(&self, address: &str) -> Result<Option<String>, LookupError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok((address == "0xa9e47").then(|| "0x0e".to_string()))
        }
    }

    #[tokio::test]
    async fn caches_agents_and_humans() {
        let lookup = Arc::new(Fixed {
            calls: AtomicUsize::new(0),
        });
        let owners = AgentOwners::new(lookup.clone());
        assert_eq!(owners.owner_of("0xA9E47").await.unwrap().as_deref(), Some("0x0e"));
        assert_eq!(owners.owner_of("0xa9e47").await.unwrap().as_deref(), Some("0x0e"));
        assert_eq!(owners.owner_of("0xb0b").await.unwrap(), None);
        assert_eq!(owners.owner_of("0xb0b").await.unwrap(), None);
        assert_eq!(lookup.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn social_server_404_means_not_an_agent() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/sub-agents/0xa9e47/owner"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "derived_address": "0xa9e47",
                "account_id": "0xacc",
                "principal_owner": "0x0E",
                "active": true
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/sub-agents/0xb0b/owner"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let lookup = SocialServerLookup::new(server.uri());
        assert_eq!(lookup.owner_of("0xa9e47").await.unwrap().as_deref(), Some("0x0e"));
        assert_eq!(lookup.owner_of("0xb0b").await.unwrap(), None);
    }
}
