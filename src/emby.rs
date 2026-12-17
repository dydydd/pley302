//! The Emby side: ask the server what a source's path is, and point the answer
//! back at this service.

use std::collections::HashMap;

use serde_json::Value;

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
    if let Some(value) = header(headers, "authorization") {
        let lowered = value.to_ascii_lowercase();
        if lowered.starts_with("mediabrowser ") || lowered.starts_with("bearer ") {
            return value
                .split_once(' ')
                .map(|(_, rest)| rest.trim().to_string())
                .unwrap_or_default();
        }
    }
    String::new()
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

pub fn explicit_play_session(query: &HashMap<String, String>) -> Option<&str> {
    query.iter().find_map(|(name, value)| {
        (name.eq_ignore_ascii_case("PlaySessionId") || name.eq_ignore_ascii_case("play_session_id"))
            .then_some(value.as_str())
            .filter(|value| !value.is_empty())
    })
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
    play_session_id: &str,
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
        let target = redirect_url(
            base_url,
            item_id,
            &source_id,
            api_key,
            device_id,
            play_session_id,
        );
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
    play_session_id: &str,
) -> String {
    let mut query = vec![format!("MediaSourceId={}", urlencoding::encode(source_id))];
    query.push("Static=true".into());
    if !device_id.is_empty() {
        query.push(format!("DeviceId={}", urlencoding::encode(device_id)));
    }
    if !play_session_id.is_empty() {
        query.push(format!(
            "PlaySessionId={}",
            urlencoding::encode(play_session_id)
        ));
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
        let out = rewrite_playback_info(&info(), "42", "http://proxy", "k", "d", "play-1");
        let source = &out["MediaSources"][0];
        assert_eq!(source["Protocol"], "Http");
        assert_eq!(source["IsRemote"], true);
        let path = source["Path"].as_str().unwrap();
        assert!(path.starts_with("http://proxy/videos/42/stream?"));
        assert!(path.contains("MediaSourceId=src-1"));
        assert!(path.contains("PlaySessionId=play-1"));
        assert!(path.contains("api_key=k"));
        assert_eq!(source["DirectPlayUrl"], source["Path"]);
    }

    #[test]
    fn the_original_answer_is_untouched() {
        let original = info();
        let _ = rewrite_playback_info(&original, "42", "http://proxy", "", "", "");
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
    }

    #[test]
    fn the_device_comes_from_the_request_too() {
        let mut query = HashMap::new();
        query.insert("DeviceId".to_string(), "dev-1".to_string());
        assert_eq!(device_id_from(&query, &HashMap::new()), "dev-1");
    }
}
