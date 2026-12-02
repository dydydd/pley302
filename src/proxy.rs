//! The proxy: one ASGI-sized job, in axum.
//!
//! Requests fall into four buckets, in this order: `PlaybackInfo` (answered by
//! the real server, then rewritten), the play request (`/videos/{id}/stream`
//! and friends, answered with a 302), our own `/d/` and `/r/` routes, and
//! everything else passed through while the body streams.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use regex::Regex;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

use crate::cache::{Redirects, Ttl};
use crate::config::EmbyServer;
use crate::emby::{
    self, PLEY_COMPAT_TOKEN_PREFIX, UpstreamError, api_key_from, device_id_from, media_source_path,
    pick_source,
};
use crate::library::Library;
use crate::mapping::{self, Mapping, StrmIndex, Target};
use crate::resolver::Resolver;

static PLAYBACKINFO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^/(?:emby/)?items/(?P<item>[^/]+)/playbackinfo$").unwrap());
static STREAM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^/(?:emby/)?(?:videos|audio)/(?P<item>[^/]+)/(?:stream(?:\.[a-z0-9]{1,8})?|original)$")
        .unwrap()
});
static DOWNLOAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^/(?:emby/)?items/(?P<item>[^/]+)/download$").unwrap());
static DIRECT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^/d/(?P<path>.+)$").unwrap());
static RELAY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^/r/(?P<path>.+)$").unwrap());
static BASEHTML: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)basehtmlplayer\.js").unwrap());
static SIGN_IN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^/(?:emby/)?users/authenticatebyname$").unwrap());

static PASSTHROUGH_HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(60))
        .build()
        .expect("media proxy HTTP client")
});

const HOP_HEADERS: [&str; 8] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
];

pub struct Proxy {
    pub server: EmbyServer,
    pub mapping: Mapping,
    pub index: Mutex<StrmIndex>,
    pub redirects: Redirects,
    pub playback: Ttl<Value>,
    pub login_names: Option<Arc<Library>>,
    pub v115: Arc<dyn Resolver>,
    pub http: reqwest::Client,
    pub rewrite_cors_js: bool,
    pub prefetch: bool,
    pub verify: bool,
}

impl Proxy {
    pub fn resolve(&self, path: &str) -> Target {
        mapping::resolve_media(&self.index, &self.mapping, path)
    }
}

pub fn app(proxy: Arc<Proxy>) -> Router {
    Router::new().fallback(dispatch).with_state(proxy)
}

