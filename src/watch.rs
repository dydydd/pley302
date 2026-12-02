use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sha1::{Digest, Sha1};

use crate::emby;
use crate::library::Library;
use crate::portal_store::Viewing;

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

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

pub(crate) async fn record(
    http: &reqwest::Client,
    library: &Library,
    server: &str,
    token: &str,
    device: &str,
    event: (Report, Value, i64),
) {
    let (report, payload, time) = event;
    let item = payload["ItemId"]
        .as_str()
        .or_else(|| payload["Item"]["Id"].as_str())
        .unwrap_or("");
    if token.is_empty() || item.is_empty() || item.len() > 256 {
        return;
    }
    let Ok(user) = emby::current_user(http, Some(library), server, token).await else {
        return;
    };
    let username = user
        .username
        .or_else(|| library.pley_username(server, &user.id).ok().flatten())
        .unwrap_or_default();
    let session = payload["PlaySessionId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .unwrap_or(device);
    let token_id = format!("{:x}", Sha1::digest(token));
    let material =
        serde_json::to_vec(&(server, &user.id, item, session, token_id)).unwrap_or_default();
    let key = format!("{:x}", Sha1::digest(material));
    let mut item_info = payload["Item"].clone();
    if !library.known_viewing(&key) && item_info["Name"].as_str().is_none() {
        let url = format!(
            "{}/Users/{}/Items/{}",
            server.trim_end_matches('/'),
            urlencoding::encode(&user.id),
            urlencoding::encode(item)
        );
        if let Ok(response) = http
            .get(url)
            .header("X-Emby-Token", token)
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
    if let Err(err) = library.record_viewing(
        Viewing {
            key,
            server: server.into(),
            user_id: user.id,
            username,
            item_id: item.into(),
            title: text("Name"),
            series: text("SeriesName"),
            kind: text("Type"),
            started_at: time,
            last_at: time,
            watched: 0,
            position_ticks: payload["PositionTicks"].as_i64().unwrap_or(0),
            paused: payload["IsPaused"].as_bool().unwrap_or(false),
            stopped: matches!(report, Report::Stopped),
        },
        matches!(report, Report::Started),
    ) {
        tracing::warn!("could not record playback: {err}");
    }
}
