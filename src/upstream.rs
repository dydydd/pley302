//! Playback metadata and account authentication for Emby and Jellyfin.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::Value;

use reqwest::{Method, RequestBuilder};
use sha1::{Digest, Sha1};

use crate::config::{MediaServer, MediaServerKind, normalize_user_id, normalize_username};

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

fn authorization_field<'a>(fields: &'a str, name: &str) -> Option<&'a str> {
    fields.split(',').find_map(|field| {
        let (key, value) = field.trim().split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case(name)
            .then(|| value.trim().trim_matches('"'))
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
        if let Some(token) = header(headers, name).and_then(|value| authorization_token(value)) {
            return token.into();
        }
    }
    String::new()
}

pub(crate) fn authorization_token(value: &str) -> Option<&str> {
    let (scheme, fields) = value.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") {
        return Some(fields.trim()).filter(|token| !token.is_empty());
    }
    if scheme.eq_ignore_ascii_case("emby") || scheme.eq_ignore_ascii_case("mediabrowser") {
        let token = if !fields.contains('=') && scheme.eq_ignore_ascii_case("mediabrowser") {
            Some(fields.trim())
        } else {
            authorization_field(fields, "token")
        };
        return token.filter(|token| !token.is_empty());
    }
    None
}

/// Recognize old Pley credentials solely to reject retired accounts.
pub(crate) fn is_retired_token(token: &str) -> bool {
    token.starts_with("pley_ct_")
}

