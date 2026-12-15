//! Block check service — queries myso-social-server for bidirectional profile blocks.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use reqwest::Client;
use tracing::{debug, warn};

use crate::config::Config;

#[derive(Debug, Clone)]
struct CacheEntry {
    blocked: bool,
    inserted_at: Instant,
}

fn canonical_pair(a: &str, b: &str) -> (String, String) {
    if a <= b {
        (a.to_string(), b.to_string())
    } else {
        (b.to_string(), a.to_string())
    }
}

/// Checks whether either wallet blocked the other via social-server HTTP + local LRU cache.
#[derive(Clone)]
pub struct BlockCheckService {
    enabled: bool,
    base_url: Option<String>,
    client: Client,
    cache_ttl: Duration,
    cache_max_entries: usize,
    cache: Arc<RwLock<HashMap<(String, String), CacheEntry>>>,
    blocked_lists: Arc<RwLock<HashMap<String, (Vec<String>, Instant)>>>,
}

/// Pages of `/profiles/:wallet/blocked` read for one wallet's list.
const BLOCKED_LIST_PAGE_LIMIT: usize = 100;
const BLOCKED_LIST_MAX_PAGES: usize = 20;

impl BlockCheckService {
    pub fn from_config(config: &Config) -> Self {
        Self {
            enabled: config.block_check_enabled,
            base_url: config.social_server_url.clone(),
            client: Client::new(),
            cache_ttl: Duration::from_secs(config.block_cache_ttl_secs),
            cache_max_entries: config.block_cache_max_entries,
            cache: Arc::new(RwLock::new(HashMap::new())),
            blocked_lists: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Wallets `wallet` blocked (lowercased), cached for the block cache TTL. Empty when block
    /// checks are off; an error when the social server can't be read.
    pub async fn blocked_by(&self, wallet: &str) -> Result<Vec<String>, BlockCheckError> {
        if !self.is_enabled() {
            return Ok(Vec::new());
        }
        let wallet = wallet.to_ascii_lowercase();
        if let Ok(lists) = self.blocked_lists.read() {
            if let Some((list, at)) = lists.get(&wallet) {
                if at.elapsed() <= self.cache_ttl {
                    return Ok(list.clone());
                }
            }
        }
        let base = self
            .base_url
            .as_ref()
            .ok_or(BlockCheckError::NotConfigured)?
            .trim_end_matches('/')
            .to_string();
        let mut out: Vec<String> = Vec::new();
        for page in 1..=BLOCKED_LIST_MAX_PAGES {
            let url = format!("{base}/profiles/{wallet}/blocked?page={page}&limit={BLOCKED_LIST_PAGE_LIMIT}");
            let response = self
                .client
                .get(&url)
                .send()
                .await
                .map_err(|e| BlockCheckError::Http(e.to_string()))?;
            if !response.status().is_success() {
                return Err(BlockCheckError::Http(format!("social server returned {}", response.status())));
            }
            let body: serde_json::Value = response
                .json()
                .await
                .map_err(|e| BlockCheckError::Http(e.to_string()))?;
            let (profiles, has_next) = match &body {
                serde_json::Value::Array(items) => (items.clone(), false),
                serde_json::Value::Object(map) => (
                    map.get("blocked_profiles")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default(),
                    map.get("pagination")
                        .and_then(|p| p.get("has_next_page"))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                ),
                _ => return Err(BlockCheckError::InvalidResponse("blocked list shape".into())),
            };
            out.extend(profiles.iter().filter_map(|p| {
                p.get("wallet_address")
                    .and_then(|v| v.as_str())
                    .map(str::to_ascii_lowercase)
            }));
            if !has_next {
                break;
            }
        }
        out.sort();
        out.dedup();
        if let Ok(mut lists) = self.blocked_lists.write() {
            if lists.len() >= self.cache_max_entries {
                lists.retain(|_, (_, at)| at.elapsed() <= self.cache_ttl);
                if lists.len() >= self.cache_max_entries {
                    lists.clear();
                }
            }
            lists.insert(wallet, (out.clone(), Instant::now()));
        }
        Ok(out)
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled && self.base_url.is_some()
    }

    /// Returns true if either party blocked the other.
    pub async fn check_either_blocked(&self, a: &str, b: &str) -> Result<bool, BlockCheckError> {
        if !self.is_enabled() {
            return Ok(false);
        }

        let key = canonical_pair(a, b);
        if let Some(blocked) = self.read_cache(&key) {
            debug!("block cache hit for ({}, {}) -> {}", key.0, key.1, blocked);
            return Ok(blocked);
        }

        let base = self
            .base_url
            .as_ref()
            .ok_or(BlockCheckError::NotConfigured)?;
        let url = format!(
            "{}/blocklist/check/either/{}/{}",
            base.trim_end_matches('/'),
            key.0,
            key.1,
        );

        let response = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| BlockCheckError::Http(e.to_string()))?;

        if !response.status().is_success() {
            return Err(BlockCheckError::Http(format!(
                "social server returned {}",
                response.status()
            )));
        }

        let body: serde_json::Value = response
            .json()
            .await
            .map_err(|e| BlockCheckError::Http(e.to_string()))?;

        let blocked = body
            .get("blocked")
            .and_then(|v| v.as_bool())
            .ok_or_else(|| BlockCheckError::InvalidResponse("missing blocked field".into()))?;

        self.write_cache(key, blocked);
        Ok(blocked)
    }

    fn read_cache(&self, key: &(String, String)) -> Option<bool> {
        let cache = self.cache.read().ok()?;
        let entry = cache.get(key)?;
        if entry.inserted_at.elapsed() > self.cache_ttl {
            return None;
        }
        Some(entry.blocked)
    }

    fn write_cache(&self, key: (String, String), blocked: bool) {
        let Ok(mut cache) = self.cache.write() else {
            warn!("block cache lock poisoned");
            return;
        };
        if cache.len() >= self.cache_max_entries {
            cache.retain(|_, entry| entry.inserted_at.elapsed() <= self.cache_ttl);
            if cache.len() >= self.cache_max_entries {
                cache.clear();
            }
        }
        cache.insert(
            key,
            CacheEntry {
                blocked,
                inserted_at: Instant::now(),
            },
        );
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BlockCheckError {
    #[error("block check not configured")]
    NotConfigured,
    #[error("block check HTTP error: {0}")]
    Http(String),
    #[error("invalid block check response: {0}")]
    InvalidResponse(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn service(url: String) -> BlockCheckService {
        BlockCheckService::from_config(&Config {
            social_server_url: Some(url),
            block_check_enabled: true,
            ..Config::default()
        })
    }

    #[tokio::test]
    async fn blocked_by_reads_every_page_and_the_empty_shape() {
        let server = MockServer::start().await;
        let page = |wallet: &str, next: bool| {
            serde_json::json!({
                "blocked_profiles": [{ "wallet_address": wallet }],
                "pagination": { "has_next_page": next },
                "total_count": 2
            })
        };
        Mock::given(method("GET"))
            .and(path("/profiles/0xme/blocked"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page("0xB", true)))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/profiles/0xme/blocked"))
            .and(query_param("page", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page("0xa", false)))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/profiles/0xnobody/blocked"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
            .mount(&server)
            .await;

        let blocks = service(server.uri());
        assert_eq!(blocks.blocked_by("0xME").await.unwrap(), vec!["0xa".to_string(), "0xb".to_string()]);
        assert_eq!(blocks.blocked_by("0xme").await.unwrap().len(), 2);
        assert!(blocks.blocked_by("0xnobody").await.unwrap().is_empty());
    }
}
