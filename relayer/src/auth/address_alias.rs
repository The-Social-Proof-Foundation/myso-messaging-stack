//! On-chain address aliases (`0x2::address_alias`). An account lists the addresses allowed to
//! sign for it; a key whose own address is on that list signs as the account. Public-group writes
//! accept such a key, which is how a rotated recovery-phrase key posts for its account.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use myso_sdk_types::{Address, TypeTag};
use serde_json::{json, Value};

const ALIAS_STATE_OBJECT_ID: &str = "0xa";
const ALIAS_KEY_TYPE: &str = "0x2::address_alias::AliasKey";
pub const CACHE_TTL: Duration = Duration::from_secs(60);
const RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// `0x` + 64 lowercase hex, or `None` for anything that isn't an address.
pub fn normalize(address: &str) -> Option<String> {
    Address::from_str(address.trim())
        .ok()
        .map(|a| a.to_string().to_ascii_lowercase())
}

/// The derived object holding `owner`'s aliases (`AliasKey(owner)` under the alias state `0xa`).
pub fn aliases_object_id(owner: &str) -> Option<String> {
    let owner = Address::from_str(owner.trim()).ok()?;
    let parent = Address::from_str(ALIAS_STATE_OBJECT_ID).ok()?;
    let key_type = TypeTag::from_str(ALIAS_KEY_TYPE).ok()?;
    Some(
        parent
            .derive_object_id(&key_type, owner.inner())
            .to_string(),
    )
}

/// Reads an account's aliases from chain.
#[async_trait]
pub trait AliasLookup: Send + Sync {
    /// Normalized alias addresses; `Ok(None)` when the account never enabled aliases.
    async fn aliases(&self, owner: &str) -> Result<Option<Vec<String>>, String>;
}

pub struct JsonRpcAliasLookup {
    url: String,
    client: reqwest::Client,
}

impl JsonRpcAliasLookup {
    pub fn new(url: String) -> Self {
        let client = reqwest::Client::builder()
            .timeout(RPC_TIMEOUT)
            .build()
            .unwrap_or_default();
        Self { url, client }
    }
}

/// `aliases.contents` of a `myso_getObject` response, wherever the node nests it.
pub fn parse_aliases(body: &Value) -> Result<Option<Vec<String>>, String> {
    if let Some(error) = body.get("error") {
        return Err(error.to_string());
    }
    let result = body.get("result").ok_or("missing result")?;
    if result.get("error").is_some() || result.get("data").map_or(true, Value::is_null) {
        return Ok(None);
    }
    let fields = result
        .pointer("/data/content/fields")
        .ok_or("alias object has no fields")?;
    let contents = fields
        .pointer("/aliases/fields/contents")
        .or_else(|| fields.pointer("/aliases/contents"))
        .and_then(Value::as_array)
        .ok_or("alias object has no contents")?;
    Ok(Some(
        contents
            .iter()
            .filter_map(Value::as_str)
            .filter_map(normalize)
            .collect(),
    ))
}

#[async_trait]
impl AliasLookup for JsonRpcAliasLookup {
    async fn aliases(&self, owner: &str) -> Result<Option<Vec<String>>, String> {
        let object_id = aliases_object_id(owner).ok_or("invalid owner address")?;
        let response = self
            .client
            .post(&self.url)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "myso_getObject",
                "params": [object_id, { "showContent": true }]
            }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status()));
        }
        let body: Value = response.json().await.map_err(|e| e.to_string())?;
        parse_aliases(&body)
    }
}

/// Alias checks with a short cache, so a burst of posts costs one chain read.
pub struct AliasVerifier {
    lookup: Arc<dyn AliasLookup>,
    ttl: Duration,
    cache: Mutex<HashMap<String, (Instant, Vec<String>)>>,
}

