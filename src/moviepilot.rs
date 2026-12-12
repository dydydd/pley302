use std::time::Duration;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::MediaAutomation;
use crate::portal::MEDIA_HTTP;
use crate::tmdb::MediaKind;

/// A stable MoviePilot subscription identity. A TV target always names a season.
#[derive(Clone, Copy)]
pub(crate) struct Subscription {
    pub kind: MediaKind,
    pub tmdb_id: i64,
    pub season: Option<i32>,
}

pub(crate) struct MoviePilot<'a> {
    pub origin: &'a str,
    key: &'a str,
}

impl<'a> MoviePilot<'a> {
    pub(crate) fn configured(settings: &'a MediaAutomation) -> Option<Self> {
        let origin = settings.moviepilot_url.trim().trim_end_matches('/');
        let key = settings.moviepilot_key.trim();
        (!origin.is_empty() && !key.is_empty()).then_some(Self { origin, key })
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, &'static str> {
        let mut request = MEDIA_HTTP
            .request(method, format!("{}/api/v1{path}", self.origin))
            .header("X-API-KEY", self.key)
            .timeout(Duration::from_secs(8));
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|_| "无法连接 MoviePilot")?;
        match response.status().as_u16() {
            200..=299 => response
                .json()
                .await
                .map_err(|_| "MoviePilot 返回了无法识别的响应"),
            401 | 403 => Err("MoviePilot API Key 无效或权限不足"),
            404 | 405 => Err("未找到 MoviePilot v3 接口"),
            _ => Err("MoviePilot 暂时无法处理订阅"),
        }
    }

    pub(crate) async fn check(&self) -> Result<(), &'static str> {
        let data = self
            .request(Method::GET, "/subscribe/list?count=1&page=1", None)
            .await?;
        let collection = data.is_array() || (data["success"] == true && data["data"].is_array());
        collection
            .then_some(())
            .ok_or("无法读取 MoviePilot 订阅列表")
    }

    pub(crate) async fn existing(&self, target: Subscription) -> Result<Option<i64>, &'static str> {
        let kind = match target.kind {
            MediaKind::Movie => "电影",
            MediaKind::Tv => "电视剧",
        };
        let path = {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            query
                .append_pair("media_source", "themoviedb")
                .append_pair("mtype", kind);
            if let Some(season) = target.season {
                query.append_pair("season", &season.to_string());
            }
            format!("/subscribe/media/{}?{}", target.tmdb_id, query.finish())
        };
        let data = self.request(Method::GET, &path, None).await?;
        match data.get("id") {
            Some(Value::Null) => Ok(None),
            Some(id) if id.as_i64().is_some_and(|id| id > 0) => Ok(id.as_i64()),
            _ => Err("MoviePilot 未返回有效的订阅查询结果"),
        }
    }

    pub(crate) async fn submit(&self, target: Subscription) -> Result<i64, &'static str> {
        let kind = match target.kind {
            MediaKind::Movie => "电影",
            MediaKind::Tv => "电视剧",
        };
        let mut body =
            json!({"type":kind, "media_source":"themoviedb","media_id":target.tmdb_id.to_string()});
        if let Some(season) = target.season {
            body["season"] = json!(season);
        }
        let result = self
            .request(Method::POST, "/subscribe/", Some(body))
            .await?;
        if result["success"] == true
            && let Some(id) = result["data"]["id"].as_i64().filter(|id| *id > 0)
        {
            return Ok(id);
        }
        Err("MoviePilot 未接受订阅，请检查媒体匹配和实例设置")
    }

    pub(crate) async fn downloads(&self) -> Result<Vec<ActiveDownload>, &'static str> {
        let reply = self.request(Method::GET, "/download/", None).await?;
        let data = if reply["success"] == true {
            &reply["data"]
        } else {
            &reply
        };
        let items = data.as_array().ok_or("无法读取 MoviePilot 下载任务")?;
        Ok(items.iter().filter_map(ActiveDownload::parse).collect())
    }

    pub(crate) async fn search(&self, id: i64) -> Result<(), &'static str> {
        let result = self
            .request(Method::POST, &format!("/subscribe/search/{id}"), None)
            .await?;
        (result["success"] == true)
            .then_some(())
            .ok_or("MoviePilot 未能安排订阅搜索")
    }
}

/// Public display fields only. Download paths, hashes, tracker URLs and users stay upstream.
#[derive(Clone, Serialize)]
pub(crate) struct DownloadProgress {
    percent: f64,
    state: DownloadState,
    size_bytes: f64,
    download_speed: String,
    upload_speed: String,
    remaining: String,
    episode: String,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum DownloadState {
    Downloading,
    Paused,
    Downloaded,
}

#[derive(Deserialize)]
struct DownloadMedia {
    media_source: String,
    media_id: String,
    #[serde(rename = "type")]
    kind: String,
    season: Option<String>,
    episode: Option<String>,
}

pub(crate) struct ActiveDownload {
    identity: Subscription,
    display: DownloadProgress,
}

impl ActiveDownload {
    fn parse(value: &Value) -> Option<Self> {
        let media: DownloadMedia = serde_json::from_value(value["media"].clone()).ok()?;
        if !matches!(media.media_source.as_str(), "themoviedb" | "tmdb") {
            return None;
        }
        let kind = match media.kind.as_str() {
            "电影" | "movie" => MediaKind::Movie,
            "电视剧" | "tv" => MediaKind::Tv,
            _ => return None,
        };
        let tmdb_id: i64 = media.media_id.parse().ok().filter(|id| *id > 0)?;
        let season = if kind == MediaKind::Tv {
            let label = media.season.as_deref()?.trim();
            let number = label
                .trim_start_matches(['S', 's'])
                .parse::<i32>()
                .ok()
                .filter(|n| *n > 0)?;
            Some(number)
        } else {
            None
        };
        let percent = match value["selected_completed"].as_bool() {
            Some(true) => 100.0,
            _ => value["progress"].as_f64()?.clamp(0.0, 100.0),
        };
        let state = if percent >= 100.0 {
            DownloadState::Downloaded
        } else if value["state"] == "downloading" {
            DownloadState::Downloading
        } else {
            DownloadState::Paused
        };
        let episode = media.episode.as_deref().unwrap_or_default();
        let episode = if episode.len() <= 30
            && episode
                .bytes()
                .all(|ch| ch.is_ascii_digit() || b"eE-., ~".contains(&ch))
        {
            episode.trim()
        } else {
            ""
        };
        let episode = match season {
            Some(season) => format!("S{season:02}{episode}"),
            None => String::new(),
        };
        Some(Self {
            identity: Subscription {
                kind,
                tmdb_id,
                season,
            },
            display: DownloadProgress {
                percent,
                state,
                size_bytes: value["selected_size"]
                    .as_f64()
                    .or_else(|| value["size"].as_f64())
                    .unwrap_or_default()
                    .max(0.0),
                download_speed: metric(&value["dlspeed"]),
                upload_speed: metric(&value["upspeed"]),
                remaining: metric(&value["left_time"]),
                episode,
            },
        })
    }

    pub(crate) fn progress(&self, target: Subscription) -> Option<&DownloadProgress> {
        (self.identity.kind == target.kind
            && self.identity.tmdb_id == target.tmdb_id
            && self.identity.season == target.season)
            .then_some(&self.display)
    }
}

fn metric(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(32)
        .filter(|ch| ch.is_ascii_alphanumeric() || " :./+-∞".contains(*ch))
        .collect()
}
