//! The proxy: one ASGI-sized job, in axum.
//!
//! Requests fall into four buckets, in this order: `PlaybackInfo` (answered by
//! the real server, then rewritten), the play request (`/videos/{id}/stream`
//! and friends, answered with a 302), our own `/d/` and `/r/` routes, and
//! everything else passed through while the body streams.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use regex::Regex;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

use crate::cache::{PlaybackSessions, Redirects, Ttl};
use crate::config::EmbyServer;
use crate::emby::{
    self, UpstreamError, api_key_from, device_id_from, media_source_path, pick_source,
};
use crate::mapping::{self, Mapping, StrmIndex, Target};
use crate::resolver::Resolver;

static PLAYBACKINFO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^/items/(?P<item>[^/]+)/playbackinfo$").unwrap());
static STREAM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^/(?:videos|audio)/(?P<item>[^/]+)/(?:stream(?:\.[a-z0-9]{1,8})?|original)$")
        .unwrap()
});
static DOWNLOAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^/items/(?P<item>[^/]+)/download$").unwrap());
static DIRECT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^/d/(?P<path>.+)$").unwrap());
static RELAY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^/r/(?P<path>.+)$").unwrap());
static BASEHTML: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)basehtmlplayer\.js").unwrap());
static PLAYBACK_EVENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^/sessions/playing(?:/(?P<action>progress|stopped))?$").unwrap()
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
    pub sessions: PlaybackSessions,
    pub playback: Ttl<Value>,
    pub v115: Arc<dyn Resolver>,
    pub http: reqwest::Client,
    pub upstream_http: reqwest::Client,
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
    let peer = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0);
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

    if let Some(event) = PLAYBACK_EVENT.captures(&path) {
        record_playback_event(
            &proxy,
            event.name("action").map(|value| value.as_str()),
            &query,
            &headers,
            body.as_deref(),
        );
    }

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
        return play(
            &proxy,
            &item,
            &query,
            &headers,
            client_ip(&headers, peer.map(|peer| peer.ip())),
        )
        .await;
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

fn record_playback_event(
    proxy: &Proxy,
    action: Option<&str>,
    query: &HashMap<String, String>,
    headers: &HashMap<String, String>,
    body: Option<&[u8]>,
) {
    let payload: Option<Value> = body.and_then(|bytes| serde_json::from_slice(bytes).ok());
    let item = payload
        .as_ref()
        .and_then(|value| json_string(value, &["ItemId", "itemId", "item_id"]))
        .or_else(|| query.get("ItemId").cloned())
        .or_else(|| query.get("itemId").cloned())
        .unwrap_or_default();
    if item.is_empty() {
        return;
    }
    let device = device_id_from(query, headers);
    let source = payload
        .as_ref()
        .and_then(|value| {
            json_string(
                value,
                &["MediaSourceId", "mediaSourceId", "media_source_id"],
            )
        })
        .or_else(|| query.get("MediaSourceId").cloned())
        .unwrap_or_default();
    let agent = headers.get("user-agent").cloned().unwrap_or_default();
    match action {
        Some(action) if action.eq_ignore_ascii_case("stopped") => {
            proxy.sessions.stop(&item, &device);
            tracing::debug!("playback stopped for {item}");
        }
        Some(action) if action.eq_ignore_ascii_case("progress") => {
            proxy.sessions.progress(&item, &device, &source, &agent);
        }
        _ => {
            proxy.sessions.start(&item, &device, &source, &agent);
            tracing::debug!("playback started for {item}");
        }
    }
}