pub(crate) fn with_token(
    request: RequestBuilder,
    kind: MediaServerKind,
    token: &str,
) -> RequestBuilder {
    if kind == MediaServerKind::Jellyfin {
        request.header("Authorization", format!(r#"MediaBrowser Token="{token}""#))
    } else {
        request.header("X-Emby-Token", token)
    }
}

/// Persistence for the identities returned by successful upstream logins.
pub(crate) trait PlaybackLogins: Sync {
    fn playback_user_id(&self, server: &str, token: &str) -> Result<Option<String>, String>;
    fn store_playback_login(&self, server: &str, token: &str, id: &str) -> Result<(), String>;
}

/// An upstream user whose identity was confirmed with the current playback token.
pub(crate) struct PlaybackUser {
    pub id: String,
    pub username: Option<String>,
    pub can_play: bool,
    pub can_download: bool,
}

pub(crate) async fn current_user(
    http: &reqwest::Client,
    logins: Option<&dyn PlaybackLogins>,
    server: &MediaServer,
    token: &str,
) -> Result<PlaybackUser, UpstreamError> {
    let unauthorized = || UpstreamError {
        status: 401,
        message: "请使用媒体服务器的用户登录令牌".into(),
    };
    let unavailable = || UpstreamError {
        status: 502,
        message: "媒体服务器无法验证当前登录用户".into(),
    };
    if token.is_empty() || is_retired_token(token) {
        return Err(unauthorized());
    }
    let host = server.host.trim_end_matches('/');
    let kind = server.kind();
    let known_id = if kind == MediaServerKind::Emby {
        // Native Emby may lack /Users/Me. Recheck against the ID from a verified login.
        logins
            .map(|logins| logins.playback_user_id(host, token))
            .transpose()
            .map_err(|_| unavailable())?
            .flatten()
    } else {
        None
    };
    let user_path = known_id.as_deref().unwrap_or("Me");
    let response = with_token(
        http.get(server.upstream_url(&format!("/Users/{user_path}"))),
        kind,
        token,
    )
    .header("Accept", "application/json")
    .timeout(Duration::from_secs(8))
    .send()
    .await
    .map_err(|_| unavailable())?;
    let retry_login = || UpstreamError {
        status: 401,
        message: "请在播放器中通过当前代理重新登录 Emby".into(),
    };
    match response.status().as_u16() {
        401 | 403 => return Err(unauthorized()),
        400 | 404 if kind == MediaServerKind::Jellyfin => return Err(unauthorized()),
        404 if known_id.is_some() => return Err(unauthorized()),
        404 | 405 if kind == MediaServerKind::Emby => return Err(retry_login()),
        500 if kind == MediaServerKind::Emby && known_id.is_none() => {
            let guid_error = |message: &str| message.trim() == "Unrecognized Guid format.";
            let known_error = response
                .headers()
                .get("X-Application-Error-Code")
                .and_then(|value| value.to_str().ok())
                .is_some_and(guid_error);
            return Err(
                if known_error || response.text().await.as_deref().is_ok_and(guid_error) {
                    retry_login()
                } else {
                    unavailable()
                },
            );
        }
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
    if known_id.as_ref().is_some_and(|expected| expected != &id) {
        return Err(unauthorized());
    }
    let username = ["Username", "UserName", "username", "Name", "name"]
        .iter()
        .find_map(|key| user[*key].as_str())
        .and_then(normalize_username);
    Ok(PlaybackUser {
        id,
        username,
        can_play: user["Policy"]["EnableMediaPlayback"] != false,
        can_download: user["Policy"]["EnableContentDownloading"] != false,
    })
}

pub(crate) fn remember_playback_login(
    logins: &dyn PlaybackLogins,
    host: &str,
    token: &str,
    id: &str,
) -> Result<(), String> {
    logins.store_playback_login(host.trim_end_matches('/'), token, id)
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
    for name in ["x-emby-authorization", "authorization"] {
        if let Some((scheme, fields)) =
            header(headers, name).and_then(|value| value.split_once(' '))
            && (scheme.eq_ignore_ascii_case("emby") || scheme.eq_ignore_ascii_case("mediabrowser"))
            && let Some(id) = authorization_field(fields, "deviceid").filter(|id| !id.is_empty())
        {
            return id.into();
        }
    }
    String::new()
}

/// A stable key for one player session.
///
/// The access token is minted per device login, so it survives clients that
/// rotate `DeviceId` on every range request while still separating two devices
/// that watch the same file at once. Hashed so the token never reaches logs or
/// the database. Falls back to explicit play/device ids and finally the agent.
pub fn playback_session(
    query: &HashMap<String, String>,
    token: &str,
    device: &str,
    agent: &str,
) -> String {
    if let Some(session) = explicit_play_session(query) {
        return format!("p-{session}");
    }
    if !token.is_empty() {
        let digest = Sha1::digest(token.as_bytes());
        return format!("t-{:x}", digest)[..18].to_string();
    }
    if !device.is_empty() {
        return device.to_string();
    }
    agent.to_string()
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

/// Rewrite only media sources whose delivery the gateway can take over.
pub fn rewrite_playback_info(
    info: &Value,
    item_id: &str,
    base_url: &str,
    api_key: &str,
    device_id: &str,
    play_session_id: &str,
    can_take_over: impl Fn(&Value) -> bool,
) -> Value {
    let mut out = info.clone();
    let Some(sources) = out.get_mut("MediaSources").and_then(Value::as_array_mut) else {
        return out;
    };
    for source in sources.iter_mut() {
        if !can_take_over(source) {
            continue;
        }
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
        map.insert("SupportsTranscoding".into(), Value::Bool(false));
        map.insert("RequiresOpening".into(), Value::Bool(false));
        map.insert("RequiresClosing".into(), Value::Bool(false));
        for field in [
            "TranscodingUrl",
            "TranscodingContainer",
            "TranscodingSubProtocol",
        ] {
            map.remove(field);
        }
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
pub(crate) struct PlaybackRequest<'a> {
    pub method: &'a Method,
    pub item: &'a str,
    pub query: &'a HashMap<String, String>,
    pub headers: &'a HashMap<String, String>,
    pub body: Option<&'a [u8]>,
}

impl PlaybackRequest<'_> {
    pub(crate) async fn send(
        self,
        http: &reqwest::Client,
        server: &MediaServer,
    ) -> Result<Value, UpstreamError> {
        let Self {
            method,
            item,
            query,
            headers,
            body,
        } = self;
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
        let url = server.upstream_url(&format!("/Items/{item}/PlaybackInfo"));
        let mut request = http.request(method.clone(), url);
        let token = api_key_from(query, headers);
        request = if server.kind() == MediaServerKind::Jellyfin {
            request.query(query)
        } else {
            request.query(&params)
        }
        .timeout(std::time::Duration::from_secs(60));
        // Emby Web sends its token in the query string on PlaybackInfo. Only a
        // few parameters are forwarded, so re-attach the token as a header or
        // the upstream answers 401 and the item page shows a login error.
        let mut auth_set = false;
        if !token.is_empty() {
            if server.kind() == MediaServerKind::Jellyfin {
                let has_authorization = headers
                    .get("authorization")
                    .is_some_and(|value| authorization_token(value).is_some());
                if !has_authorization {
                    request =
                        request.header("authorization", format!(r#"MediaBrowser Token="{token}""#));
                    auth_set = true;
                }
            } else {
                request = request.header("x-emby-token", &token);
                auth_set = true;
            }
        }
        for (name, value) in headers {
            let lowered = name.to_ascii_lowercase();
            if matches!(
                lowered.as_str(),
                "content-length"
                    | "content-type"
                    | "accept-encoding"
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
            // The token was just attached from the query string; forwarding the
            // original header as well would send a duplicated, invalid value.
            if auth_set
                && matches!(
                    lowered.as_str(),
                    "x-emby-token"
                        | "x-mediabrowser-token"
                        | "x-emby-authorization"
                        | "authorization"
                )
            {
                continue;
            }
            request = request.header(name, value);
        }
        if let Some(body) = body.filter(|body| !body.is_empty()) {
            request = request
                .header("Content-Type", "application/json")
                .body(body.to_vec());
        }
        let response = request.send().await.map_err(|err| UpstreamError {
            status: 502,
            message: format!("PlaybackInfo failed: {}", err.without_url()),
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
        json!({"MediaSources": [{
            "Id": "src-1",
            "Path": "/mnt/115/Media/x.mkv",
            "Container": "mkv",
            "TranscodingUrl": "/videos/42/master.m3u8"
        }]})
    }

    #[test]
    fn playback_info_points_back_here() {
        let out =
            rewrite_playback_info(&info(), "42", "http://proxy", "k", "d", "play-1", |_| true);
        let source = &out["MediaSources"][0];
        assert_eq!(source["Protocol"], "Http");
        assert_eq!(source["IsRemote"], true);
        assert_eq!(source["SupportsTranscoding"], false);
        assert!(source.get("TranscodingUrl").is_none());
        let path = source["Path"].as_str().unwrap();
        assert!(path.starts_with("http://proxy/videos/42/stream?"));
        assert!(path.contains("MediaSourceId=src-1"));
        assert!(path.contains("api_key=k"));
        assert_eq!(source["DirectPlayUrl"], source["Path"]);
    }

    #[test]
    fn the_original_answer_is_untouched() {
        let original = info();
        let _ = rewrite_playback_info(&original, "42", "http://proxy", "", "", "", |_| true);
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

    #[test]
    fn a_session_survives_a_rotating_device_id() {
        let mut first = HashMap::new();
        first.insert("DeviceId".to_string(), "cli-e".to_string());
        let mut second = HashMap::new();
        second.insert("DeviceId".to_string(), "cli-f".to_string());
        let one = playback_session(&first, "token-a", "cli-e", "ua");
        let two = playback_session(&second, "token-a", "cli-f", "ua");
        assert_eq!(one, two);
        assert_ne!(one, playback_session(&first, "token-b", "cli-e", "ua"));
        assert!(one.starts_with("t-"));
        assert!(!one.contains("token-a"));
    }

    #[test]
    fn a_session_falls_back_without_a_token() {
        let mut query = HashMap::new();
        query.insert("PlaySessionId".to_string(), "play-1".to_string());
        assert_eq!(playback_session(&query, "", "dev-1", "ua"), "p-play-1");
        assert_eq!(
            playback_session(&HashMap::new(), "", "dev-1", "ua"),
            "dev-1"
        );
        assert_eq!(playback_session(&HashMap::new(), "", "", "ua"), "ua");
    }
}
