//! The proxy: one ASGI-sized job, in axum.
//!
//! Requests fall into four buckets, in this order: `PlaybackInfo` (answered by
//! the real server, then rewritten), the play request (`/videos/{id}/stream`
//! and friends, answered with a 302), our own `/d/` and `/r/` routes, and
//! everything else passed through while the body streams.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use regex::Regex;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio_util::io::ReaderStream;

use crate::account_store::EXPIRED_MESSAGE;
use crate::cache::{Redirects, Ttl};
use crate::config::{EmbyServer, normalize_user_id};
use crate::emby::{
    self, PlaybackLogins, PlaybackUser, UpstreamError, api_key_from, device_id_from,
    media_source_path, pick_source,
};
use crate::library::Library;
use crate::mapping::{self, Kind, Mapping, StrmIndex, Target};
use crate::playback;
use crate::resolver::Resolver;
use crate::watch::{self, Observation, Report};

static PLAYBACKINFO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^/(?:emby/)?items/(?P<item>[^/]+)/playbackinfo$").unwrap());
static STREAM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^/(?:emby/)?(?:videos|audio)/(?P<item>[^/]+)/(?:stream(?:\.[a-z0-9]{1,8})?|original)$")
        .unwrap()
});
static DOWNLOAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^/(?:emby/)?items/(?P<item>[^/]+)/download$").unwrap());
static PLAYBACK_SEGMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^/(?:emby/)?(?:(?:videos|audio)/[^/]+/(?:hls[^/]*(?:/|$)|[^/]+\.(?:m3u8|mpd|ts|m4s)$)|livetv/livestreamfiles/)").unwrap()
});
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

/// The upstream server, playback resolver and caches for one listening port.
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
    pub verify: bool,
    pub trusted_proxies: Vec<IpAddr>,
}

enum DirectMode {
    Redirect,
    Relay,
}

impl Proxy {
    pub fn resolve(&self, path: &str) -> Target {
        mapping::resolve_media(&self.index, &self.mapping, path)
    }

    async fn dispatch(State(proxy): State<Arc<Self>>, request: Request) -> Response {
        proxy.handle(request).await
    }