fn json_string(value: &Value, names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| value.get(*name).and_then(Value::as_str))
        .map(str::to_string)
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
    item.hash(&mut hasher);
    method.as_str().hash(&mut hasher);
    pairs.hash(&mut hasher);
    let key = format!("playback:{}:{:x}", item, hasher.finish());
    if let Some(cached) = proxy.playback.get(&key) {
        return axum::Json(cached).into_response();
    }

    let payload: Option<Value> = body.and_then(|bytes| serde_json::from_slice(bytes).ok());
    let answer = match emby::playback_info(
        &proxy.upstream_http,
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

    let base = base_url(proxy, headers);
    let token = api_key_from(query, headers);
    let device = device_id_from(query, headers);
    let rewritten = emby::rewrite_playback_info(&answer, item, &base, &token, &device);
    proxy.playback.put(&key, rewritten.clone());

    if proxy.prefetch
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
    ip: Option<IpAddr>,
) -> Response {
    let agent = headers.get("user-agent").cloned().unwrap_or_default();
    let device = device_id_from(query, headers);
    let wanted = query.get("MediaSourceId").cloned().unwrap_or_default();

    if let Some(url) = proxy.sessions.reuse(item, &device, &wanted, &agent) {
        crate::metrics::add(&crate::metrics::URL_HITS);
        tracing::info!("302 from active session for {item}");
        return redirect_response(&url);
    }
    let cache_base = format!("{item}:{wanted}:{agent}:{device}");
    let cache_key = format!("{cache_base}:{}", network_key(ip));
    if let Some(url) = proxy.redirects.reuse(&cache_key, &agent, &device) {
        proxy
            .sessions
            .remember(item, &device, &wanted, &agent, &url);
        crate::metrics::add(&crate::metrics::URL_HITS);
        tracing::info!("302 from cache for {item}");
        return redirect_response(&url);
    }
    let active_session = proxy.sessions.is_active(item, &device, &wanted, &agent);
    let address_changed = !active_session && proxy.redirects.has_prefix(&format!("{cache_base}:"));

    let answer = match emby::playback_info(
        &proxy.upstream_http,
        &proxy.server.host,
        item,
        query,
        headers,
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
    let mut url = match proxy.v115.resolve(&target, &agent, address_changed).await {
        Ok(url) => url,
        Err(message) => {
            tracing::warn!("play {item} failed: {message}");
            return error(StatusCode::BAD_GATEWAY, &message);
        }
    };
    if !active_session
        && !address_changed
        && proxy.verify
        && !reachable(&proxy.http, &url, &agent).await
    {
        tracing::info!("the link for {item} did not answer; minting another");
        url = match proxy.v115.resolve(&target, &agent, true).await {
            Ok(url) => url,
            Err(message) => return error(StatusCode::BAD_GATEWAY, &message),
        };
    }
    if !url.starts_with("http") {
        return error(StatusCode::BAD_GATEWAY, "115 gave no URL");
    }
    tracing::info!(
        "302 for {item} -> {}",
        url.chars().take(80).collect::<String>()
    );
    proxy.redirects.put(&cache_key, &agent, &device, &url);
    proxy
        .sessions
        .remember(item, &device, &wanted, &agent, &url);
    redirect_response(&url)
}

/// The public client address saved by a reverse proxy on this host.
///
/// The direct peer is authoritative unless it is loopback. Nginx overwrites
/// X-Real-IP and appends the direct client to X-Forwarded-For, so accepting
/// these headers only from loopback keeps a directly exposed listener from
/// letting callers choose their network key.
fn client_ip(headers: &HashMap<String, String>, peer: Option<IpAddr>) -> Option<IpAddr> {
    let peer = peer?;
    if !peer.is_loopback() {
        return Some(peer);
    }
    headers
        .get("x-real-ip")
        .and_then(|value| forwarded_ip(value))
        .or_else(|| {
            headers
                .get("x-forwarded-for")
                .and_then(|value| forwarded_ip(value))
        })
        .or(Some(peer))
}

fn forwarded_ip(value: &str) -> Option<IpAddr> {
    value
        .rsplit(',')
        .find_map(|part| part.trim().parse::<IpAddr>().ok())
}

fn network_key(ip: Option<IpAddr>) -> String {
    let mut hasher = DefaultHasher::new();
    ip.hash(&mut hasher);
    format!("{:x}", hasher.finish())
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
    let mut target = format!("{}{}", proxy.server.host.trim_end_matches('/'), uri.path());
    if let Some(query) = uri.query() {
        target.push('?');
        target.push_str(query);
    }
    let mut request = proxy.upstream_http.request(method.clone(), &target);
    for (name, value) in headers {
        let lowered = name.to_ascii_lowercase();
        if lowered == "content-length" || HOP_HEADERS.contains(&lowered.as_str()) {
            continue;
        }
        request = request.header(name, value);
    }
    if !headers.contains_key("host")
        && let Some(authority) = uri.authority()
    {
        request = request.header("host", authority.as_str());
    }
    if let Some(bytes) = body {
        request = request.body(bytes.to_vec());
    }
    let upstream = match request.send().await {
        Ok(response) => response,
        Err(err) => return error(StatusCode::BAD_GATEWAY, &format!("upstream: {err}")),
    };
    stream_upstream(upstream, force_buffer).await
}

async fn stream_upstream(upstream: reqwest::Response, buffer: bool) -> Response {
    let status = upstream.status();
    let headers = upstream.headers().clone();
    let mut response = if buffer {
        let bytes = upstream.bytes().await.unwrap_or_default();
        let patched = patch_cors(&bytes);
        Response::new(Body::from(patched))
    } else {
        Response::new(Body::from_stream(upstream.bytes_stream()))
    };
    *response.status_mut() = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::OK);
    let head = response.headers_mut();
    for (name, value) in headers.iter() {
        let lowered = name.as_str();
        if HOP_HEADERS.contains(&lowered) || (buffer && lowered == "content-length") {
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