async fn dispatch(State(proxy): State<Arc<Proxy>>, request: axum::extract::Request) -> Response {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path().to_string();
    let query: HashMap<String, String> = parts
        .uri
        .query()
        .map(|text| {
            url::form_urlencoded::parse(text.as_bytes())
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect()
        })
        .unwrap_or_default();
    let headers: HashMap<String, String> = parts
        .headers
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|text| (name.as_str().to_string(), text.to_string()))
        })
        .collect();
    let agent = headers.get("user-agent").cloned().unwrap_or_default();
    // Logged at debug: the server's own web app polls several times a second.
    tracing::debug!(
        "{} {} ua={:?}",
        parts.method,
        truncate(&path, 120),
        truncate(&agent, 40)
    );

    if parts.method == Method::OPTIONS {
        return cors_no_content();
    }

    let body = if parts.method == Method::POST
        || parts.method == Method::PUT
        || parts.method == Method::PATCH
    {
        match axum::body::to_bytes(body, 32 * 1024 * 1024).await {
            Ok(bytes) => Some(bytes),
            Err(err) => return error(StatusCode::BAD_REQUEST, &format!("body: {err}")),
        }
    } else {
        None
    };

    if let Some(captures) = PLAYBACKINFO.captures(&path) {
        let item = captures
            .name("item")
            .map(|m| m.as_str().to_string())
            .unwrap_or_default();
        return playback_info(
            &proxy,
            &parts.method,
            &item,
            &query,
            &headers,
            body.as_deref(),
        )
        .await;
    }
    if let Some(captures) = DIRECT.captures(&path) {
        let inner = captures
            .name("path")
            .map(|m| m.as_str())
            .unwrap_or_default();
        let decoded = urlencoding::decode(inner)
            .map(|text| text.into_owned())
            .unwrap_or_else(|_| inner.to_string());
        return direct(&proxy, &headers, &decoded, None).await;
    }
    if let Some(captures) = RELAY.captures(&path) {
        let inner = captures
            .name("path")
            .map(|m| m.as_str())
            .unwrap_or_default();
        let decoded = urlencoding::decode(inner)
            .map(|text| text.into_owned())
            .unwrap_or_else(|_| inner.to_string());
        return direct(&proxy, &headers, &decoded, Some(())).await;
    }
    if STREAM.is_match(&path) || DOWNLOAD.is_match(&path) {
        let item = STREAM
            .captures(&path)
            .or_else(|| DOWNLOAD.captures(&path))
            .and_then(|c| c.name("item").map(|m| m.as_str().to_string()))
            .unwrap_or_default();
        return play(&proxy, &item, &query, &headers).await;
    }
    let force_buffer = proxy.rewrite_cors_js && BASEHTML.is_match(&path);
    passthrough(
        &proxy,
        &parts.method,
        &parts.uri,
        &headers,
        body.as_deref(),
        force_buffer,
    )
    .await
}

fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn cors_no_content() -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    let headers = response.headers_mut();
    headers.insert("Access-Control-Allow-Origin", "*".parse().unwrap());
    headers.insert(
        "Access-Control-Allow-Methods",
        "GET, HEAD, POST, OPTIONS".parse().unwrap(),
    );
    headers.insert("Access-Control-Allow-Headers", "*".parse().unwrap());
    headers.insert("Access-Control-Max-Age", "86400".parse().unwrap());
    response
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, axum::Json(json!({ "error": message }))).into_response()
}

fn redirect_response(location: &str) -> Response {
    // A header carries bytes, not text: percent-encode anything outside ASCII
    // (115's own URLs already are, a hand-written mapping need not be).
    let target = match url::Url::parse(location) {
        Ok(parsed) => parsed.to_string(),
        Err(_) => location.to_string(),
    };
    let Ok(value) = axum::http::HeaderValue::from_str(&target) else {
        return error(
            StatusCode::BAD_GATEWAY,
            "the redirect target is not a usable address",
        );
    };
    let mut response = StatusCode::FOUND.into_response();
    let headers = response.headers_mut();
    headers.insert("Location", value);
    headers.insert("Cache-Control", "no-store".parse().unwrap());
    headers.insert("Access-Control-Allow-Origin", "*".parse().unwrap());
    response
}

