//! Playback monitoring combines authenticated proxy check-ins with Emby sessions.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;

use axum::http::HeaderMap;
use diesel::prelude::*;
use serde::Serialize;
use serde_json::Value;
use sha1::{Digest, Sha1};

use crate::config::normalize_user_id;
use crate::library::Library;
use crate::portal_store::Viewing;
use crate::schema::viewings;

const LIVE_MS: i64 = 120_000;
const MAX_LIVE_DETAILS: usize = 4096;
const TICKS_PER_SECOND: i64 = 10_000_000;

#[derive(Default)]
pub(crate) struct LiveDetails {
    pub observed_at: i64,
    pub ip: Option<IpAddr>,
    pub runtime: Option<i64>,
    pub poster_id: Option<String>,
}

/// Network details are kept in memory for active check-ins, outside viewing history.
#[derive(Default)]
pub(crate) struct LivePlayback(Mutex<HashMap<String, LiveDetails>>);

impl LivePlayback {
    pub(crate) fn update(&self, key: String, mut details: LiveDetails, stopped: bool) {
        let Ok(mut items) = self.0.lock() else { return };
        items.retain(|_, item| item.observed_at >= details.observed_at - LIVE_MS);
        if let Some(previous) = items.get(&key) {
            if previous.observed_at >= details.observed_at {
                return;
            }
            details.runtime = details.runtime.or(previous.runtime);
            details.poster_id = details.poster_id.or_else(|| previous.poster_id.clone());
        }
        if stopped {
            items.remove(&key);
            return;
        }
        if items.len() >= MAX_LIVE_DETAILS
            && !items.contains_key(&key)
            && let Some(oldest) = items
                .iter()
                .min_by_key(|(_, value)| value.observed_at)
                .map(|(key, _)| key.clone())
        {
            items.remove(&oldest);
        }
        items.insert(key, details);
    }
}

#[derive(Serialize)]
pub(crate) struct ActivePlayback {
    pub id: String,
    pub user_id: String,
    pub username: String,
    pub title: String,
    pub series: String,
    pub episode: Option<String>,
    pub kind: String,
    pub client: String,
    pub device: String,
    pub method: String,
    pub paused: bool,
    pub position_seconds: Option<i64>,
    pub duration_seconds: Option<i64>,
    pub poster_id: Option<String>,
    pub ip: Option<IpAddr>,
    pub region: Option<String>,
    #[serde(skip)]
    item_id: String,
    #[serde(skip)]
    playback_device: String,
}

impl ActivePlayback {
    pub(crate) fn from_session(session: Value) -> Option<Self> {
        let item = &session["NowPlayingItem"];
        let item_id = normalize_user_id(item["Id"].as_str()?)?;
        let user_id = normalize_user_id(session["UserId"].as_str()?)?;
        let position = &session["PlayState"];
        let playback_device = device_key(&user_id, session["DeviceId"].as_str().unwrap_or(""));
        let title = label(&item["Name"]);
        let episode = match (
            item["ParentIndexNumber"].as_u64(),
            item["IndexNumber"].as_u64(),
        ) {
            (Some(season), Some(episode)) if item["Type"] == "Episode" => {
                Some(format!("S{season:02}E{episode:02}"))
            }
            _ => None,
        };
        let endpoint = session["RemoteEndPoint"].as_str().and_then(endpoint_ip);
        let material =
            serde_json::to_vec(&(&user_id, &item_id, &session["Id"], &playback_device)).ok()?;
        Some(Self {
            id: format!("{:x}", Sha1::digest(material)),
            user_id,
            username: label(&session["UserName"]),
            title,
            series: label(&item["SeriesName"]),
            episode,
            kind: label(&item["Type"]),
            client: label(&session["Client"]),
            device: label(&session["DeviceName"]),
            method: label(&position["PlayMethod"]),
            paused: position["IsPaused"] == true,
            position_seconds: ticks_as_seconds(position["PositionTicks"].as_i64()),
            duration_seconds: ticks_as_seconds(
                item["RunTimeTicks"]
                    .as_i64()
                    .or_else(|| position["MediaSource"]["RunTimeTicks"].as_i64()),
            )
            .filter(|value| *value > 0),
            poster_id: poster_item(item),
            ip: endpoint,
            region: None,
            item_id,
            playback_device,
        })
    }

    pub(crate) fn with_proxy(&mut self, observed: &[Self]) {
        if self.playback_device.is_empty() {
            return;
        }
        if let Some(proxy) = observed
            .iter()
            .find(|row| row.playback_device == self.playback_device && row.item_id == self.item_id)
        {
            if proxy.ip.is_some() {
                self.ip = proxy.ip;
            }
            self.position_seconds = self.position_seconds.or(proxy.position_seconds);
            self.duration_seconds = self.duration_seconds.or(proxy.duration_seconds);
            if self.poster_id.is_none() {
                self.poster_id = proxy.poster_id.clone();
            }
        }
    }
}

