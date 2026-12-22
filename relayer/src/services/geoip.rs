//! Approximate city and country of an address, from a local MaxMind-format database
//! (`GEOIP_DB_PATH`). Nothing is sent to a third party. Without the file every lookup is `None`.

use std::net::IpAddr;
use std::sync::LazyLock;

use maxminddb::{geoip2, Mmap, Reader};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub city: Option<String>,
    /// ISO 3166-1 alpha-2.
    pub country: String,
}

static DATABASE: LazyLock<Option<Reader<Mmap>>> = LazyLock::new(|| {
    let path = std::env::var("GEOIP_DB_PATH").ok().filter(|p| !p.trim().is_empty())?;
    // SAFETY: the file ships with the image and nothing writes to it while the relayer runs.
    match unsafe { Reader::open_mmap(&path) } {
        Ok(reader) => Some(reader),
        Err(e) => {
            tracing::warn!("GeoIP database {path} not loaded, device locations are off: {e}");
            None
        }
    }
});

/// `None` for private, unknown or malformed addresses.
pub fn lookup(ip: &str) -> Option<Place> {
    let address: IpAddr = ip.parse().ok()?;
    let record: geoip2::City = DATABASE.as_ref()?.lookup(address).ok()?.decode().ok()??;
    // DB-IP marks unknown countries with the placeholder "ZZ".
    let country = record.country.iso_code.filter(|c| c.len() == 2 && *c != "ZZ")?.to_string();
    Some(Place { city: record.city.names.english.and_then(city_name), country })
}

/// DB-IP appends the district ("Dallas (Uptown)"): more precise than the list should show.
fn city_name(raw: &str) -> Option<String> {
    let name = raw.split(" (").next().unwrap_or(raw).trim();
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn city_drops_the_district() {
        assert_eq!(city_name("Dallas (Uptown)").as_deref(), Some("Dallas"));
        assert_eq!(city_name("São Paulo").as_deref(), Some("São Paulo"));
        assert_eq!(city_name(" "), None);
    }

    #[test]
    fn unusable_addresses_have_no_place() {
        assert_eq!(lookup("unknown"), None);
        assert_eq!(lookup("127.0.0.1"), None);
    }
}