/// PlaybackInfo: ask the server, then point every source back here.
async fn playback_info(
    proxy: &Arc<Proxy>,
    method: &Method,
    item: &str,
    query: &HashMap<String, String>,
    headers: &HashMap<String, String>,
    body: Option<&[u8]>,
) -> Response {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    let mut pairs: Vec<(&String, &String)> = query.iter().collect();
    pairs.sort();
    let token = api_key_from(query, headers);
    let device = device_id_from(query, headers);
    let base = base_url(proxy, headers);
    item.hash(&mut hasher);
    method.as_str().hash(&mut hasher);
    pairs.hash(&mut hasher);
    token.hash(&mut hasher);
    device.hash(&mut hasher);
    base.hash(&mut hasher);
    body.hash(&mut hasher);
    let key = format!("playback:{}:{:x}", item, hasher.finish());
    let cacheable = !proxy.server.uses_user_115();
    if cacheable && let Some(cached) = proxy.playback.get(&key) {
        return axum::Json(cached).into_response();
    }

    let payload: Option<Value> = body.and_then(|bytes| serde_json::from_slice(bytes).ok());
    let answer = match emby::playback_info(
        &proxy.http,
        &proxy.server.host,
        item,
        query,
        headers,
        payload.as_ref(),
    )
    .await
    {
        Ok(value) => value,
        Err(UpstreamError { status, message }) => {
            tracing::warn!("PlaybackInfo for {item} failed: {message}");
            return error(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                &message,
            );
        }
    };

    let rewritten = emby::rewrite_playback_info(&answer, item, &base, &token, &device);
    if cacheable {
        proxy.playback.put(&key, rewritten.clone());
    }

    if proxy.prefetch
        && !proxy.login_names.as_ref().is_some_and(|library| {
            library.has_personal_accounts(proxy.server.host.trim_end_matches('/'))
        })
        && let Some(source) = pick_source(&answer, "")
    {
        let path = media_source_path(&source);
        if !path.is_empty() {
            let agent = headers.get("user-agent").cloned().unwrap_or_default();
            let proxy = proxy.clone();
            tokio::spawn(async move {
                let target = proxy.resolve(&path);
                if target.needs_115() {
                    let _ = proxy.v115.resolve(&target, &agent, false).await;
                }
            });
        }
    }
    axum::Json(rewritten).into_response()
}

fn base_url(proxy: &Arc<Proxy>, headers: &HashMap<String, String>) -> String {
    if !proxy.server.public_address.is_empty() {
        return proxy.server.public_address.clone();
    }
    if let Some(host) = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get("host"))
    {
        let scheme = headers
            .get("x-forwarded-proto")
            .cloned()
            .unwrap_or_else(|| "http".to_string());
        return format!("{scheme}://{host}");
    }
    format!("http://127.0.0.1:{}", proxy.server.proxy_port)
}

