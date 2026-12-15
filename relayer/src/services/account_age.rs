//! Account age for public-group abuse rules, from the social server's profile `created_at`.
//!
//! A wallet without a profile counts as brand new. A failed lookup fails open (no age rules
//! for that post) so a social-server outage doesn't stop people posting.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use reqwest::Client;
use serde::Deserialize;
use tracing::warn;

use crate::config::Config;

/// Ages are cached this long; once an account is older than every rule it's cached for good.
const CACHE_TTL: Duration = Duration::from_secs(600);
const CACHE_MAX: usize = 50_000;
/// The oldest age any rule looks at (no links under 7 days).
const OLDEST_RULE: Duration = Duration::from_secs(7 * 86_400);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountAge {
    Known(Duration),
    /// Not configured, or the lookup failed.
    Unknown,
}

#[derive(Deserialize)]
struct ProfileAge {
    created_at: Option<i64>,
}

#[derive(Deserialize)]
struct ProfileName {
    username: Option<String>,
    display_name: Option<String>,
}

/// Names are cached this long for reaction pushes.
const NAME_TTL: Duration = Duration::from_secs(3600);
const NAME_LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone)]
pub struct AccountAgeService {
    base_url: Option<String>,
    /// Social server for profile names; set even when the age rules are off.
    profiles_url: Option<String>,
    names: Arc<RwLock<HashMap<String, (Option<String>, Instant)>>>,
    client: Client,
    /// Wallet → profile creation time (ms; `None` = no profile) and when it was fetched.
    cache: Arc<RwLock<HashMap<String, (Option<i64>, Instant)>>>,
}

impl AccountAgeService {
    pub fn from_config(config: &Config) -> Self {
        let mut service =
            Self::new(config.social_server_url.clone().filter(|_| config.account_age_rules_enabled));
        service.profiles_url = config.social_server_url.clone();
        service
    }

    /// "@handle", else the display name; None when unknown or the lookup fails.
    pub async fn display_name(&self, wallet: &str) -> Option<String> {
        let base = self.profiles_url.as_deref()?;
        let wallet = wallet.to_ascii_lowercase();
        if let Some((name, fetched)) = self
            .names
            .read()
            .expect("profile name cache poisoned")
            .get(&wallet)
            .cloned()
        {
            if fetched.elapsed() < NAME_TTL {
                return name;
            }
        }
        let url = format!("{}/profiles/address/{wallet}", base.trim_end_matches('/'));
        let response = self
            .client
            .get(&url)
            .timeout(NAME_LOOKUP_TIMEOUT)
            .send()
            .await
            .ok()?;
        let name = if response.status().is_success() {
            let profile: ProfileName = response.json().await.ok()?;
            profile
                .username
                .filter(|u| !u.trim().is_empty())
                .map(|u| format!("@{}", u.trim()))
                .or_else(|| profile.display_name.filter(|d| !d.trim().is_empty()))
        } else if response.status() == reqwest::StatusCode::NOT_FOUND {
            None
        } else {
            return None;
        };
        let mut names = self.names.write().expect("profile name cache poisoned");
        if names.len() >= CACHE_MAX {
            names.retain(|_, (_, fetched)| fetched.elapsed() < NAME_TTL);
        }
        names.insert(wallet, (name.clone(), Instant::now()));
        name
    }

    pub fn new(base_url: Option<String>) -> Self {
        Self {
            profiles_url: base_url.clone(),
            names: Arc::new(RwLock::new(HashMap::new())),
            base_url,
            client: Client::new(),
            cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub async fn age(&self, wallet: &str, now_ms: i64) -> AccountAge {
        let Some(base) = self.base_url.as_deref() else {
            return AccountAge::Unknown;
        };
        let wallet = wallet.to_ascii_lowercase();
        let cached = self
            .cache
            .read()
            .expect("account age cache poisoned")
            .get(&wallet)
            .copied();
        let created_at = match cached {
            Some((created, fetched)) if fetched.elapsed() < CACHE_TTL || is_settled(created, now_ms) => {
                created
            }
            _ => match self.fetch(base, &wallet).await {
                Ok(created) => {
                    let mut cache = self.cache.write().expect("account age cache poisoned");
                    if cache.len() >= CACHE_MAX {
                        cache.retain(|_, (created, fetched)| {
                            fetched.elapsed() < CACHE_TTL || is_settled(*created, now_ms)
                        });
                    }
                    cache.insert(wallet, (created, Instant::now()));
                    created
                }
                Err(e) => {
                    warn!("account age lookup for {wallet} failed: {e}");
                    return AccountAge::Unknown;
                }
            },
        };
        AccountAge::Known(age_from(created_at, now_ms))
    }

    async fn fetch(&self, base: &str, wallet: &str) -> Result<Option<i64>, String> {
        let url = format!("{}/profiles/address/{wallet}", base.trim_end_matches('/'));
        let response = self.client.get(&url).send().await.map_err(|e| e.to_string())?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(format!("social server returned {}", response.status()));
        }
        let profile: ProfileAge = response.json().await.map_err(|e| e.to_string())?;
        Ok(profile.created_at)
    }

    #[cfg(test)]
    fn seed(&self, wallet: &str, created_at: Option<i64>) {
        self.cache
            .write()
            .expect("account age cache poisoned")
            .insert(wallet.to_string(), (created_at, Instant::now()));
    }
}

fn age_from(created_at_ms: Option<i64>, now_ms: i64) -> Duration {
    created_at_ms
        .map(|created| Duration::from_millis(u64::try_from(now_ms - created).unwrap_or(0)))
        .unwrap_or(Duration::ZERO)
}

fn is_settled(created_at_ms: Option<i64>, now_ms: i64) -> bool {
    age_from(created_at_ms, now_ms) >= OLDEST_RULE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unconfigured_is_unknown() {
        assert_eq!(AccountAgeService::new(None).age("0xa", 0).await, AccountAge::Unknown);
    }

    #[tokio::test]
    async fn missing_profile_is_brand_new_and_ages_come_from_created_at() {
        let service = AccountAgeService::new(Some("http://unused.invalid".into()));
        service.seed("0xnew", None);
        service.seed("0xold", Some(1_000));
        assert_eq!(service.age("0xNEW", 10_000).await, AccountAge::Known(Duration::ZERO));
        assert_eq!(
            service.age("0xold", 61_000).await,
            AccountAge::Known(Duration::from_secs(60))
        );
    }

    #[tokio::test]
    async fn failed_lookup_fails_open() {
        let service = AccountAgeService::new(Some("http://127.0.0.1:9".into()));
        assert_eq!(service.age("0xa", 0).await, AccountAge::Unknown);
    }
}