    async fn handle(&self, request: Request) -> Response {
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

        let policy_path = urlencoding::decode(&path).unwrap_or_else(|_| path.as_str().into());
        let account_playback = PLAYBACKINFO.is_match(&policy_path)
            || STREAM.is_match(&policy_path)
            || DOWNLOAD.is_match(&policy_path)
            || PLAYBACK_SEGMENT.is_match(&policy_path);
        let verified =
            if account_playback || DIRECT.is_match(&policy_path) || RELAY.is_match(&policy_path) {
                match self
                    .playback_access(account_playback, &query, &headers, &agent)
                    .await
                {
                    Ok(user) => user,
                    Err((status, message)) => return error(status, &message),
                }
            } else {
                None
            };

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
            return self
                .playback_info(&parts.method, &item, &query, &headers, body.as_deref())
                .await;
        }
        for (pattern, mode) in [
            (&*DIRECT, DirectMode::Redirect),
            (&*RELAY, DirectMode::Relay),
        ] {
            if let Some(inner) = pattern
                .captures(&path)
                .and_then(|captures| captures.name("path"))
            {
                let decoded =
                    urlencoding::decode(inner.as_str()).unwrap_or_else(|_| inner.as_str().into());
                return self.direct(&headers, &decoded, mode).await;
            }
        }
        if STREAM.is_match(&path) || DOWNLOAD.is_match(&path) {
            let item = STREAM
                .captures(&path)
                .or_else(|| DOWNLOAD.captures(&path))
                .and_then(|c| c.name("item").map(|m| m.as_str().to_string()))
                .unwrap_or_default();
            return self
                .play(&item, &query, &headers, verified, DOWNLOAD.is_match(&path))
                .await;
        }
        let force_buffer = self.rewrite_cors_js && BASEHTML.is_match(&path);
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0);
        let ip = if parts.method == Method::POST && Report::parse(&path).is_some() {
            playback::client_ip(peer, &parts.headers, &self.trusted_proxies)
        } else {
            None
        };
        self.passthrough(
            &parts.method,
            &parts.uri,
            &headers,
            body.as_deref(),
            force_buffer,
            ip,
        )
        .await
    }

    /// Check player preferences before returning playback metadata or any direct URL.
    async fn playback_access(
        &self,
        account_playback: bool,
        query: &HashMap<String, String>,
        headers: &HashMap<String, String>,
        agent: &str,
    ) -> Result<Option<PlaybackUser>, (StatusCode, String)> {
        let Some(library) = &self.login_names else {
            return Ok(None);
        };
        let host = self.server.host.trim_end_matches('/');
        let unavailable = || (StatusCode::SERVICE_UNAVAILABLE, "无法检查播放权限".into());
        if !library
            .agent_rules(host)
            .map_err(|_| unavailable())?
            .permits(agent)
        {
            return Err((StatusCode::FORBIDDEN, "此播放器 UA 未获准播放".into()));
        }
        let now = watch::now_ms();
        if !account_playback
            || !library
                .has_expired_accounts(host, now)
                .map_err(|_| unavailable())?
        {
            return Ok(None);
        }
        // Resolve the identity from the token instead of accepting a user ID supplied by a player.
        let token = api_key_from(query, headers);
        let user = self.playback_user(&token).await.map_err(|err| {
            (
                StatusCode::from_u16(err.status).unwrap_or(StatusCode::BAD_GATEWAY),
                err.message,
            )
        })?;
        if library
            .account_expired(host, &user.id, now)
            .map_err(|_| unavailable())?
        {
            return Err((StatusCode::FORBIDDEN, EXPIRED_MESSAGE.into()));
        }
        Ok(Some(user))
    }

    async fn playback_user(&self, token: &str) -> Result<PlaybackUser, UpstreamError> {
        emby::current_user(
            &self.http,
            self.login_names
                .as_deref()
                .map(|store| store as &dyn PlaybackLogins),
            &self.server.host,
            token,
        )
        .await
    }

    /// PlaybackInfo: ask the server, then point every source back here.
    async fn playback_info(
        &self,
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
        let base = self.base_url(headers);
        item.hash(&mut hasher);
        method.as_str().hash(&mut hasher);
        pairs.hash(&mut hasher);
        token.hash(&mut hasher);
        device.hash(&mut hasher);
        base.hash(&mut hasher);
        body.hash(&mut hasher);
        let key = format!("playback:{}:{:x}", item, hasher.finish());
        if let Some(cached) = self.playback.get(&key) {
            return axum::Json(cached).into_response();
        }

        let payload: Option<Value> = body.and_then(|bytes| serde_json::from_slice(bytes).ok());
        let answer = match emby::playback_info(
            &self.http,
            &self.server.host,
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
        self.playback.put(&key, rewritten.clone());
        axum::Json(rewritten).into_response()
    }

    fn base_url(&self, headers: &HashMap<String, String>) -> String {
        if !self.server.public_address.is_empty() {
            return self.server.public_address.clone();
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
        format!("http://127.0.0.1:{}", self.server.proxy_port)
    }

    /// The play request: a 302 to the edge, or a 404 when nothing maps.
    async fn play(
        &self,
        item: &str,
        query: &HashMap<String, String>,
        headers: &HashMap<String, String>,
        verified: Option<PlaybackUser>,
        download: bool,
    ) -> Response {
        let agent = headers.get("user-agent").cloned().unwrap_or_default();
        let device = device_id_from(query, headers);
        let wanted = query.get("MediaSourceId").cloned().unwrap_or_default();
        let token = api_key_from(query, headers);
        let user = match verified {
            Some(user) => Ok(user),
            None => self.playback_user(&token).await,
        };

        if let Ok(user) = &user
            && !(if download {
                user.can_download
            } else {
                user.can_play
            })
        {
            return error(StatusCode::FORBIDDEN, "当前账号的上游权限禁止此操作");
        }

        // For a verified user, check item access with the same identity and token.
        let (mut authorized_query, mut authorized_headers);
        let (upstream_query, upstream_headers) = if let Ok(user) = &user {
            authorized_query = query.clone();
            authorized_query.retain(|key, _| {
                !matches!(
                    key.to_ascii_lowercase().as_str(),
                    "userid" | "api_key" | "apikey" | "x-emby-token"
                )
            });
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
            authorized_headers.insert("x-emby-token".into(), token.clone());
            (&authorized_query, &authorized_headers)
        } else {
            (query, headers)
        };
        let answer = match emby::playback_info(
            &self.http,
            &self.server.host,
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
        if self.mapping.is_ignored(&path) {
            // The owner said this prefix is not ours to answer: hand it upstream.
            return error(StatusCode::NOT_FOUND, "this path is left to the server");
        }
        let target = self.resolve(&path);
        match target.kind {
            Kind::Http => return redirect_response(&target.value),
            Kind::Local => {
                return error(
                    StatusCode::BAD_GATEWAY,
                    "local paths are served by the proxy",
                );
            }
            Kind::Path | Kind::Pickcode => {}
        }
        let user = match user {
            Ok(user) => user,
            Err(err) => {
                return error(
                    StatusCode::from_u16(err.status).unwrap_or(StatusCode::BAD_GATEWAY),
                    &err.message,
                );
            }
        };
        let resolve = |fresh| self.v115.resolve_for_user(&target, &agent, fresh, &user.id);
        let result = match resolve(false).await {
            Ok(Some(url)) if self.verify && !self.reachable(&url, &agent).await => {
                tracing::info!("the link for {item} did not answer; minting another");
                resolve(true).await
            }
            result => result,
        };
        let url = match result {
            Ok(Some(url)) if url.starts_with("http") => url,
            Ok(Some(_)) => return error(StatusCode::BAD_GATEWAY, "115 gave no URL"),
            Ok(None) => {
                return error(
                    StatusCode::FORBIDDEN,
                    "请先在用户面板「我的」扫码绑定自己的 115 账号",
                );
            }
            Err(err) => {
                tracing::warn!(%item, %err, "playback failed");
                return error(StatusCode::BAD_GATEWAY, &err);
            }
        };
        let token_hash = Sha1::digest(&token);
        let cache_key = format!(
            "{item}:{wanted}:{}:{token_hash:x}:{}",
            user.id, target.value
        );
        tracing::info!("302 for {item}");
        self.redirects.put(&cache_key, &agent, &device, &url);
        redirect_response(&url)
    }

    /// A HEAD to the edge: a link 115 already dropped should not be handed on.
    async fn reachable(&self, url: &str, agent: &str) -> bool {
        match self
            .http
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
        &self,
        headers: &HashMap<String, String>,
        path: &str,
        mode: DirectMode,
    ) -> Response {
        if self.mapping.is_ignored(path) {
            return error(StatusCode::NOT_FOUND, "this path is left to the server");
        }
        let target = self.resolve(path);
        match target.kind {
            Kind::Http if matches!(mode, DirectMode::Relay) => {
                self.relay_bytes(&target.value, headers).await
            }
            Kind::Http => redirect_response(&target.value),
            Kind::Local => local_file(&target.value, headers).await,
            Kind::Path | Kind::Pickcode => error(
                StatusCode::FORBIDDEN,
                "请登录 Emby/Pley 后通过媒体条目播放 115 文件",
            ),
        }
    }

    async fn relay_bytes(&self, url: &str, headers: &HashMap<String, String>) -> Response {
        let mut request = self.http.get(url);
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

    /// Everything else: the same request, upstream, with the body streaming back.
    async fn passthrough(
        &self,
        method: &Method,
        uri: &Uri,
        headers: &HashMap<String, String>,
        body: Option<&[u8]>,
        force_buffer: bool,
        ip: Option<IpAddr>,
    ) -> Response {
        let observed_at = watch::now_ms();
        let mut target = format!("{}{}", self.server.host.trim_end_matches('/'), uri.path());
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
            let location = self.local_redirect(&upstream);
            let mut response = stream_upstream(upstream, false).await;
            if let Some(location) = location {
                response.headers_mut().insert(header::LOCATION, location);
            }
            return response;
        }
        if let Some(library) = &self.login_names
            && *method == Method::POST
            && upstream.status().is_success()
            && let Some(report) = Report::parse(uri.path())
            && let Some(payload) = body.and_then(|body| serde_json::from_slice::<Value>(body).ok())
        {
            let query = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                .into_owned()
                .collect();
            let token = api_key_from(&query, headers);
            let device = device_id_from(&query, headers);
            Observation {
                report,
                payload,
                observed_at,
                ip,
                user_agent: headers
                    .get("user-agent")
                    .map_or_else(String::new, |agent| truncate(agent, 256)),
            }
            .record(
                &self.http,
                library.as_ref(),
                self.server.host.trim_end_matches('/'),
                &token,
                &device,
            )
            .await;
        }
        if let Some(library) = &self.login_names
            && *method == Method::POST
            && urlencoding::decode(uri.path()).is_ok_and(|path| SIGN_IN.is_match(&path))
            && upstream.status().is_success()
            && let Some(body) = body
        {
            let status = upstream.status();
            let headers = upstream.headers().clone();
            let bytes = match upstream.bytes().await {
                Ok(bytes) => bytes,
                Err(_) => return error(StatusCode::BAD_GATEWAY, "无法读取登录响应"),
            };
            if let Some(id) = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|reply| reply["User"]["Id"].as_str().and_then(normalize_user_id))
            {
                match library.account_expired(
                    self.server.host.trim_end_matches('/'),
                    &id,
                    watch::now_ms(),
                ) {
                    Ok(true) => return error(StatusCode::FORBIDDEN, EXPIRED_MESSAGE),
                    Ok(false) => {}
                    Err(_) => {
                        return error(StatusCode::SERVICE_UNAVAILABLE, "无法检查账号到期状态");
                    }
                }
            }
            if let Err(err) =
                emby::remember_playback_login(library.as_ref(), &self.server.host, body, &bytes)
            {
                tracing::warn!(%err, "could not record playback login");
            }
            return upstream_response(status, headers, Body::from(bytes));
        }
        stream_upstream(upstream, force_buffer).await
    }

    fn local_redirect(&self, upstream: &reqwest::Response) -> Option<HeaderValue> {
        let location = upstream.headers().get(header::LOCATION)?.to_str().ok()?;
        let target = upstream.url().join(location).ok()?;
        if target.origin() != upstream.url().origin() {
            return None;
        }
        let base = url::Url::parse(&self.server.host).ok()?;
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
        HeaderValue::from_str(&local).ok()
    }
}

pub fn app(proxy: Arc<Proxy>) -> Router {
    Router::new().fallback(Proxy::dispatch).with_state(proxy)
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
    if let Some(ByteRange { start, end }) = ByteRange::parse(&requested, size) {
        if file.seek(SeekFrom::Start(start)).await.is_err() {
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

struct ByteRange {
    start: u64,
    end: u64,
}

impl ByteRange {
    fn parse(text: &str, size: u64) -> Option<Self> {
        let rest = text.trim().strip_prefix("bytes=")?;
        let first = rest.split(',').next().unwrap_or("");
        let (start, end) = first.split_once('-')?;
        if start.is_empty() {
            let last: u64 = end.trim().parse().unwrap_or(0);
            let from = size.saturating_sub(last);
            return Some(Self {
                start: from,
                end: size.saturating_sub(1),
            });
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
        Some(Self {
            start: from.min(size.saturating_sub(1)),
            end: to,
        })
    }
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

fn upstream_response(status: StatusCode, headers: HeaderMap, body: Body) -> Response {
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