/// The play request: a 302 to the edge, or a 404 when nothing maps.
async fn play(
    proxy: &Arc<Proxy>,
    item: &str,
    query: &HashMap<String, String>,
    headers: &HashMap<String, String>,
) -> Response {
    let agent = headers.get("user-agent").cloned().unwrap_or_default();
    let device = device_id_from(query, headers);
    let wanted = query.get("MediaSourceId").cloned().unwrap_or_default();
    let token = api_key_from(query, headers);
    let pley_login = token.starts_with(PLEY_COMPAT_TOKEN_PREFIX);
    let private = proxy.server.uses_user_115();
    let has_personal = !token.is_empty()
        && proxy.login_names.as_ref().is_some_and(|library| {
            library.has_personal_accounts(proxy.server.host.trim_end_matches('/'))
        });
    let user = if !private && !has_personal {
        None
    } else {
        match emby::current_user(
            &proxy.http,
            proxy.login_names.as_deref(),
            &proxy.server.host,
            &token,
        )
        .await
        {
            Ok(mut user) => {
                if pley_login
                    && user.username.is_none()
                    && let Some(library) = &proxy.login_names
                {
                    match library.pley_username(proxy.server.host.trim_end_matches('/'), &user.id) {
                        Ok(username) => user.username = username,
                        Err(message) => return error(StatusCode::BAD_GATEWAY, &message),
                    }
                }
                Some(user)
            }
            Err(err) => {
                return error(
                    StatusCode::from_u16(err.status).unwrap_or(StatusCode::BAD_GATEWAY),
                    &err.message,
                );
            }
        }
    };

    let token_hash = Sha1::digest(&token);
    let mut cache_key = format!(
        "{item}:{wanted}:{}:{token_hash:x}",
        user.as_ref().map_or("", |user| user.id.as_str())
    );
    if user.is_none()
        && let Some(url) = proxy.redirects.reuse(&cache_key, &agent, &device)
    {
        crate::metrics::add(&crate::metrics::URL_HITS);
        tracing::info!("302 from cache for {item}");
        return redirect_response(&url);
    }

    // In user mode, identify the caller and check item access using the same credential.
    let mut authorized_query;
    let mut authorized_headers;
    let (upstream_query, upstream_headers) = if let Some(user) = &user {
        authorized_query = query.clone();
        authorized_query.remove("userId");
        authorized_query.remove("api_key");
        authorized_query.insert("UserId".into(), user.id.clone());
        authorized_headers = headers.clone();
        authorized_headers.retain(|key, _| {
            !matches!(
                key.as_str(),
                "authorization"
                    | "x-emby-authorization"
                    | "x-emby-token"
                    | "x-mediabrowser-token"
                    | "cookie"
            )
        });
        authorized_headers.insert("x-emby-token".into(), token);
        (&authorized_query, &authorized_headers)
    } else {
        (query, headers)
    };
    let answer = match emby::playback_info(
        &proxy.http,
        &proxy.server.host,
        item,
        upstream_query,
        upstream_headers,
        None,
    )
    .await
    {
        Ok(value) => value,
        Err(UpstreamError { status, message }) => {
            tracing::warn!("play {item} could not ask for PlaybackInfo: {message}");
            return error(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                &message,
            );
        }
    };
    let Some(source) = pick_source(&answer, &wanted) else {
        return error(
            StatusCode::NOT_FOUND,
            "the server listed no source for this item",
        );
    };
    let path = media_source_path(&source);
    if path.is_empty() {
        return error(StatusCode::NOT_FOUND, "the source has no path");
    }
    if proxy.mapping.is_ignored(&path) {
        // The owner said this prefix is not ours to answer: hand it upstream.
        return error(StatusCode::NOT_FOUND, "this path is left to the server");
    }
    let target = proxy.resolve(&path);
    let account_key = user.as_ref().and_then(|user| {
        let personal = format!("personal:{}", user.id);
        if proxy.v115.has_user_account(&personal) {
            return Some(personal);
        }
        user.username
            .as_ref()
            .map(|name| format!("name:{name}"))
            .filter(|key| proxy.v115.has_user_account(key))
            .or_else(|| {
                let key = format!("id:{}", user.id);
                proxy.v115.has_user_account(&key).then_some(key)
            })
    });
    let mut directory = None;
    if let Some(user) = &user {
        if private && target.needs_115() && account_key.is_none() {
            let message = if pley_login && user.username.is_none() {
                "请通过当前代理重新登录 Pley 一次，以验证登录用户名"
            } else {
                "此 Emby/Pley 用户还没有配置 115 播放账号"
            };
            return error(StatusCode::FORBIDDEN, message);
        }
        if let Some(key) = &account_key {
            cache_key.push(':');
            cache_key.push_str(key);
            if target.needs_115()
                && !key.starts_with("personal:")
                && let Some(library) = &proxy.login_names
                && let Some(account) = proxy
                    .server
                    .assigned_115(&user.id, user.username.as_deref())
                && let Some(scope) = proxy.server.assigned_folder_scope(account)
            {
                match library.assigned_folder(
                    proxy.server.host.trim_end_matches('/'),
                    &user.id,
                    &scope,
                ) {
                    Ok(Some((cid, _))) if cid != account.target_cid.trim() => {
                        cache_key.push(':');
                        cache_key.push_str(&cid);
                        directory = Some(cid);
                    }
                    Ok(_) => {}
                    Err(message) => return error(StatusCode::BAD_GATEWAY, &message),
                }
            }
        }
        cache_key.push(':');
        cache_key.push_str(&target.value);
        if !account_key
            .as_deref()
            .is_some_and(|key| key.starts_with("personal:"))
            && let Some(url) = proxy.redirects.reuse(&cache_key, &agent, &device)
        {
            crate::metrics::add(&crate::metrics::URL_HITS);
            return redirect_response(&url);
        }
    }
    let mut url = match proxy
        .v115
        .resolve_in_directory(
            &target,
            &agent,
            false,
            account_key.as_deref(),
            directory.as_deref(),
        )
        .await
    {
        Ok(url) => url,
        Err(message) => {
            tracing::warn!("play {item} failed: {message}");
            return error(StatusCode::BAD_GATEWAY, &message);
        }
    };
    if proxy.verify && !reachable(&proxy.http, &url, &agent).await {
        tracing::info!("the link for {item} did not answer; minting another");
        url = match proxy
            .v115
            .resolve_in_directory(
                &target,
                &agent,
                true,
                account_key.as_deref(),
                directory.as_deref(),
            )
            .await
        {
            Ok(url) => url,
            Err(message) => return error(StatusCode::BAD_GATEWAY, &message),
        };
    }
    if !url.starts_with("http") {
        return error(StatusCode::BAD_GATEWAY, "115 gave no URL");
    }
    tracing::info!("302 for {item}");
    proxy.redirects.put(&cache_key, &agent, &device, &url);
    redirect_response(&url)
}

