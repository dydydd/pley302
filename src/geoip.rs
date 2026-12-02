//! Region lookups run locally against an optional MaxMind-format city database.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;

use maxminddb::Reader;
use serde::Deserialize;

pub(crate) struct GeoIp(Reader<Vec<u8>>);

#[derive(Default, Deserialize)]
#[serde(default)]
struct Place {
    names: HashMap<String, String>,
    iso_code: String,
}

impl Place {
    fn label(&self) -> &str {
        self.names
            .get("zh-CN")
            .or_else(|| self.names.get("en"))
            .map_or(self.iso_code.as_str(), String::as_str)
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CityRecord {
    country: Place,
    registered_country: Place,
    subdivisions: Vec<Place>,
    city: Place,
}

impl GeoIp {
    pub(crate) fn open(path: &str) -> Result<Option<Arc<Self>>, String> {
        if path.trim().is_empty() {
            return Ok(None);
        }
        let reader = Reader::open_readfile(Path::new(path))
            .map_err(|err| format!("无法读取 GeoIP 数据库：{err}"))?;
        let format = &reader.metadata.database_type;
        if !format.contains("City") && !format.contains("Country") {
            return Err("GeoIP 数据库需要包含城市或国家地区信息".into());
        }
        Ok(Some(Arc::new(Self(reader))))
    }

    pub(crate) fn db_ip(&self) -> bool {
        self.0
            .metadata
            .database_type
            .to_ascii_lowercase()
            .starts_with("dbip")
    }

    fn city(&self, ip: IpAddr) -> Option<CityRecord> {
        self.0.lookup(ip).ok()?.decode().ok()?
    }

    /// Only the country and first administrative division go into statistics.
    pub(crate) fn audience_region(&self, ip: IpAddr) -> Option<(String, String)> {
        if local(ip) || ip.is_unspecified() || ip.is_multicast() {
            return None;
        }
        let city = self.city(ip)?;
        let mut country = city.country.iso_code;
        if country.is_empty() {
            country = city.registered_country.iso_code;
        }
        if country.len() != 2 || !country.bytes().all(|byte| byte.is_ascii_uppercase()) {
            return None;
        }
        let region = city.subdivisions.first().map_or_else(String::new, |place| {
            place.label().chars().take(128).collect()
        });
        Some((country, region))
    }

    fn lookup(&self, ip: IpAddr) -> Option<String> {
        let city = self.city(ip)?;
        let country = city.country.label();
        let country = if country.is_empty() {
            city.registered_country.label()
        } else {
            country
        };
        let mut labels = vec![country];
        labels.extend(city.subdivisions.iter().map(Place::label));
        labels.push(city.city.label());
        labels.retain(|label| !label.is_empty());
        labels.dedup();
        (!labels.is_empty()).then(|| labels.join(" · "))
    }
}

fn local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(addr) => addr.is_private() || addr.is_loopback() || addr.is_link_local(),
        IpAddr::V6(addr) => {
            addr.is_unique_local() || addr.is_loopback() || addr.is_unicast_link_local()
        }
    }
}

pub(crate) fn region(ip: IpAddr, database: Option<&GeoIp>) -> Option<String> {
    if local(ip) {
        return Some("内网".into());
    }
    if ip.is_unspecified() || ip.is_multicast() {
        return None;
    }
    database?.lookup(ip)
}
