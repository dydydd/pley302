//! The Emby side: ask the server what a source's path is, and point the answer
//! back at this service.

use std::collections::HashMap;

use serde_json::Value;

use crate::config::{normalize_user_id, normalize_username};

#[derive(Debug, Clone)]
pub struct UpstreamError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for UpstreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

fn header<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a String> {
    headers.get(name).or_else(|| {
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    })
}

pub fn api_key_from(query: &HashMap<String, String>, headers: &HashMap<String, String>) -> String {
    for name in [
        "api_key",
        "ApiKey",
        "apikey",
        "X-Emby-Token",
        "x-emby-token",
    ] {
        if let Some(value) = query.get(name)
            && !value.is_empty()
        {
            return value.clone();
        }
    }
    for name in ["x-emby-token", "X-Emby-Token", "x-mediabrowser-token"] {
        if let Some(value) = header(headers, name)
            && !value.is_empty()
        {
            return value.clone();
        }
    }
    for name in ["authorization", "x-emby-authorization"] {
        if let Some((scheme, fields)) =
            header(headers, name).and_then(|value| value.split_once(' '))
        {
            if scheme.eq_ignore_ascii_case("bearer") {
                return fields.trim().to_string();
            }
            if scheme.eq_ignore_ascii_case("emby") || scheme.eq_ignore_ascii_case("mediabrowser") {
                if scheme.eq_ignore_ascii_case("mediabrowser") && !fields.contains('=') {
                    return fields.trim().to_string();
                }
                for field in fields.split(',') {
                    if let Some((key, value)) = field.trim().split_once('=')
                        && key.trim().eq_ignore_ascii_case("token")
                    {
                        return value.trim().trim_matches('"').to_string();
                    }
                }
            }
        }
    }
    String::new()
}

pub(crate) const PLEY_COMPAT_TOKEN_PREFIX: &str = "pley_ct_";

pub(crate) struct PlaybackUser {
    pub id: String,
    pub username: Option<String>,
}

pub(crate) async fn current_user(
    http: &reqwest::Client,
    host: &str,
    token: &str,
) -> Result<PlaybackUser, UpstreamError> {
    let unauthorized = || UpstreamError {
        status: 401,
        message: "请使用 Emby/Pley 用户登录令牌".into(),
    };
    let unavailable = || UpstreamError {
        status: 502,
        message: "Emby/Pley 无法验证当前登录用户（/Users/Me）".into(),
    };
    if token.is_empty() {
        return Err(unauthorized());
    }
    let response = http
        .get(format!("{}/Users/Me", host.trim_end_matches('/')))
        .header("X-Emby-Token", token)
        .header("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(8))
        .send()
        .await
        .map_err(|_| unavailable())?;
    match response.status().as_u16() {
        401 | 403 => return Err(unauthorized()),
        status if !(200..300).contains(&status) => return Err(unavailable()),
        _ => {}
    }
    let user: Value = response.json().await.map_err(|_| unavailable())?;
    if user["Policy"]["IsDisabled"].as_bool() == Some(true) {
        return Err(unauthorized());
    }
    let id = user
        .get("Id")
        .or_else(|| user.get("id"))
        .and_then(Value::as_str)
        .and_then(normalize_user_id)
        .ok_or_else(unauthorized)?;
    // Pley's compatibility DTO uses Name for the display name. Only an
    // explicit username field or an observed successful login proves it.
    let username = ["Username", "UserName", "username"]
        .iter()
        .find_map(|key| user[*key].as_str())
        .or_else(|| {
            (!token.starts_with(PLEY_COMPAT_TOKEN_PREFIX))
                .then(|| {
                    user.get("Name")
                        .or_else(|| user.get("name"))
                        .and_then(Value::as_str)
                })
                .flatten()
        })
        .and_then(normalize_username);
    Ok(PlaybackUser { id, username })
}

/// Only a successful Pley login ties the submitted account name to the
/// authenticated profile. Compatibility status and account ID come upstream.
pub(crate) fn confirmed_pley_login(request: &[u8], response: &[u8]) -> Option<(String, String)> {
    let reply: Value = serde_json::from_slice(response).ok()?;
    if !reply["AccessToken"]
        .as_str()?
        .starts_with(PLEY_COMPAT_TOKEN_PREFIX)
    {
        return None;
    }
    let id = normalize_user_id(reply["User"]["Id"].as_str()?)?;
    let request: Value = serde_json::from_slice(request).ok()?;
    let mut names = request
        .as_object()?
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case("username"));
    let username = normalize_username(names.next()?.1.as_str()?)?;
    if names.next().is_some() {
        return None;
    }
    Some((id, username))
}