/// A HEAD to the edge: a link 115 already dropped should not be handed on.
async fn reachable(client: &reqwest::Client, url: &str, agent: &str) -> bool {
    match client
        .head(url)
        .header("User-Agent", agent)
        .timeout(Duration::from_secs(8))
        .send()
        .await
    {
        Ok(response) => response.status().as_u16() < 400,
        Err(err) => {
            tracing::debug!("the link did not answer: {err}");
            false
        }
    }
}

/// `/d/` (a 302) and `/r/` (the bytes, relayed).
async fn direct(
    proxy: &Arc<Proxy>,
    headers: &HashMap<String, String>,
    path: &str,
    relay: Option<()>,
) -> Response {
    let agent = headers.get("user-agent").cloned().unwrap_or_default();
    if proxy.mapping.is_ignored(path) {
        return error(StatusCode::NOT_FOUND, "this path is left to the server");
    }
    let target = proxy.resolve(path);
    if proxy.server.uses_user_115() && target.needs_115() {
        return error(
            StatusCode::FORBIDDEN,
            "按用户播放时，请通过 Emby/Pley 媒体条目获取直链",
        );
    }
    if relay.is_none() && (target.kind == crate::mapping::Kind::Http) {
        return redirect_response(&target.value);
    }
    if target.kind == crate::mapping::Kind::Local {
        return local_file(&target.value, headers).await;
    }
    // The same cache the play route uses, so the panel lists these too and a
    // sequential request does not mint a link it already has.
    let cache_key = format!("d:{path}:{agent}");
    if let Some(url) = proxy.redirects.reuse(&cache_key, &agent, "") {
        crate::metrics::add(&crate::metrics::URL_HITS);
        return redirect_response(&url);
    }
    // `resolve` refreshes the index itself when a link turns out stale, so a
    // failure here is final: asking a second time would only list again.
    match proxy.v115.resolve(&target, &agent, false).await {
        Ok(url) if relay.is_some() => relay_bytes(proxy, &url, headers).await,
        Ok(url) => {
            proxy.redirects.put(&cache_key, &agent, "", &url);
            redirect_response(&url)
        }
        Err(message) => {
            tracing::warn!("/d/{path} failed: {message}");
            error(StatusCode::BAD_GATEWAY, &message)
        }
    }
}

async fn relay_bytes(proxy: &Arc<Proxy>, url: &str, headers: &HashMap<String, String>) -> Response {
    let mut request = proxy.http.get(url);
    for name in ["range", "accept", "user-agent"] {
        if let Some(value) = headers.get(name) {
            request = request.header(name, value);
        }
    }
    match request.send().await {
        Ok(upstream) => stream_upstream(upstream, false).await,
        Err(err) => error(StatusCode::BAD_GATEWAY, &format!("relay failed: {err}")),
    }
}

