use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sha1::{Digest, Sha1};

use crate::config::{MediaServer, MediaServerKind};
use crate::geoip::GeoIp;
use crate::playback::{LiveDetails, device_key, poster_item};
use crate::portal_store::Viewing;
use crate::upstream::{self, PlaybackLogins};

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// The playback lifecycle reported by Emby-compatible clients.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Report {
    Started,
    Progress,
    Stopped,
}

impl Report {
    pub(crate) fn parse(path: &str) -> Option<Self> {
        let path = path.to_ascii_lowercase();
        match path.strip_prefix("/emby").unwrap_or(&path) {
            "/sessions/playing" => Some(Self::Started),
            "/sessions/playing/progress" => Some(Self::Progress),
            "/sessions/playing/stopped" => Some(Self::Stopped),
            _ => None,
        }
    }
}

/// Playback data and the time the proxy received it, before upstream latency.
pub(crate) struct Observation {
    pub(crate) report: Report,
    pub(crate) payload: Value,
    pub(crate) observed_at: i64,
    pub(crate) user_agent: String,
    pub(crate) ip: Option<IpAddr>,
}

/// Database operations the viewing history recorder needs.
pub(crate) trait WatchStore: PlaybackLogins {
    fn known_viewing(&self, key: &str) -> bool;
    fn record_viewing(
        &self,
        event: Viewing,
        started: bool,
        region: Option<(String, String)>,
    ) -> Result<bool, String>;
    fn geoip(&self) -> Option<Arc<GeoIp>>;
    fn note_playback(&self, key: String, details: LiveDetails, stopped: bool);
}

impl Observation {
    pub(crate) async fn record(
        self,
        http: &reqwest::Client,
        store: &dyn WatchStore,
        upstream_server: &MediaServer,
        token: &str,
        device: &str,
    ) {
        let Self {
            report,
            payload,
            observed_at,
            user_agent,
            ip,
        } = self;
        let item = payload["ItemId"]
            .as_str()
            .or_else(|| payload["Item"]["Id"].as_str())
            .unwrap_or("");
        if token.is_empty() || item.is_empty() || item.len() > 256 {
            return;
        }
        let server = upstream_server.host.trim_end_matches('/');
        let Ok(user) = upstream::current_user(http, Some(store), upstream_server, token).await
        else {
            return;
        };
        let username = user.username.unwrap_or_default();
        let session = payload["PlaySessionId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .unwrap_or(device);
        let token_id = format!("{:x}", Sha1::digest(token));
        let material =
            serde_json::to_vec(&(server, &user.id, item, session, token_id)).unwrap_or_default();
        let key = format!("{:x}", Sha1::digest(material));
        let mut item_info = payload["Item"].clone();
        if !store.known_viewing(&key) && item_info["Name"].as_str().is_none() {
            let item = urlencoding::encode(item);
            let url = if upstream_server.kind() == MediaServerKind::Jellyfin {
                upstream_server.upstream_url(&format!(
                    "/Items/{item}?userId={}",
                    urlencoding::encode(&user.id)
                ))
            } else {
                upstream_server.upstream_url(&format!(
                    "/Users/{}/Items/{item}",
                    urlencoding::encode(&user.id)
                ))
            };
            if let Ok(response) = upstream::with_token(http.get(url), upstream_server.kind(), token)
                .timeout(Duration::from_secs(5))
                .send()
                .await
                && response.status().is_success()
                && let Ok(info) = response.json().await
            {
                item_info = info;
            }
        }
        let text = |key: &str| {
            item_info[key]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(240)
                .collect::<String>()
        };
        let playback_device = device_key(&user.id, device);
        let stopped = matches!(report, Report::Stopped);
        let region = ip.and_then(|ip| store.geoip()?.audience_region(ip));
        let result = store.record_viewing(
            Viewing {
                key: key.clone(),
                server: server.into(),
                user_id: user.id,
                username,
                item_id: item.into(),
                title: text("Name"),
                series: text("SeriesName"),
                kind: text("Type"),
                started_at: observed_at,
                last_at: observed_at,
                watched: 0,
                position_ticks: payload["PositionTicks"].as_i64().unwrap_or(0),
                paused: payload["IsPaused"].as_bool().unwrap_or(false),
                stopped,
                user_agent,
                playback_device,
            },
            matches!(report, Report::Started),
            region,
        );
        match result {
            Ok(true) => store.note_playback(
                key,
                LiveDetails {
                    observed_at,
                    ip,
                    runtime: item_info["RunTimeTicks"].as_i64(),
                    poster_id: poster_item(&item_info),
                },
                stopped,
            ),
            Ok(false) => {}
            Err(err) => tracing::warn!(%err, "could not record playback"),
        }
    }
}