impl Library {
    pub(crate) fn active_playbacks(
        &self,
        server: &str,
        now: i64,
    ) -> Result<Vec<ActivePlayback>, String> {
        let recent = viewings::table
            .filter(viewings::server.eq(server))
            .filter(viewings::last_at.ge(now - LIVE_MS))
            .select(Viewing::as_select())
            .order(viewings::last_at.desc())
            .load::<Viewing>(&mut *self.lock()?)
            .map_err(|err| err.to_string())?;
        let metadata = self.live_playback.0.lock().map_err(|err| err.to_string())?;
        let mut seen = HashSet::new();
        Ok(recent
            .into_iter()
            .filter_map(|row| {
                // The most recent stop for a device hides any superseded check-ins.
                if (!row.playback_device.is_empty() && !seen.insert(row.playback_device.clone()))
                    || row.stopped
                {
                    return None;
                }
                let extra = metadata
                    .get(&row.key)
                    .filter(|value| value.observed_at >= now - LIVE_MS);
                Some(ActivePlayback {
                    id: row.key,
                    user_id: row.user_id,
                    username: row.username,
                    title: row.title,
                    series: row.series,
                    episode: None,
                    kind: row.kind,
                    client: row.user_agent,
                    device: String::new(),
                    method: String::new(),
                    paused: row.paused,
                    position_seconds: ticks_as_seconds(Some(row.position_ticks)),
                    duration_seconds: ticks_as_seconds(extra.and_then(|value| value.runtime))
                        .filter(|value| *value > 0),
                    poster_id: extra.and_then(|value| value.poster_id.clone()),
                    ip: extra.and_then(|value| value.ip),
                    region: None,
                    item_id: normalize_user_id(&row.item_id).unwrap_or(row.item_id),
                    playback_device: row.playback_device,
                })
            })
            .collect())
    }
}

pub(crate) fn device_key(user: &str, device: &str) -> String {
    if device.is_empty() {
        return String::new();
    }
    let material = serde_json::to_vec(&(user, device)).unwrap_or_default();
    format!("{:x}", Sha1::digest(material))
}

pub(crate) fn poster_item(item: &Value) -> Option<String> {
    let id = if item["Type"] == "Episode" && item["SeriesPrimaryImageTag"].is_string() {
        item["SeriesId"].as_str()
    } else if item["ImageTags"]["Primary"].is_string() {
        item["Id"].as_str()
    } else {
        None
    }?;
    normalize_user_id(id)?;
    Some(id.into())
}

fn ticks_as_seconds(ticks: Option<i64>) -> Option<i64> {
    ticks
        .filter(|value| *value >= 0)
        .map(|value| value / TICKS_PER_SECOND)
}

fn label(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(240)
        .collect()
}

pub(crate) fn endpoint_ip(value: &str) -> Option<IpAddr> {
    let value = value.trim();
    let normalized = value
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(value);
    normalized
        .parse::<IpAddr>()
        .ok()
        .or_else(|| value.parse::<SocketAddr>().ok().map(|address| address.ip()))
        .map(|ip| ip.to_canonical())
}

/// Only a configured ingress can supply X-Forwarded-For. Walk from the TCP peer
/// toward the client to discard any untrusted address prepended by a requester.
pub(crate) fn client_ip(
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
    trusted: &[IpAddr],
) -> Option<IpAddr> {
    let peer = peer?.ip().to_canonical();
    if !trusted.contains(&peer) {
        return Some(peer);
    }
    let chain = headers.get_all("x-forwarded-for");
    let mut client = peer;
    for header in chain.iter().rev() {
        let Ok(line) = header.to_str() else { break };
        for address in line.rsplit(',') {
            let Some(next) = endpoint_ip(address) else {
                return Some(client);
            };
            client = next;
            if !trusted.contains(&client) {
                return Some(client);
            }
        }
    }
    Some(client)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusts_only_the_ingress_chain_and_supports_ipv6_endpoints() {
        let mut headers = HeaderMap::new();
        headers.append(
            "x-forwarded-for",
            "8.8.8.8, [2606:4700::1111]:443".parse().unwrap(),
        );
        headers.append("x-forwarded-for", "10.0.0.3".parse().unwrap());
        let peer = Some("10.0.0.2:54321".parse().unwrap());
        assert_eq!(client_ip(peer, &headers, &[]), endpoint_ip("10.0.0.2"));
        assert_eq!(
            client_ip(peer, &headers, &["10.0.0.2".parse().unwrap()]),
            endpoint_ip("10.0.0.3")
        );
        let trusted = ["10.0.0.2".parse().unwrap(), "10.0.0.3".parse().unwrap()];
        assert_eq!(
            client_ip(peer, &headers, &trusted),
            endpoint_ip("2606:4700::1111")
        );
        assert_eq!(
            endpoint_ip("[::ffff:10.0.0.3]:1234"),
            endpoint_ip("10.0.0.3")
        );
        assert_eq!(endpoint_ip("session.example:443"), None);
    }
}