async fn local_file(path: &str, headers: &HashMap<String, String>) -> Response {
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return error(StatusCode::NOT_FOUND, "no such file");
    };
    let size = match file.metadata().await {
        Ok(meta) => meta.len(),
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{err}")),
    };
    let mime = mime_for(path);
    let requested = headers.get("range").cloned().unwrap_or_default();
    let (start, end) = parse_range(&requested, size);
    if let Some(start) = start {
        use tokio::io::AsyncSeekExt;
        if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
            return error(StatusCode::RANGE_NOT_SATISFIABLE, "bad range");
        }
        let length = end.saturating_sub(start) + 1;
        let stream = ReaderStream::new(file.take(length));
        let mut response = Response::new(Body::from_stream(stream));
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        let head = response.headers_mut();
        head.insert("Content-Type", mime.parse().unwrap());
        head.insert("Content-Length", length.to_string().parse().unwrap());
        head.insert(
            "Content-Range",
            format!("bytes {start}-{end}/{size}").parse().unwrap(),
        );
        head.insert("Accept-Ranges", "bytes".parse().unwrap());
        return response;
    }
    let stream = ReaderStream::new(file);
    let mut response = Response::new(Body::from_stream(stream));
    let head = response.headers_mut();
    head.insert("Content-Type", mime.parse().unwrap());
    head.insert("Content-Length", size.to_string().parse().unwrap());
    head.insert("Accept-Ranges", "bytes".parse().unwrap());
    response
}

fn parse_range(text: &str, size: u64) -> (Option<u64>, u64) {
    let Some(rest) = text.trim().strip_prefix("bytes=") else {
        return (None, size.saturating_sub(1));
    };
    let first = rest.split(',').next().unwrap_or("");
    let Some((start, end)) = first.split_once('-') else {
        return (None, size.saturating_sub(1));
    };
    if start.is_empty() {
        let last: u64 = end.trim().parse().unwrap_or(0);
        let from = size.saturating_sub(last);
        return (Some(from), size.saturating_sub(1));
    }
    let from: u64 = start.trim().parse().unwrap_or(0);
    let to = if end.trim().is_empty() {
        size.saturating_sub(1)
    } else {
        end.trim()
            .parse::<u64>()
            .unwrap_or(size.saturating_sub(1))
            .min(size.saturating_sub(1))
    };
    (Some(from.min(size.saturating_sub(1))), to)
}

