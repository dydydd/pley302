use std::time::Duration;

use axum::http::StatusCode;
use serde::Serialize;
use serde_json::Value;

use crate::admin::Runtime;
use crate::portal::{ApiResult, fail};

const API: &str = "https://api.themoviedb.org/3";

#[derive(Serialize)]
pub(crate) struct Media {
    pub id: i64,
    pub kind: String,
    pub title: String,
    pub year: String,
    pub poster: String,
    pub overview: String,
}

pub(crate) fn token(runtime: &Runtime) -> String {
    std::env::var("PLEY302_TMDB_TOKEN")
        .ok()
        .filter(|token| !token.trim().is_empty())
        .unwrap_or_else(|| runtime.config().tmdb_token)
}

pub(crate) fn media(item: &Value, kind: &str) -> Option<Media> {
    if !matches!(kind, "movie" | "tv") || item["adult"].as_bool() == Some(true) {
        return None;
    }
    let id = item["id"].as_i64().filter(|id| *id > 0)?;
    let title = item["title"]
        .as_str()
        .or_else(|| item["name"].as_str())?
        .trim();
    if title.is_empty() {
        return None;
    }
    let date = item["release_date"]
        .as_str()
        .or_else(|| item["first_air_date"].as_str())
        .unwrap_or("");
    let poster = item["poster_path"]
        .as_str()
        .filter(|path| {
            path.strip_prefix('/').is_some_and(|path| {
                !path.is_empty()
                    && path.len() <= 128
                    && path.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_')
                    })
            })
        })
        .map(|path| format!("https://image.tmdb.org/t/p/w342{path}"))
        .unwrap_or_default();
    Some(Media {
        id,
        kind: kind.into(),
        title: title.chars().take(300).collect(),
        year: date
            .get(..4)
            .filter(|year| year.bytes().all(|byte| byte.is_ascii_digit()))
            .unwrap_or("")
            .into(),
        poster,
        overview: item["overview"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(600)
            .collect(),
    })
}

pub(crate) async fn get(
    runtime: &Runtime,
    path: &str,
    params: &[(&str, String)],
) -> ApiResult<Value> {
    let token = token(runtime);
    if token.trim().is_empty() {
        return Err(fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "管理员还未配置 TMDB 读取令牌",
        ));
    }
    let unavailable = || fail(StatusCode::BAD_GATEWAY, "TMDB 暂时不可用，请稍后重试");
    let reply = runtime
        .http
        .get(format!("{API}{path}"))
        .bearer_auth(token.trim())
        .query(params)
        .query(&[("language", "zh-CN")])
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|_| unavailable())?;
    match reply.status().as_u16() {
        200..=299 => reply.json().await.map_err(|_| unavailable()),
        404 => Err(fail(StatusCode::NOT_FOUND, "TMDB 中找不到该条目")),
        401 | 403 => Err(fail(StatusCode::BAD_GATEWAY, "TMDB 读取令牌无效")),
        429 => Err(fail(
            StatusCode::TOO_MANY_REQUESTS,
            "TMDB 请求太频繁，请稍后重试",
        )),
        _ => Err(unavailable()),
    }
}
