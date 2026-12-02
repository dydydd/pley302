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
    let token = token.trim();
    if token.is_empty() {
        return Err(fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "管理员还未配置 TMDB API Key 或读取令牌",
        ));
    }
    let unavailable = || fail(StatusCode::BAD_GATEWAY, "TMDB 暂时不可用，请稍后重试");
    let request = runtime
        .http
        .get(format!("{API}{path}"))
        .query(params)
        .query(&[("language", "zh-CN")])
        .timeout(Duration::from_secs(10));
    let reply = authenticate(request, token)
        .send()
        .await
        .map_err(|_| unavailable())?;
    match reply.status().as_u16() {
        200..=299 => reply.json().await.map_err(|_| unavailable()),
        404 => Err(fail(StatusCode::NOT_FOUND, "TMDB 中找不到该条目")),
        401 | 403 => Err(fail(StatusCode::BAD_GATEWAY, "TMDB API Key 或读取令牌无效")),
        429 => Err(fail(
            StatusCode::TOO_MANY_REQUESTS,
            "TMDB 请求太频繁，请稍后重试",
        )),
        _ => Err(unavailable()),
    }
}

fn authenticate(request: reqwest::RequestBuilder, token: &str) -> reqwest::RequestBuilder {
    if token.len() == 32 && token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        request.query(&[("api_key", token)])
    } else {
        request.bearer_auth(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::AUTHORIZATION;

    #[test]
    fn sends_v3_keys_as_query_parameters_and_read_tokens_as_bearer_auth() {
        let client = reqwest::Client::new();
        let url = format!("{API}/movie/550");
        let key = "abcdef0123456789abcdef0123456789";
        let request = authenticate(client.get(&url), key).build().unwrap();
        assert_eq!(
            request.url().query(),
            Some(format!("api_key={key}").as_str())
        );
        assert!(!request.headers().contains_key(AUTHORIZATION));

        let request = authenticate(client.get(&url), "test.read.token")
            .build()
            .unwrap();
        assert!(request.url().query().is_none());
        assert_eq!(request.headers()[AUTHORIZATION], "Bearer test.read.token");
    }
}
