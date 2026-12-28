use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::Mutex;
use tracing::warn;

const MIST_PER_MYSO: f64 = 1_000_000_000.0;
const PRICE_TTL: Duration = Duration::from_secs(60);
const PRICE_MAX_STALE: Duration = Duration::from_secs(60 * 60);
const PRICE_TIMEOUT: Duration = Duration::from_secs(3);

static PRICE: Mutex<Option<(f64, Instant)>> = Mutex::const_new(None);

fn price_url_from_webhook(webhook_url: &str) -> Option<reqwest::Url> {
    reqwest::Url::parse(webhook_url.trim()).ok()?.join("/price/mysocial").ok()
}

fn price_url() -> Option<&'static reqwest::Url> {
    static URL: OnceLock<Option<reqwest::Url>> = OnceLock::new();
    URL.get_or_init(|| {
        let url = std::env::var("DRIPDROP_SHARE_WEBHOOK_URL")
            .ok()
            .and_then(|url| price_url_from_webhook(&url));
        if url.is_none() {
            warn!("paid message pushes will show MySo, not USD: DRIPDROP_SHARE_WEBHOOK_URL is not set");
        }
        url
    })
    .as_ref()
}

async fn fetch_price(url: &reqwest::Url) -> Result<f64, String> {
    let body: Value = reqwest::Client::new()
        .get(url.clone())
        .timeout(PRICE_TIMEOUT)
        .send()
        .await
        .and_then(|response| response.error_for_status())
        .map_err(|err| err.to_string())?
        .json()
        .await
        .map_err(|err| err.to_string())?;
    body["priceUsd"]
        .as_f64()
        .filter(|price| price.is_finite() && *price > 0.0)
        .ok_or_else(|| "response has no usable priceUsd".to_string())
}

async fn myso_price_usd() -> Option<f64> {
    let url = price_url()?;
    let mut cached = PRICE.lock().await;
    if let Some((price, at)) = *cached {
        if at.elapsed() < PRICE_TTL {
            return Some(price);
        }
    }
    match fetch_price(url).await {
        Ok(price) => {
            *cached = Some((price, Instant::now()));
            Some(price)
        }
        Err(err) => {
            warn!("MySo price lookup for paid push failed: {err}");
            (*cached)
                .filter(|(_, at)| at.elapsed() < PRICE_MAX_STALE)
                .map(|(price, _)| price)
        }
    }
}

fn amount_label(amount_mist: u64, price_usd: Option<f64>) -> String {
    let myso = amount_mist as f64 / MIST_PER_MYSO;
    if let Some(usd) = price_usd.map(|price| myso * price) {
        if usd >= 0.01 {
            return format!("${usd:.2}");
        }
        if usd >= 0.0001 {
            return format!("${usd:.4}");
        }
    }
    let amount = format!("{myso:.4}");
    format!("{} MySo", amount.trim_end_matches('0').trim_end_matches('.'))
}

pub async fn paid_message_title(amount_mist: u64) -> String {
    format!("New paid message +{}", amount_label(amount_mist, myso_price_usd().await))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_usd_then_falls_back_to_myso() {
        assert_eq!(amount_label(5_000_000_000, Some(0.0047)), "$0.02");
        assert_eq!(amount_label(1_000_000_000_000, Some(0.5)), "$500.00");
        assert_eq!(amount_label(1_000_000_000, Some(0.0047)), "$0.0047");
        assert_eq!(amount_label(5_000_000_000, None), "5 MySo");
        assert_eq!(amount_label(2_500_000_000, None), "2.5 MySo");
        assert_eq!(amount_label(10_000_000_000, None), "10 MySo");
    }

    #[test]
    fn price_url_uses_the_backend_origin() {
        let url = price_url_from_webhook("https://api.example.com/internal/share-events").unwrap();
        assert_eq!(url.as_str(), "https://api.example.com/price/mysocial");
        assert!(price_url_from_webhook("").is_none());
    }
}
