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
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use hyper_util::rt::TokioIo;
use regex::Regex;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio_util::io::ReaderStream;

use crate::account_store::EXPIRED_MESSAGE;
use crate::cache::{Redirects, Ttl};
use crate::config::{
    MediaServer, MediaServerKind, PlaybackLine, normalize_user_id, normalize_username,
};
use crate::library::Library;
use crate::mapping::{self, Kind, Mapping, StrmIndex, Target};
use crate::playback;
use crate::resolver::{Resolver, Viewer};
use crate::upstream::{
    self, PlaybackLogins, PlaybackRequest, PlaybackUser, UpstreamError, api_key_from,
    device_id_from, media_source_path, pick_source,
};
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
    Regex::new(r"(?i)^/(?:emby/)?(?:(?:videos|audio)/[^/]+/(?:hls[^/]*(?:/|$)|universal(?:/|$)|[^/]+\.(?:m3u8|mpd|ts|m4s)$)|livetv/livestreamfiles/)").unwrap()
});
static DIRECT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^/d/(?P<path>.+)$").unwrap());
static RELAY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^/r/(?P<path>.+)$").unwrap());
static BASEHTML: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)basehtmlplayer\.js").unwrap());
static LOGIN_JS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^/(?:emby/)?web/startup/login\.js$").unwrap());
static SIGN_IN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^/(?:emby/)?users/authenticatebyname$").unwrap());

#[derive(Clone, Copy)]
enum BodyPatch {
    Cors,
    Login,
}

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
    pub server: MediaServer,
    pub mapping: Mapping,
    pub index: Mutex<StrmIndex>,
    pub redirects: Redirects,
    pub playback: Ttl<Value>,
    pub login_names: Option<Arc<Library>>,
    pub drive: Arc<dyn Resolver>,
    pub http: reqwest::Client,
    pub upstream_http: reqwest::Client,
    pub rewrite_cors_js: bool,
    pub verify: bool,
    pub trusted_proxies: Vec<IpAddr>,
}

enum DirectMode {
    Redirect,
    Relay,
}

/// The public entry point used for this particular request.
struct Endpoint {
    base: String,
    prefix: String,
}

struct ForwardPath<'a> {
    path: &'a str,
    query: Option<&'a str>,
    prefix: &'a str,
    authority: Option<&'a str>,
    base: &'a str,
}

fn prefixed_path<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(prefix)?;
    if rest.is_empty() {
        Some("/")
    } else {
        rest.starts_with('/').then_some(rest)
    }
}