pub fn device_id_from(
    query: &HashMap<String, String>,
    headers: &HashMap<String, String>,
) -> String {
    for name in ["DeviceId", "deviceId", "device_id"] {
        if let Some(value) = query.get(name)
            && !value.is_empty()
        {
            return value.clone();
        }
    }
    for name in ["x-emby-device-id", "X-Emby-Device-Id", "x-emby-deviceid"] {
        if let Some(value) = header(headers, name)
            && !value.is_empty()
        {
            return value.clone();
        }
    }
    String::new()
}

pub fn media_source_path(source: &Value) -> String {
    source
        .get("Path")
        .or_else(|| source.get("path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string()
}

pub fn pick_source(info: &Value, wanted: &str) -> Option<Value> {
    let sources: Vec<&Value> = info
        .get("MediaSources")
        .and_then(Value::as_array)
        .map(|items| items.iter().collect())
        .unwrap_or_default();
    if sources.is_empty() {
        return None;
    }
    let decoded = urlencoding::decode(wanted)
        .map(|text| text.into_owned())
        .unwrap_or_else(|_| wanted.to_string());
    if decoded.is_empty() {
        return Some(sources[0].clone());
    }
    for source in &sources {
        if source.get("Id").and_then(Value::as_str) == Some(decoded.as_str()) {
            return Some((*source).clone());
        }
    }
    for source in &sources {
        let path = media_source_path(source);
        let name = path.rsplit('/').next().unwrap_or(&path);
        if name == decoded.as_str() || name == decoded.rsplit('/').next().unwrap_or(&decoded) {
            return Some((*source).clone());
        }
    }
    for source in &sources {
        if source.get("Name").and_then(Value::as_str) == Some(decoded.as_str()) {
            return Some((*source).clone());
        }
    }
    if sources.len() == 1 {
        return Some(sources[0].clone());
    }
    None
}

/// Rewrite every MediaSource so the player asks this service for the bytes.
pub fn rewrite_playback_info(
    info: &Value,
    item_id: &str,
    base_url: &str,
    api_key: &str,
    device_id: &str,
) -> Value {
    let mut out = info.clone();
    let Some(sources) = out.get_mut("MediaSources").and_then(Value::as_array_mut) else {
        return out;
    };
    for source in sources.iter_mut() {
        let Some(map) = source.as_object_mut() else {
            continue;
        };
        let source_id = map
            .get("Id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let target = redirect_url(base_url, item_id, &source_id, api_key, device_id);
        map.insert("Path".into(), Value::String(target.clone()));
        map.insert("DirectStreamUrl".into(), Value::String(target.clone()));
        map.insert("DirectPlayUrl".into(), Value::String(target));
        map.insert("Protocol".into(), Value::String("Http".into()));
        map.insert("IsRemote".into(), Value::Bool(true));
        map.insert("SupportsDirectPlay".into(), Value::Bool(true));
        map.insert("SupportsDirectStream".into(), Value::Bool(true));
        map.insert("RequiresOpening".into(), Value::Bool(false));
        map.insert("RequiresClosing".into(), Value::Bool(false));
    }
    out
}

pub fn redirect_url(
    base_url: &str,
    item_id: &str,
    source_id: &str,
    api_key: &str,
    device_id: &str,
) -> String {
    let mut query = vec![format!("MediaSourceId={}", urlencoding::encode(source_id))];
    query.push("Static=true".into());
    if !device_id.is_empty() {
        query.push(format!("DeviceId={}", urlencoding::encode(device_id)));
    }
    if !api_key.is_empty() {
        query.push(format!("api_key={}", urlencoding::encode(api_key)));
    }
    format!(
        "{}/videos/{}/stream?{}",
        base_url.trim_end_matches('/'),
        urlencoding::encode(item_id),
        query.join("&")
    )
}

/// A PlaybackInfo answer, fetched with the caller's own credentials.
pub async fn playback_info(
    http: &reqwest::Client,
    host: &str,
    item_id: &str,
    query: &HashMap<String, String>,
    headers: &HashMap<String, String>,
    body: Option<&Value>,
) -> Result<Value, UpstreamError> {
    let mut params: Vec<(String, String)> = Vec::new();
    for name in [
        "UserId",
        "userId",
        "api_key",
        "DeviceId",
        "deviceId",
        "PlaySessionId",
    ] {
        if let Some(value) = query.get(name) {
            params.push((name.to_string(), value.clone()));
        }
    }
    let url = format!(
        "{}/Items/{}/PlaybackInfo",
        host.trim_end_matches('/'),
        item_id
    );
    let mut request = match body {
        Some(payload) => http.post(&url).json(payload),
        None => http.get(&url),
    };
    request = request
        .query(&params)
        .timeout(std::time::Duration::from_secs(60));
    for (name, value) in headers {
        let lowered = name.to_ascii_lowercase();
        if matches!(
            lowered.as_str(),
            "content-length"
                | "content-type"
                | "connection"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "te"
                | "trailers"
                | "transfer-encoding"
                | "upgrade"
        ) {
            continue;
        }
        request = request.header(name, value);
    }
    let response = request.send().await.map_err(|err| UpstreamError {
        status: 502,
        message: format!("PlaybackInfo failed: {err}"),
    })?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(UpstreamError {
            status: if status.as_u16() >= 400 && status.as_u16() < 500 {
                status.as_u16()
            } else {
                502
            },
            message: format!(
                "PlaybackInfo answered {}: {}",
                status.as_u16(),
                snippet(&text)
            ),
        });
    }
    serde_json::from_str(&text).map_err(|err| UpstreamError {
        status: 502,
        message: format!("PlaybackInfo was not JSON: {err}: {}", snippet(&text)),
    })
}

fn snippet(text: &str) -> String {
    text.chars()
        .take(200)
        .collect::<String>()
        .replace('\n', " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn info() -> Value {
        json!({"MediaSources": [{"Id": "src-1", "Path": "/mnt/115/Media/x.mkv", "Container": "mkv"}]})
    }

    #[test]
    fn playback_info_points_back_here() {
        let out = rewrite_playback_info(&info(), "42", "http://proxy", "k", "d");
        let source = &out["MediaSources"][0];
        assert_eq!(source["Protocol"], "Http");
        assert_eq!(source["IsRemote"], true);
        let path = source["Path"].as_str().unwrap();
        assert!(path.starts_with("http://proxy/videos/42/stream?"));
        assert!(path.contains("MediaSourceId=src-1"));
        assert!(path.contains("api_key=k"));
        assert_eq!(source["DirectPlayUrl"], source["Path"]);
    }

    #[test]
    fn the_original_answer_is_untouched() {
        let original = info();
        let _ = rewrite_playback_info(&original, "42", "http://proxy", "", "");
        assert_eq!(original["MediaSources"][0]["Path"], "/mnt/115/Media/x.mkv");
    }

    #[test]
    fn a_source_is_picked_by_id_then_by_name() {
        let body = info();
        assert_eq!(pick_source(&body, "src-1").unwrap()["Id"], "src-1");
        assert_eq!(pick_source(&body, "x.mkv").unwrap()["Id"], "src-1");
        // One source and no match means the only source, as the server does.
        assert_eq!(pick_source(&body, "nope").unwrap()["Id"], "src-1");

        let two = json!({"MediaSources": [
            {"Id": "a", "Path": "/mnt/a.mkv"},
            {"Id": "b", "Path": "/mnt/b.mkv"}
        ]});
        assert!(pick_source(&two, "nope").is_none());
        assert_eq!(pick_source(&two, "b").unwrap()["Id"], "b");
    }

    #[test]
    fn tokens_come_from_the_query_or_a_header() {
        let mut query = HashMap::new();
        query.insert("api_key".to_string(), "from-query".to_string());
        let mut headers = HashMap::new();
        assert_eq!(api_key_from(&query, &headers), "from-query");
        headers.insert("X-Emby-Token".to_string(), "from-header".to_string());
        assert_eq!(api_key_from(&HashMap::new(), &headers), "from-header");
        headers.remove("X-Emby-Token");
        headers.insert("authorization".to_string(), "MediaBrowser abc".to_string());
        assert_eq!(api_key_from(&HashMap::new(), &headers), "abc");
        headers.insert(
            "authorization".into(),
            "Emby UserId=\"unverified\", Token=\"account-token\"".into(),
        );
        assert_eq!(api_key_from(&HashMap::new(), &headers), "account-token");
    }

    #[test]
    fn the_device_comes_from_the_request_too() {
        let mut query = HashMap::new();
        query.insert("DeviceId".to_string(), "dev-1".to_string());
        assert_eq!(device_id_from(&query, &HashMap::new()), "dev-1");
    }
}