fn mime_for(path: &str) -> String {
    let extension = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match extension.as_str() {
        "mkv" => "video/x-matroska",
        "mp4" => "video/mp4",
        "ts" => "video/mp2t",
        "m4v" => "video/x-m4v",
        "avi" => "video/x-msvideo",
        "mov" => "video/quicktime",
        "flac" => "audio/flac",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "srt" => "application/x-subrip",
        "ass" => "text/x-ssa",
        "vtt" => "text/vtt",
        "nfo" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
    .to_string()
}

/// Everything else: the same request, upstream, with the body streaming back.
async fn passthrough(
    proxy: &Arc<Proxy>,
    method: &Method,
    uri: &Uri,
    headers: &HashMap<String, String>,
    body: Option<&[u8]>,
    force_buffer: bool,
) -> Response {
    let observed_at = crate::watch::now_ms();
    let mut target = format!("{}{}", proxy.server.host.trim_end_matches('/'), uri.path());
    if let Some(query) = uri.query() {
        target.push('?');
        target.push_str(query);
    }
    let mut request = PASSTHROUGH_HTTP.request(method.clone(), &target);
    for (name, value) in headers {
        let lowered = name.to_ascii_lowercase();
        if lowered == "host"
            || lowered == "content-length"
            || HOP_HEADERS.contains(&lowered.as_str())
        {
            continue;
        }
        request = request.header(name, value);
    }
    if let Some(bytes) = body {
        request = request.body(bytes.to_vec());
    }
    let upstream = match request.send().await {
        Ok(response) => response,
        Err(err) => return error(StatusCode::BAD_GATEWAY, &format!("upstream: {err}")),
    };
    if upstream.status().is_redirection() {
        // The browser needs the new document URL to resolve relative assets.
        let location = local_redirect(&upstream, &proxy.server.host);
        let mut response = stream_upstream(upstream, false).await;
        if let Some(location) = location {
            response.headers_mut().insert(header::LOCATION, location);
        }
        return response;
    }
    if let Some(library) = &proxy.login_names
        && *method == Method::POST
        && upstream.status().is_success()
        && let Some(report) = crate::watch::Report::parse(uri.path())
        && let Some(payload) = body.and_then(|body| serde_json::from_slice::<Value>(body).ok())
    {
        let query = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
            .into_owned()
            .collect();
        let token = api_key_from(&query, headers);
        let device = device_id_from(&query, headers);
        crate::watch::record(
            &proxy.http,
            library,
            proxy.server.host.trim_end_matches('/'),
            &token,
            &device,
            (report, payload, observed_at),
        )
        .await;
    }
    if let Some(library) = &proxy.login_names
        && *method == Method::POST
        && SIGN_IN.is_match(uri.path())
        && upstream.status().is_success()
        && let Some(body) = body
    {
        let status = upstream.status();
        let headers = upstream.headers().clone();
        let bytes = match upstream.bytes().await {
            Ok(bytes) => bytes,
            Err(_) => return error(StatusCode::BAD_GATEWAY, "无法读取登录响应"),
        };
        if let Err(err) = emby::remember_playback_login(library, &proxy.server.host, body, &bytes) {
            tracing::warn!("could not record playback login: {err}");
        }
        return upstream_response(status, headers, Body::from(bytes));
    }
    stream_upstream(upstream, force_buffer).await
}

fn local_redirect(upstream: &reqwest::Response, host: &str) -> Option<header::HeaderValue> {
    let location = upstream.headers().get(header::LOCATION)?.to_str().ok()?;
    let target = upstream.url().join(location).ok()?;
    if target.origin() != upstream.url().origin() {
        return None;
    }
    let base = url::Url::parse(host).ok()?;
    let prefix = base.path().trim_end_matches('/');
    let path = target.path().strip_prefix(prefix)?;
    let path = if path.is_empty() { "/" } else { path };
    if !path.starts_with('/') || path.starts_with("//") {
        return None;
    }
    let mut local = path.to_string();
    if let Some(query) = target.query() {
        local.push('?');
        local.push_str(query);
    }
    if let Some(fragment) = target.fragment() {
        local.push('#');
        local.push_str(fragment);
    }
    header::HeaderValue::from_str(&local).ok()
}

async fn stream_upstream(upstream: reqwest::Response, buffer: bool) -> Response {
    let status = upstream.status();
    let headers = upstream.headers().clone();
    let body = if buffer {
        let bytes = upstream.bytes().await.unwrap_or_default();
        let patched = patch_cors(&bytes);
        Body::from(patched)
    } else {
        Body::from_stream(upstream.bytes_stream())
    };
    upstream_response(status, headers, body)
}

fn upstream_response(status: StatusCode, headers: axum::http::HeaderMap, body: Body) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let head = response.headers_mut();
    for (name, value) in headers.iter() {
        if HOP_HEADERS.contains(&name.as_str()) {
            continue;
        }
        head.append(name.clone(), value.clone());
    }
    response
}

/// A remote direct-play source is fetched with `crossorigin="anonymous"`, which
/// a CDN without CORS headers refuses; the attribute is dropped.
fn patch_cors(bytes: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(bytes).into_owned();
    text.replace("crossorigin=\"anonymous\"", "")
        .replace("crossorigin='anonymous'", "")
        .replace("crossOrigin=\"anonymous\"", "")
        .into_bytes()
}

pub async fn wait_ready(client: &reqwest::Client, url: &str) -> bool {
    for _ in 0..20 {
        if let Ok(response) = client.get(url).timeout(Duration::from_secs(2)).send().await
            && response.status().is_success()
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    false
}