fn forwarded_value<'a>(headers: &'a HeaderMap, name: &str, trusted: bool) -> Option<&'a str> {
    trusted
        .then(|| headers.get(name))
        .flatten()?
        .to_str()
        .ok()?
        .split(',')
        .next()
        .map(str::trim)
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
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0);
        let trusted = peer.is_some_and(|peer| self.trusted_proxies.contains(&peer.ip()));
        let endpoint = self.endpoint(&parts.uri, &parts.headers, trusted);
        let path = self.server_path(parts.uri.path(), &endpoint.prefix);
        let ip = playback::client_ip(peer, &parts.headers, &self.trusted_proxies);
        let query: HashMap<String, String> = parts
            .uri
            .query()
            .map(|text| {
                url::form_urlencoded::parse(text.as_bytes())
                    .map(|(key, value)| (key.into_owned(), value.into_owned()))
                    .collect()
            })
            .unwrap_or_default();
        let mut headers: HashMap<String, String> = parts
            .headers
            .iter()
            .filter_map(|(name, value)| {
                value
                    .to_str()
                    .ok()
                    .map(|text| (name.as_str().to_string(), text.to_string()))
            })
            .collect();
        if self.server.kind() == MediaServerKind::Jellyfin {
            Self::jellyfin_credentials(&query, &mut headers);
            if !trusted {
                for name in [
                    "forwarded",
                    "x-forwarded-host",
                    "x-forwarded-proto",
                    "x-forwarded-port",
                    "x-forwarded-prefix",
                ] {
                    headers.remove(name);
                }
            }
            headers.remove("x-forwarded-for");
            if let Some(ip) = ip {
                headers.insert("x-forwarded-for".into(), ip.to_string());
            }
            if let Some(host) = headers.get("host").cloned() {
                headers.entry("x-forwarded-host".into()).or_insert(host);
            }
            headers
                .entry("x-forwarded-proto".into())
                .or_insert_with(|| "http".into());
        }
        if upstream::is_retired_token(&self.request_token(&query, &headers)) {
            return error(StatusCode::UNAUTHORIZED, "Pley 线路已停用");
        }
        let agent = headers.get("user-agent").cloned().unwrap_or_default();
        // Logged at debug: the server's own web app polls several times a second.
        tracing::debug!(
            "{} {} ua={:?}",
            parts.method,
            truncate(path, 120),
            truncate(&agent, 40)
        );

        if parts.method == Method::OPTIONS {
            return cors_no_content();
        }

        if parts.method == Method::GET
            && headers
                .get("upgrade")
                .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
            && headers.get("connection").is_some_and(|value| {
                value
                    .split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case("upgrade"))
            })
        {
            return self
                .websocket(Request::from_parts(parts, body), &headers, &endpoint.prefix)
                .await;
        }

        let policy_path = urlencoding::decode(path).unwrap_or_else(|_| path.into());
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

        if let Some(captures) = PLAYBACKINFO.captures(path) {
            let item = captures
                .name("item")
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();
            return self
                .playback_info(
                    &parts.method,
                    &item,
                    &query,
                    &headers,
                    body.as_deref(),
                    &endpoint.base,
                )
                .await;
        }
        for (pattern, mode) in [
            (&*DIRECT, DirectMode::Redirect),
            (&*RELAY, DirectMode::Relay),
        ] {
            if let Some(inner) = pattern
                .captures(path)
                .and_then(|captures| captures.name("path"))
            {
                let decoded =
                    urlencoding::decode(inner.as_str()).unwrap_or_else(|_| inner.as_str().into());
                return self.direct(&headers, &decoded, mode).await;
            }
        }
        let download = DOWNLOAD.is_match(path);
        let jellyfin = self.server.kind() == MediaServerKind::Jellyfin;
        let direct_play = !jellyfin
            || download
            || query.iter().any(|(key, value)| {
                key.eq_ignore_ascii_case("static") && value.eq_ignore_ascii_case("true")
            });
        if direct_play
            && matches!(parts.method, Method::GET | Method::HEAD)
            && let Some(item) = STREAM
                .captures(path)
                .or_else(|| DOWNLOAD.captures(path))
                .and_then(|capture| capture.name("item"))
            && let Some(response) = self
                .play(item.as_str(), &query, &headers, verified, download)
                .await
        {
            return response;
        }
        let patch = if !jellyfin && self.rewrite_cors_js && BASEHTML.is_match(path) {
            Some(BodyPatch::Cors)
        } else if !jellyfin && LOGIN_JS.is_match(path) {
            Some(BodyPatch::Login)
        } else {
            None
        };
        self.passthrough(
            &parts.method,
            ForwardPath {
                path,
                query: parts.uri.query(),
                prefix: &endpoint.prefix,
                authority: parts.uri.authority().map(|value| value.as_str()),
                base: &endpoint.base,
            },
            &headers,
            body.as_deref(),
            patch,
            ip,
        )
        .await
    }

    fn jellyfin_credentials(
        query: &HashMap<String, String>,
        headers: &mut HashMap<String, String>,
    ) {
        // Older clients and browser WebSockets send api_key in the URL. Recent Jellyfin
        // versions can reject query-string and legacy header authentication.
        let authorization = headers.get("authorization").cloned().unwrap_or_default();
        if upstream::authorization_token(&authorization).is_some() {
            return;
        }
        let token = api_key_from(&HashMap::new(), headers);
        let token = if token.is_empty() {
            api_key_from(query, headers)
        } else {
            token
        };
        if token.is_empty()
            || !token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte))
        {
            return;
        }
        let fields = authorization.split_once(' ').filter(|(scheme, _)| {
            scheme.eq_ignore_ascii_case("mediabrowser") || scheme.eq_ignore_ascii_case("emby")
        });
        let value = match fields {
            Some((_, fields)) => format!(r#"MediaBrowser {fields}, Token="{token}""#),
            None => format!(r#"MediaBrowser Token="{token}""#),
        };
        headers.insert("authorization".into(), value);
    }

    fn request_token(
        &self,
        query: &HashMap<String, String>,
        headers: &HashMap<String, String>,
    ) -> String {
        if self.server.kind() == MediaServerKind::Jellyfin
            && let Some(token) = headers
                .get("authorization")
                .and_then(|value| upstream::authorization_token(value))
        {
            return token.to_owned();
        }
        api_key_from(query, headers)
    }

    fn endpoint(&self, uri: &axum::http::Uri, headers: &HeaderMap, trusted: bool) -> Endpoint {
        let jellyfin = self.server.kind() == MediaServerKind::Jellyfin;
        if let Some(url) = self.server.legacy_public_url() {
            return Endpoint {
                base: url.as_str().trim_end_matches('/').to_owned(),
                prefix: if jellyfin {
                    url.path().trim_end_matches('/').to_owned()
                } else {
                    String::new()
                },
            };
        }
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .or_else(|| uri.authority().map(|authority| authority.as_str()));
        let use_forwarded_origin = trusted || (!jellyfin && self.server.playback_lines.is_none());
        let scheme = forwarded_value(headers, "x-forwarded-proto", use_forwarded_origin)
            .filter(|scheme| matches!(*scheme, "http" | "https"))
            .or_else(|| {
                uri.scheme_str()
                    .filter(|scheme| matches!(*scheme, "http" | "https"))
            })
            .unwrap_or("http");
        let origin = |authority: &str| {
            if authority.contains(['/', '\\', '@', '?', '#']) {
                return None;
            }
            PlaybackLine::url(&format!("{scheme}://{authority}"))
        };
        let origin = forwarded_value(headers, "x-forwarded-host", use_forwarded_origin)
            .and_then(origin)
            .or_else(|| host.and_then(origin));
        if let Some(origin) = &origin {
            let hinted_prefix = forwarded_value(headers, "x-forwarded-prefix", trusted)
                .map(|prefix| prefix.trim_end_matches('/'));
            let candidates: Vec<_> = self
                .server
                .published_lines()
                .into_iter()
                .map(|(_, url)| url)
                .filter(|url| url.authority() == origin.authority())
                .collect();
            // Different domains may share a listener. A forwarded prefix also distinguishes
            // paths on the same domain when the front proxy strips the prefix.
            let selected = candidates
                .iter()
                .filter_map(|url| {
                    let prefix = url.path().trim_end_matches('/');
                    let hint_matches = hinted_prefix == Some(prefix);
                    (hint_matches || prefixed_path(uri.path(), prefix).is_some())
                        .then_some(((hint_matches, prefix.len(), url.scheme() == scheme), url))
                })
                .max_by_key(|(priority, _)| *priority)
                .map(|(_, url)| url)
                .or_else(|| (candidates.len() == 1).then(|| &candidates[0]));
            if let Some(url) = selected {
                return Endpoint {
                    base: url.as_str().trim_end_matches('/').to_owned(),
                    prefix: url.path().trim_end_matches('/').to_owned(),
                };
            }
        }
        Endpoint {
            base: origin
                .map(|url| url.origin().ascii_serialization())
                .unwrap_or_else(|| format!("http://127.0.0.1:{}", self.server.proxy_port)),
            prefix: if jellyfin {
                self.server.upstream_base_path()
            } else {
                String::new()
            },
        }
    }

    fn server_path<'a>(&self, path: &'a str, prefix: &str) -> &'a str {
        if !prefix.is_empty()
            && let Some(rest) = prefixed_path(path, prefix)
        {
            return rest;
        }
        if self.server.kind() == MediaServerKind::Jellyfin {
            return prefixed_path(path, &self.server.upstream_base_path()).unwrap_or(path);
        }
        path
    }

    fn forward(
        &self,
        method: Method,
        path: &str,
        query: Option<&str>,
        headers: &HashMap<String, String>,
        authority: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let mut target = self.server.upstream_url(path);
        if let Some(query) = query {
            target.push('?');
            target.push_str(query);
        }
        let mut request = self.upstream_http.request(method, target);
        for (name, value) in headers {
            if name != "content-length"
                && name != "accept-encoding"
                && !HOP_HEADERS.contains(&name.as_str())
            {
                request = request.header(name, value);
            }
        }
        if !headers.contains_key("host")
            && let Some(authority) = authority
        {
            request = request.header("host", authority);
        }
        request
    }

    async fn websocket(
        &self,
        mut request: Request,
        headers: &HashMap<String, String>,
        prefix: &str,
    ) -> Response {
        let path = self.server_path(request.uri().path(), prefix);
        let forward = self
            .forward(
                Method::GET,
                path,
                request.uri().query(),
                headers,
                request.uri().authority().map(|value| value.as_str()),
            )
            .header(header::CONNECTION, "Upgrade")
            .header(header::UPGRADE, "websocket");
        let upstream = match forward.send().await {
            Ok(response) if response.status() == StatusCode::SWITCHING_PROTOCOLS => response,
            Ok(response) => return stream_upstream(response, None).await,
            Err(err) => {
                tracing::debug!(err = %err.without_url(), "WebSocket handshake failed");
                return error(StatusCode::BAD_GATEWAY, "WebSocket 上游连接失败");
            }
        };
        let upgrade = hyper::upgrade::on(&mut request);
        let mut response =
            upstream_response(upstream.status(), upstream.headers().clone(), Body::empty());
        response
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
        response
            .headers_mut()
            .insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        tokio::spawn(async move {
            if let (Ok(client), Ok(mut upstream)) = tokio::join!(upgrade, upstream.upgrade()) {
                let _ =
                    tokio::io::copy_bidirectional(&mut TokioIo::new(client), &mut upstream).await;
            }
        });
        response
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
        let token = self.request_token(query, headers);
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
        upstream::current_user(
            &self.http,
            self.login_names
                .as_deref()
                .map(|store| store as &dyn PlaybackLogins),
            &self.server,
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
        base: &str,
    ) -> Response {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        if self.server.kind() == MediaServerKind::Jellyfin {
            // Preserve the device profile, per-play session ID and upstream transcode decisions.
            let result = PlaybackRequest {
                method,
                item,
                query,
                headers,
                body,
            }
            .send(&self.upstream_http, &self.server)
            .await;
            return match result {
                Ok(answer) => axum::Json(answer).into_response(),
                Err(err) => playback_error(&err),
            };
        }

        let mut hasher = DefaultHasher::new();
        let mut pairs: Vec<(&String, &String)> = query.iter().collect();
        pairs.sort();
        let token = self.request_token(query, headers);
        let device = device_id_from(query, headers);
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

        let body = body.filter(|bytes| serde_json::from_slice::<Value>(bytes).is_ok());
        let upstream_method = if body.is_some() { method } else { &Method::GET };
        let answer = match (PlaybackRequest {
            method: upstream_method,
            item,
            query,
            headers,
            body,
        })
        .send(&self.upstream_http, &self.server)
        .await
        {
            Ok(value) => value,
            Err(err) => {
                tracing::warn!(%item, %err, "PlaybackInfo failed");
                return playback_error(&err);
            }
        };

        let rewritten = upstream::rewrite_playback_info(&answer, item, base, &token, &device);
        self.playback.put(&key, rewritten.clone());
        axum::Json(rewritten).into_response()
    }

    /// Redirect eligible media. Jellyfin also serves files and remuxes upstream.
    async fn play(
        &self,
        item: &str,
        query: &HashMap<String, String>,
        headers: &HashMap<String, String>,
        verified: Option<PlaybackUser>,
        download: bool,
    ) -> Option<Response> {
        let jellyfin = self.server.kind() == MediaServerKind::Jellyfin;
        let agent = headers.get("user-agent").cloned().unwrap_or_default();
        let device = device_id_from(query, headers);
        let wanted = query
            .iter()
            .find_map(|(key, value)| {
                key.eq_ignore_ascii_case("MediaSourceId")
                    .then_some(value.as_str())
            })
            .unwrap_or_default();
        let token = self.request_token(query, headers);
        let user = match verified {
            Some(user) => Ok(user),
            None => self.playback_user(&token).await,
        };
        // Without a token there is nothing to verify; let the upstream answer and
        // report its own status. A present-but-unverified token is a login problem.
        if let Err(err) = &user
            && !token.is_empty()
        {
            return Some(playback_error(err));
        }
        if let Ok(user) = &user
            && !(if download {
                user.can_download
            } else {
                user.can_play
            })
        {
            return Some(error(StatusCode::FORBIDDEN, "当前账号的上游权限禁止此操作"));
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
            if jellyfin {
                authorized_headers.insert(
                    "authorization".into(),
                    format!(r#"MediaBrowser Token="{token}""#),
                );
            } else {
                authorized_headers.insert("x-emby-token".into(), token.clone());
            }
            (&authorized_query, &authorized_headers)
        } else {
            (query, headers)
        };
        let answer = match (PlaybackRequest {
            method: &Method::GET,
            item,
            query: upstream_query,
            headers: upstream_headers,
            body: None,
        })
        .send(&self.upstream_http, &self.server)
        .await
        {
            Ok(value) => value,
            Err(err) => {
                tracing::warn!(%item, %err, "could not ask for PlaybackInfo");
                return Some(playback_error(&err));
            }
        };
        let Some(source) = pick_source(&answer, wanted) else {
            // No media source means this item is not backed by a mapped file
            // (live TV, remote streams, plugin sources...). Let the upstream
            // answer the original request instead of failing here.
            return None;
        };
        let path = media_source_path(&source);
        let target = if jellyfin {
            if path.is_empty()
                || source["RequiresOpening"] == true
                || source["RequiredHttpHeaders"]
                    .as_object()
                    .is_some_and(|headers| !headers.is_empty())
            {
                return None;
            }
            mapping::resolve_configured_media(&self.index, &self.mapping, &path)?
        } else {
            if path.is_empty() {
                return Some(error(StatusCode::NOT_FOUND, "the source has no path"));
            }
            if self.mapping.is_ignored(&path) {
                return Some(error(
                    StatusCode::NOT_FOUND,
                    "this path is left to the server",
                ));
            }
            self.resolve(&path)
        };
        if jellyfin && let Ok(user) = &user {
            // Handing out a CDN URL bypasses Jellyfin's stream endpoint, so verify item access here.
            let path = self.server.upstream_url(&format!("/Items/{item}"));
            let check = upstream::with_token(self.http.get(path), self.server.kind(), &token)
                .query(&[("userId", &user.id)])
                .timeout(Duration::from_secs(8))
                .send()
                .await;
            match check {
                Ok(response) if response.status().is_success() => {}
                Ok(response) => {
                    let status = response.status();
                    return Some(error(
                        if status.is_client_error() {
                            status
                        } else {
                            StatusCode::BAD_GATEWAY
                        },
                        "无法访问该媒体条目",
                    ));
                }
                Err(_) => return Some(error(StatusCode::BAD_GATEWAY, "无法核验媒体条目权限")),
            }
        }
        match target.kind {
            Kind::Http => return Some(redirect_response(&target.value)),
            Kind::Local if jellyfin => return Some(local_file(&target.value, headers).await),
            Kind::Local => {
                return Some(error(
                    StatusCode::BAD_GATEWAY,
                    "local paths are served by the proxy",
                ));
            }
            Kind::Path | Kind::Pickcode => {}
        }
        let user = match user {
            Ok(user) => user,
            Err(err) => return Some(playback_error(&err)),
        };
        let viewer_name = user.username.as_deref().and_then(normalize_username);
        let session = upstream::playback_session(query, &token, &device, &agent);
        let viewer = Viewer {
            id: &user.id,
            name: viewer_name.as_deref(),
            session: &session,
        };
        let resolve = |fresh| self.drive.resolve_for_user(&target, &agent, fresh, viewer);
        let result = match resolve(false).await {
            Ok(Some(url)) if self.verify && !self.reachable(&url, &agent).await => {
                tracing::info!("the link for {item} did not answer; minting another");
                resolve(true).await
            }
            result => result,
        };
        let url = match result {
            Ok(Some(url)) if url.starts_with("http") => url,
            Ok(Some(_)) => return Some(error(StatusCode::BAD_GATEWAY, "115 gave no URL")),
            Ok(None) => {
                return Some(error(
                    StatusCode::FORBIDDEN,
                    "请先在用户面板「我的」绑定自己的网盘播放账号",
                ));
            }
            Err(err) => {
                tracing::warn!(%item, %err, "playback failed");
                return Some(error(StatusCode::BAD_GATEWAY, &err));
            }
        };
        let token_hash = Sha1::digest(&token);
        let cache_key = format!(
            "{item}:{wanted}:{}:{token_hash:x}:{}",
            user.id, target.value
        );
        tracing::info!("302 for {item}");
        self.redirects.put(&cache_key, &agent, &device, &url);
        Some(redirect_response(&url))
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
                "请使用媒体账号登录后通过媒体条目播放 115 文件",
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
            Ok(upstream) => stream_upstream(upstream, None).await,
            Err(err) => error(StatusCode::BAD_GATEWAY, &format!("relay failed: {err}")),
        }
    }

    /// Everything else: the same request, upstream, with the body streaming back.
    async fn passthrough(
        &self,
        method: &Method,
        ForwardPath {
            path,
            query: raw_query,
            prefix,
            authority,
            base,
        }: ForwardPath<'_>,
        headers: &HashMap<String, String>,
        body: Option<&[u8]>,
        patch: Option<BodyPatch>,
        ip: Option<IpAddr>,
    ) -> Response {
        let observed_at = watch::now_ms();
        if *method == Method::POST && SIGN_IN.is_match(path) {
            let content_type = headers
                .get("content-type")
                .map_or("", |value| value.as_str());
            let fields = body
                .and_then(|body| serde_json::from_slice::<Value>(body).ok())
                .and_then(|value| {
                    value
                        .as_object()
                        .map(|object| object.keys().cloned().collect::<Vec<_>>())
                });
            tracing::debug!(%content_type, ?fields, "login request");
        }
        let mut request = self.forward(method.clone(), path, raw_query, headers, authority);
        if let Some(bytes) = body {
            request = request.body(bytes.to_vec());
        }
        let upstream = match request.send().await {
            Ok(response) => response,
            Err(err) => {
                return error(
                    StatusCode::BAD_GATEWAY,
                    &format!("upstream: {}", err.without_url()),
                );
            }
        };
        let upstream_status = upstream.status();
        if (upstream_status.is_client_error() || upstream_status.is_server_error())
            && (path.starts_with("/emby/") || path.starts_with("/Users/"))
        {
            tracing::warn!(status = %upstream_status, %path, "upstream answered with an error");
        }
        if *method == Method::GET && upstream_status.is_success() && is_system_info(path) {
            let mut headers = upstream.headers().clone();
            let bytes = match upstream.bytes().await {
                Ok(bytes) => bytes,
                Err(err) => {
                    return error(
                        StatusCode::BAD_GATEWAY,
                        &format!("upstream body: {}", err.without_url()),
                    );
                }
            };
            if let Ok(mut value) = serde_json::from_slice::<Value>(&bytes) {
                rewrite_public_info(&mut value, base);
                headers.remove(header::CONTENT_LENGTH);
                headers.remove(header::CONTENT_ENCODING);
                let body = serde_json::to_vec(&value).unwrap_or(bytes.to_vec());
                return upstream_response(upstream_status, headers, Body::from(body));
            }
            return upstream_response(upstream_status, headers, Body::from(bytes));
        }
        if upstream.status().is_redirection() {
            // The browser needs the new document URL to resolve relative assets.
            let location = self.local_redirect(&upstream, prefix);
            let mut response = stream_upstream(upstream, None).await;
            if let Some(location) = location {
                response.headers_mut().insert(header::LOCATION, location);
            }
            return response;
        }
        if let Some(library) = &self.login_names
            && *method == Method::POST
            && upstream.status().is_success()
            && let Some(report) = Report::parse(path)
            && let Some(payload) = body.and_then(|body| serde_json::from_slice::<Value>(body).ok())
        {
            let query = url::form_urlencoded::parse(raw_query.unwrap_or_default().as_bytes())
                .into_owned()
                .collect();
            let token = self.request_token(&query, headers);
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
            .record(&self.http, library.as_ref(), &self.server, &token, &device)
            .await;
        }
        if *method == Method::POST
            && urlencoding::decode(path).is_ok_and(|path| SIGN_IN.is_match(&path))
            && upstream.status().is_success()
        {
            let status = upstream.status();
            let headers = upstream.headers().clone();
            let bytes = match tokio::time::timeout(Duration::from_secs(10), upstream.bytes()).await
            {
                Ok(Ok(bytes)) => bytes,
                Ok(Err(_)) => return error(StatusCode::BAD_GATEWAY, "无法读取登录响应"),
                Err(_) => {
                    tracing::warn!("reading the login reply timed out");
                    return error(StatusCode::GATEWAY_TIMEOUT, "读取登录响应超时");
                }
            };
            match serde_json::from_slice::<Value>(&bytes) {
                Ok(reply) => {
                    let token = reply["AccessToken"].as_str().unwrap_or_default();
                    if upstream::is_retired_token(token) {
                        return error(
                            StatusCode::BAD_GATEWAY,
                            "Pley 线路已停用，请联系管理员替换上游",
                        );
                    }
                    if let Some(library) = &self.login_names
                        && let Some(id) = reply["User"]["Id"].as_str().and_then(normalize_user_id)
                    {
                        let host = self.server.host.trim_end_matches('/');
                        match library.account_expired(host, &id, watch::now_ms()) {
                            Ok(true) => return error(StatusCode::FORBIDDEN, EXPIRED_MESSAGE),
                            Ok(false) => {}
                            Err(_) => {
                                return error(
                                    StatusCode::SERVICE_UNAVAILABLE,
                                    "无法检查账号到期状态",
                                );
                            }
                        }
                        if self.server.kind() == MediaServerKind::Emby
                            && !token.is_empty()
                            && let Err(err) = upstream::remember_playback_login(
                                library.as_ref(),
                                host,
                                token,
                                &id,
                            )
                        {
                            tracing::warn!(%err, "could not record playback login");
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(len = bytes.len(), %err, "login reply was not JSON");
                }
            }
            return upstream_response(status, headers, Body::from(bytes));
        }
        stream_upstream(upstream, patch).await
    }

    fn local_redirect(
        &self,
        upstream: &reqwest::Response,
        public_prefix: &str,
    ) -> Option<HeaderValue> {
        let location = upstream.headers().get(header::LOCATION)?.to_str().ok()?;
        let target = upstream.url().join(location).ok()?;
        if target.origin() != upstream.url().origin() {
            return None;
        }
        let base = url::Url::parse(&self.server.host).ok()?;
        let prefix = base.path().trim_end_matches('/');
        let path = prefixed_path(target.path(), prefix)?;
        if path.starts_with("//") {
            return None;
        }
        let mut local = format!("{public_prefix}{path}");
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

fn playback_error(err: &UpstreamError) -> Response {
    error(
        StatusCode::from_u16(err.status).unwrap_or(StatusCode::BAD_GATEWAY),
        &err.message,
    )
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

async fn stream_upstream(upstream: reqwest::Response, patch: Option<BodyPatch>) -> Response {
    let status = upstream.status();
    let headers = upstream.headers().clone();
    let mut response = if let Some(patch) = patch {
        let bytes = upstream.bytes().await.unwrap_or_default();
        let patched = match patch {
            BodyPatch::Cors => patch_cors(&bytes),
            BodyPatch::Login => patch_login(&bytes),
        };
        Response::new(Body::from(patched))
    } else {
        Response::new(Body::from_stream(upstream.bytes_stream()))
    };
    *response.status_mut() = status;
    let head = response.headers_mut();
    for (name, value) in headers.iter() {
        let lowered = name.as_str();
        if HOP_HEADERS.contains(&lowered) || (patch.is_some() && lowered == "content-length") {
            continue;
        }
        head.append(name.clone(), value.clone());
    }
    response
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

fn is_system_info(path: &str) -> bool {
    path.eq_ignore_ascii_case("/System/Info")
        || path.eq_ignore_ascii_case("/System/Info/Public")
        || path.eq_ignore_ascii_case("/emby/System/Info")
        || path.eq_ignore_ascii_case("/emby/System/Info/Public")
}

/// Emby advertises its container and WAN addresses here. A client that follows
/// them leaves the proxy and usually cannot reach the upstream again.
fn rewrite_public_info(value: &mut Value, base: &str) {
    let Some(map) = value.as_object_mut() else {
        return;
    };
    if !map.contains_key("LocalAddress")
        && !map.contains_key("LocalAddresses")
        && !map.contains_key("WanAddress")
    {
        return;
    }
    map.insert("LocalAddress".into(), json!(base));
    map.insert("LocalAddresses".into(), json!([base]));
    map.insert("WanAddress".into(), json!(base));
    map.insert("RemoteAddresses".into(), json!([base]));
    if let Ok(url) = url::Url::parse(base)
        && let Some(port) = url.port_or_known_default()
    {
        map.insert("HttpServerPortNumber".into(), json!(port));
        map.insert("WebSocketPortNumber".into(), json!(port));
    }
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

/// Emby's login list asks for `Limit=0` while gathering the first page, which
/// drops the manual-login entry. Keep that entry so a hidden public user can
/// still be signed in from the web page.
fn patch_login(bytes: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(bytes).into_owned();
    let text = text.replace(
        "result.Items.length<query.Limit&&addItems(result.Items,serverId)",
        "addItems(result.Items,serverId)",
    );
    format!(
        r#"{text}
;(function () {{
    if (location.hash.indexOf("/startup/login.html") >= 0) {{
        location.replace(location.href.replace("/startup/login.html", "/startup/manuallogin.html"));
    }}
}})();"#
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_info_addresses_follow_the_proxy_entry() {
        assert!(is_system_info("/System/Info"));
        assert!(is_system_info("/emby/System/Info/Public"));
        assert!(!is_system_info("/System/Info/Public/extra"));

        let mut value = json!({
            "LocalAddress": "http://172.17.0.2:8096",
            "LocalAddresses": ["http://172.17.0.2:8096"],
            "WanAddress": "http://95.169.16.219:8096",
            "RemoteAddresses": ["http://95.169.16.219:8096"],
            "HttpServerPortNumber": 8096,
            "WebSocketPortNumber": 8096,
            "ServerName": "iStoreOS"
        });
        rewrite_public_info(&mut value, "http://192.168.77.101:8097");
        assert_eq!(value["LocalAddress"], "http://192.168.77.101:8097");
        assert_eq!(
            value["LocalAddresses"],
            json!(["http://192.168.77.101:8097"])
        );
        assert_eq!(value["WanAddress"], "http://192.168.77.101:8097");
        assert_eq!(
            value["RemoteAddresses"],
            json!(["http://192.168.77.101:8097"])
        );
        assert_eq!(value["HttpServerPortNumber"], 8097);
        assert_eq!(value["WebSocketPortNumber"], 8097);
    }

    #[test]
    fn the_login_script_keeps_its_manual_entry() {
        assert!(LOGIN_JS.is_match("/web/startup/login.js"));
        assert!(LOGIN_JS.is_match("/emby/web/startup/login.js"));
        assert!(!LOGIN_JS.is_match("/web/startup/login.css"));

        let script = br#"result.Items.length<query.Limit&&addItems(result.Items,serverId)"#;
        let patched = String::from_utf8(patch_login(script)).unwrap();
        assert!(patched.starts_with("addItems(result.Items,serverId)"));
        assert!(patched.contains("manuallogin.html"));
    }
}