impl AliasVerifier {
    pub fn new(lookup: Arc<dyn AliasLookup>, ttl: Duration) -> Self {
        Self {
            lookup,
            ttl,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Whether `owner` lists `alias`. A failed chain read is a no.
    pub async fn is_alias(&self, owner: &str, alias: &str) -> bool {
        let (Some(owner), Some(alias)) = (normalize(owner), normalize(alias)) else {
            return false;
        };
        if owner == alias {
            return false;
        }
        let cached = self
            .cache
            .lock()
            .ok()
            .and_then(|cache| cache.get(&owner).cloned())
            .filter(|(at, _)| at.elapsed() < self.ttl);
        let aliases = match cached {
            Some((_, aliases)) => aliases,
            None => match self.lookup.aliases(&owner).await {
                Ok(found) => {
                    let found = found.unwrap_or_default();
                    if let Ok(mut cache) = self.cache.lock() {
                        cache.insert(owner.clone(), (Instant::now(), found.clone()));
                    }
                    found
                }
                Err(e) => {
                    tracing::warn!("address alias lookup failed for {owner}: {e}");
                    return false;
                }
            },
        };
        aliases.iter().any(|a| a == &alias)
    }
}

static SHARED: OnceLock<Option<AliasVerifier>> = OnceLock::new();

/// Process-wide verifier reading `MYSO_JSON_RPC_URL`; `None` (no aliases accepted) when unset.
pub fn shared() -> Option<&'static AliasVerifier> {
    SHARED
        .get_or_init(|| {
            std::env::var("MYSO_JSON_RPC_URL")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .map(|url| AliasVerifier::new(Arc::new(JsonRpcAliasLookup::new(url)), CACHE_TTL))
        })
        .as_ref()
}

/// Installs the process-wide verifier before first use (tests). False when already set.
pub fn install(verifier: AliasVerifier) -> bool {
    SHARED.set(Some(verifier)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const OWNER: &str = "0x00000000000000000000000000000000000000000000000000000000000000a1";
    const ALIAS: &str = "0x00000000000000000000000000000000000000000000000000000000000000b1";

    struct StubLookup {
        calls: AtomicUsize,
        result: Result<Option<Vec<String>>, String>,
    }

    #[async_trait]
    impl AliasLookup for StubLookup {
        async fn aliases(&self, _owner: &str) -> Result<Option<Vec<String>>, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.result.clone()
        }
    }

    fn verifier(result: Result<Option<Vec<String>>, String>) -> (Arc<StubLookup>, AliasVerifier) {
        let stub = Arc::new(StubLookup {
            calls: AtomicUsize::new(0),
            result,
        });
        (stub.clone(), AliasVerifier::new(stub, CACHE_TTL))
    }

    #[tokio::test]
    async fn listed_alias_is_accepted_and_cached() {
        let (stub, v) = verifier(Ok(Some(vec![ALIAS.to_string()])));
        assert!(v.is_alias(OWNER, "0xb1").await);
        assert!(v.is_alias("0xA1", ALIAS).await);
        assert_eq!(stub.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn unlisted_or_unknown_is_rejected() {
        let (_, v) = verifier(Ok(Some(vec![ALIAS.to_string()])));
        assert!(!v.is_alias(OWNER, "0xb2").await);
        assert!(!v.is_alias(OWNER, OWNER).await);
        assert!(!v.is_alias("not-an-address", ALIAS).await);
        let (_, none) = verifier(Ok(None));
        assert!(!none.is_alias(OWNER, ALIAS).await);
    }

    #[tokio::test]
    async fn failed_reads_are_rejected_and_not_cached() {
        let (stub, v) = verifier(Err("down".into()));
        assert!(!v.is_alias(OWNER, ALIAS).await);
        assert!(!v.is_alias(OWNER, ALIAS).await);
        assert_eq!(stub.calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn parses_both_content_shapes_and_missing_objects() {
        let nested = json!({"result": {"data": {"content": {"fields": {
            "aliases": {"type": "x", "fields": {"contents": [ALIAS]}}
        }}}}});
        assert_eq!(
            parse_aliases(&nested).unwrap(),
            Some(vec![ALIAS.to_string()])
        );
        let flat = json!({"result": {"data": {"content": {"fields": {
            "aliases": {"contents": ["0xb1"]}
        }}}}});
        assert_eq!(parse_aliases(&flat).unwrap(), Some(vec![ALIAS.to_string()]));
        let missing = json!({"result": {"error": {"code": "notExists"}}});
        assert_eq!(parse_aliases(&missing).unwrap(), None);
        assert!(parse_aliases(&json!({"error": {"code": -32000}})).is_err());
    }

    #[test]
    fn derives_a_stable_object_id() {
        let id = aliases_object_id(OWNER).unwrap();
        assert_eq!(id.len(), 66);
        assert_eq!(aliases_object_id("0xa1").unwrap(), id);
        assert_ne!(aliases_object_id(ALIAS).unwrap(), id);
    }
}
