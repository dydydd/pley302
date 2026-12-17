//! The panel and its JSON API, and the listeners the process owns.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::cache::{PlaybackLeases, Redirects, Ttl};
use crate::config::{Config, EmbyServer, mask_cookie};
use crate::library::Library;
use crate::mapping::{Mapping, StrmIndex};
use crate::proxy::{self, Proxy};
use crate::v115::V115;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const PANEL: &str = include_str!("../assets/panel.html");

struct Listener {
    stop: oneshot::Sender<()>,
    handle: tokio::task::JoinHandle<()>,
    proxy: Arc<Proxy>,
}

pub struct Runtime {
    pub config_path: PathBuf,
    pub config: RwLock<Config>,
    listeners: Mutex<HashMap<u16, Listener>>,
    http: reqwest::Client,
    upstream_http: reqwest::Client,
    started: Instant,
}

#[derive(Debug, Clone)]
pub struct Saved {
    pub ports: Vec<u16>,
    pub removed: Vec<u16>,
    pub admin_port_changed: bool,
}

impl Runtime {
    pub fn new(config_path: PathBuf, config: Config) -> Arc<Self> {
        Arc::new(Self {
            config_path,
            config: RwLock::new(config),
            listeners: Mutex::new(HashMap::new()),
            http: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(15))
                .build()
                .unwrap_or_default(),
            upstream_http: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_default(),
            started: Instant::now(),
        })
    }

    pub fn config(&self) -> Config {
        self.config
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    pub fn proxy_for(&self, port: u16) -> Option<Arc<Proxy>> {
        self.listeners
            .lock()
            .ok()
            .and_then(|listeners| listeners.get(&port).map(|entry| entry.proxy.clone()))
    }

    pub fn ports(&self) -> Vec<u16> {
        let mut ports: Vec<u16> = self
            .listeners
            .lock()
            .map(|listeners| listeners.keys().copied().collect())
            .unwrap_or_default();
        ports.sort_unstable();
        ports
    }

    fn build_proxy(&self, config: &Config, server: &EmbyServer) -> Proxy {
        let shared = config.server.clone();
        let library_path = if shared.file_id_cache_file.is_empty() {
            PathBuf::from("library.sqlite3")
        } else {
            PathBuf::from(&shared.file_id_cache_file)
        };
        let library = match Library::open(&library_path, shared.file_id_ttl) {
            Ok(library) => Arc::new(library),
            Err(err) => {
                tracing::error!("索引库 {}: {err}", library_path.display());
                Arc::new(Library::memory(shared.file_id_ttl).unwrap_or_else(|_| {
                    Library::open(std::path::Path::new(":memory:"), shared.file_id_ttl)
                        .expect("memory")
                }))
            }
        };
        let stats = library.stats();
        tracing::info!(
            "index: {} 目录 / {} 文件 / {} 旧记录",
            stats.directories,
            stats.files,
            stats.legacy
        );
        let mut index = StrmIndex::new(&server.roots());
        index.set_enabled(server.strm_link);
        let count = index.refresh();
        tracing::info!("indexed {count} .strm files for {}", server.name);
        Proxy {
            server: server.clone(),
            mapping: Mapping::new(server),
            index: Mutex::new(index),
            redirects: Redirects::new(
                shared.redirect_cache_ttl,
                shared.url_share_limit,
                shared.max_cache_entries,
            ),
            leases: PlaybackLeases::new(shared.max_cache_entries),
            playback: Ttl::new(shared.mediasources_cache_ttl),
            v115: Arc::new(V115::new(
                &config.p115.cookie,
                &config.p115.user_agent,
                library,
                shared.url_reuse_seconds,
                shared.url_share_limit,
                shared.relist_guard_seconds,
            )),
            http: self.http.clone(),
            upstream_http: self.upstream_http.clone(),
            rewrite_cors_js: shared.rewrite_cors_js,
            prefetch: shared.prefetch,
        }
    }

    async fn start_port(
        self: &Arc<Self>,
        config: &Config,
        server: &EmbyServer,
    ) -> Result<(), String> {
        let proxy = Arc::new(self.build_proxy(config, server));
        let app = proxy::app(proxy.clone());
        let address = format!("{}:{}", config.server.host, server.proxy_port);
        let socket: SocketAddr = address.parse().map_err(|err| format!("{address}: {err}"))?;
        // A save rebuilds the listeners, so the previous one on this port may
        // still be closing: give it a moment rather than losing the port.
        let mut attempt = 0;
        let listener = loop {
            match tokio::net::TcpListener::bind(socket).await {
                Ok(listener) => break listener,
                Err(err) if attempt < 40 => {
                    attempt += 1;
                    if attempt == 40 {
                        return Err(format!("{address}: {err}"));
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                Err(err) => return Err(format!("{address}: {err}")),
            }
        };
        let (stop, stopped) = oneshot::channel();
        let port = server.proxy_port;
        let handle = tokio::spawn(async move {
            let service = app.into_make_service_with_connect_info::<SocketAddr>();
            let served = axum::serve(listener, service)
                .with_graceful_shutdown(async move {
                    let _ = stopped.await;
                })
                .await;
            if let Err(err) = served {
                tracing::error!("listener {port} stopped: {err}");
            }
        });
        self.listeners
            .lock()
            .map_err(|_| "listener table poisoned".to_string())?
            .insert(
                port,
                Listener {
                    stop,
                    handle,
                    proxy,
                },
            );
        tracing::info!("listening for {} on {address}", server.name);
        Ok(())
    }

    async fn stop_all(&self) {
        let taken: Vec<(u16, Listener)> = self
            .listeners
            .lock()
            .map(|mut listeners| listeners.drain().collect())
            .unwrap_or_default();
        for (port, mut listener) in taken {
            let _ = listener.stop.send(());
            // Wait for the socket to close before a new listener wants it.
            if tokio::time::timeout(std::time::Duration::from_secs(5), &mut listener.handle)
                .await
                .is_err()
            {
                listener.handle.abort();
            }
            tracing::info!("stopped listening on {port}");
        }
    }

    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        let config = self.config();
        self.start_with(&config).await
    }

    async fn start_with(self: &Arc<Self>, config: &Config) -> Result<(), String> {
        for server in config.enabled() {
            self.start_port(config, server).await?;
        }
        Ok(())
    }

    pub async fn apply(self: &Arc<Self>, new_config: Config) -> Result<Saved, String> {
        new_config.check()?;
        let before = self.ports();
        let admin_port_before = self.config().server.admin_port;
        self.stop_all().await;
        if let Err(err) = self.start_with(&new_config).await {
            // Nothing is listening now: put the old configuration back so the
            // service keeps answering with what it had.
            tracing::error!("could not apply the new configuration: {err}");
            let previous = self.config();
            let _ = self.start_with(&previous).await;
            return Err(err);
        }
        new_config.save(&self.config_path)?;
        if let Ok(mut guard) = self.config.write() {
            *guard = new_config.clone();
        }
        let after = self.ports();
        let removed: Vec<u16> = before
            .into_iter()
            .filter(|port| !after.contains(port))
            .collect();
        Ok(Saved {
            ports: after,
            removed,
            admin_port_changed: admin_port_before != new_config.server.admin_port,
        })
    }

    /// Ask 115 who the cookie is, in the background.
    pub async fn test_cookie(&self, cookie: &str) -> Value {
        let config = self.config();
        let probe = V115::new(
            cookie,
            &config.p115.user_agent,
            Arc::new(Library::memory(0).expect("memory index")),
            config.server.url_reuse_seconds,
            config.server.url_share_limit,
            config.server.relist_guard_seconds,
        );
        probe.test().await
    }
}

fn authorized(runtime: &Runtime, request: &Request) -> bool {
    let token = runtime.config().server.admin_token;
    if token.is_empty() {
        return true;
    }
    if let Some(header) = request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        && let Some(supplied) = header.strip_prefix("Bearer ")
        && supplied.trim() == token
    {
        return true;
    }
    let query = request.uri().query().unwrap_or_default();
    url::form_urlencoded::parse(query.as_bytes())
        .any(|(key, value)| key == "token" && value == token)
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"detail": "unauthorized"})),
    )
        .into_response()
}

pub fn settings_view(config: &Config) -> Value {
    let servers: Vec<Value> = config
        .emby_servers
        .iter()
        .map(|item| {
            json!({
                "name": item.name,
                "host": item.host,
                "public_address": item.public_address,
                "proxy_port": item.proxy_port,
                "switch": item.switch,
                "filepath_mapping": item.filepath_mapping,
                "local_filepath": item.local_filepath,
                "direct_path": item.direct_path,
                "library_roots": item.library_roots,
                "strm_link": item.strm_link,
            })
        })
        .collect();
    json!({
        "server": {
            "admin_port": config.server.admin_port,
            "admin_token_set": !config.server.admin_token.is_empty(),
            "redirect_cache_ttl": config.server.redirect_cache_ttl,
            "file_id_ttl": config.server.file_id_ttl,
            "relist_guard_seconds": config.server.relist_guard_seconds,
            "file_id_cache_file": config.server.file_id_cache_file,
            "url_reuse_seconds": config.server.url_reuse_seconds,
            "url_share_limit": config.server.url_share_limit,
            "mediasources_cache_ttl": config.server.mediasources_cache_ttl,
            "rewrite_cors_js": config.server.rewrite_cors_js,
            "verify_redirect": config.server.verify_redirect,
            "prefetch": config.server.prefetch,
        },
        "p115": {
            "cookie_set": !config.p115.cookie.is_empty(),
            "cookie_hint": mask_cookie(&config.p115.cookie),
            "user_agent": config.p115.user_agent,
            "api": config.p115.api,
        },
        "emby_servers": servers,
    })
}

/// What the panel sent, folded onto what is running: blank fields keep their
/// value, and a payload without `emby_servers` leaves the servers alone.
pub fn config_from_payload(payload: &Value, current: &Config) -> Result<Config, String> {
    let mut next = current.clone();
    if let Some(server) = payload.get("server").and_then(Value::as_object) {
        let pick_u64 =
            |key: &str, fallback: u64| server.get(key).and_then(Value::as_u64).unwrap_or(fallback);
        next.server.admin_port = server
            .get("admin_port")
            .and_then(Value::as_u64)
            .map(|value| value as u16)
            .unwrap_or(current.server.admin_port);
        if let Some(token) = server.get("admin_token").and_then(Value::as_str)
            && !token.is_empty()
        {
            next.server.admin_token = token.to_string();
        }
        next.server.redirect_cache_ttl =
            pick_u64("redirect_cache_ttl", current.server.redirect_cache_ttl);
        next.server.file_id_ttl = pick_u64("file_id_ttl", current.server.file_id_ttl);
        next.server.relist_guard_seconds =
            pick_u64("relist_guard_seconds", current.server.relist_guard_seconds);
        if let Some(path) = server.get("file_id_cache_file").and_then(Value::as_str) {
            next.server.file_id_cache_file = path.to_string();
        }
        next.server.url_reuse_seconds =
            pick_u64("url_reuse_seconds", current.server.url_reuse_seconds);
        next.server.url_share_limit = server
            .get("url_share_limit")
            .and_then(Value::as_u64)
            .map(|value| value.max(1) as usize)
            .unwrap_or(current.server.url_share_limit);
        next.server.mediasources_cache_ttl = pick_u64(
            "mediasources_cache_ttl",
            current.server.mediasources_cache_ttl,
        );
        for (key, target) in [
            ("rewrite_cors_js", &mut next.server.rewrite_cors_js),
            ("verify_redirect", &mut next.server.verify_redirect),
            ("prefetch", &mut next.server.prefetch),
        ] {
            if let Some(value) = server.get(key).and_then(Value::as_bool) {
                *target = value;
            }
        }
    }
    if let Some(p115) = payload.get("p115").and_then(Value::as_object) {
        if let Some(cookie) = p115.get("cookie").and_then(Value::as_str) {
            let cookie = cookie.trim();
            if !cookie.is_empty() && cookie != "__keep__" {
                next.p115.cookie = cookie.to_string();
            }
        }
        if let Some(agent) = p115.get("user_agent").and_then(Value::as_str)
            && !agent.is_empty()
        {
            next.p115.user_agent = agent.to_string();
        }
        if let Some(api) = p115.get("api").and_then(Value::as_str)
            && !api.is_empty()
        {
            next.p115.api = api.to_string();
        }
    }
    if let Some(servers) = payload.get("emby_servers").and_then(Value::as_array) {
        let mut parsed = Vec::new();
        for entry in servers {
            let text = |key: &str| {
                entry
                    .get(key)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            };
            let name = text("name");
            let host = text("host");
            if host.is_empty() {
                return Err(format!("{name}: 地址不能为空"));
            }
            parsed.push(EmbyServer {
                name: if name.is_empty() { "emby".into() } else { name },
                host: host.trim_end_matches('/').to_string(),
                public_address: text("public_address").trim_end_matches('/').to_string(),
                proxy_port: entry
                    .get("proxy_port")
                    .and_then(Value::as_u64)
                    .unwrap_or(8098) as u16,
                switch: entry.get("switch").and_then(Value::as_bool).unwrap_or(true),
                filepath_mapping: text("filepath_mapping"),
                local_filepath: text("local_filepath"),
                direct_path: text("direct_path"),
                library_roots: text("library_roots"),
                strm_link: entry
                    .get("strm_link")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
            });
        }
        if parsed.is_empty() {
            return Err("至少需要一台 Emby/Pley 服务器".into());
        }
        next.emby_servers = parsed;
    }
    next.check()?;
    Ok(next)
}

pub fn app(runtime: Arc<Runtime>) -> Router {
    Router::new()
        .route("/", get(panel))
        .route("/api/v1/system/app_version", get(version))
        .route("/api/v1/health", get(health))
        .route("/api/v1/settings", get(get_settings).post(put_settings))
        .route("/api/v1/p115/test", post(p115_test))
        .route("/api/v1/reverse/cache/url_cache", get(url_cache))
        .route("/api/v1/reverse/cache/clear_url_cache", post(clear_one))
        .route("/api/v1/reverse/cache/clear_all_url_cache", post(clear_all))
        .route("/api/v1/reverse/cache/clear_index", post(clear_index))
        .with_state(runtime)
}

async fn panel() -> Html<&'static str> {
    Html(PANEL)
}

async fn version() -> Json<Value> {
    Json(json!({"success": true, "data": {"app_version": VERSION}}))
}

async fn health(State(runtime): State<Arc<Runtime>>) -> Json<Value> {
    let config = runtime.config();
    let servers: Vec<Value> = config
        .emby_servers
        .iter()
        .filter(|item| item.switch)
        .map(|item| {
            let redirects = runtime
                .proxy_for(item.proxy_port)
                .map(|proxy| proxy.redirects.snapshot().len())
                .unwrap_or(0);
            let leases = runtime
                .proxy_for(item.proxy_port)
                .map(|proxy| proxy.leases.active_count())
                .unwrap_or(0);
            let index = runtime
                .proxy_for(item.proxy_port)
                .map(|proxy| proxy.v115.stats());
            json!({
                "name": item.name,
                "host": item.host,
                "proxy_port": item.proxy_port,
                "redirects": redirects,
                "leases": leases,
                "directories": index.as_ref().map(|stats| stats.directories).unwrap_or(0),
                "files": index.as_ref().map(|stats| stats.files).unwrap_or(0),
            })
        })
        .collect();
    Json(json!({
        "success": true,
        "data": {
            "version": VERSION,
            "uptime_seconds": runtime.started.elapsed().as_secs(),
            "counters": crate::metrics::snapshot(),
            "servers": servers,
        }
    }))
}

async fn get_settings(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if !authorized(&runtime, &request) {
        return unauthorized();
    }
    Json(json!({"success": true, "data": settings_view(&runtime.config())})).into_response()
}

async fn put_settings(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if !authorized(&runtime, &request) {
        return unauthorized();
    }
    let bytes = match axum::body::to_bytes(request.into_body(), 4 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(err) => return bad(&format!("body: {err}")),
    };
    let payload: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(err) => return bad(&format!("body: {err}")),
    };
    let current = runtime.config();
    let next = match config_from_payload(&payload, &current) {
        Ok(next) => next,
        Err(err) => return bad(&err),
    };
    match runtime.apply(next).await {
        Ok(saved) => Json(json!({
            "success": true,
            "data": {
                "ports": saved.ports,
                "removed": saved.removed,
                "admin_port_changed": saved.admin_port_changed,
            }
        }))
        .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"success": false, "error": err})),
        )
            .into_response(),
    }
}

fn bad(message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"success": false, "error": message})),
    )
        .into_response()
}

async fn p115_test(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if !authorized(&runtime, &request) {
        return unauthorized();
    }
    let bytes = axum::body::to_bytes(request.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let payload: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let asked = payload
        .get("cookie")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let cookie = if asked.is_empty() {
        runtime.config().p115.cookie
    } else {
        asked
    };
    if cookie.is_empty() {
        return Json(json!({"success": true, "data": {"ok": false, "error": "还没有 cookie"}}))
            .into_response();
    }
    Json(json!({"success": true, "data": runtime.test_cookie(&cookie).await})).into_response()
}

async fn url_cache(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if !authorized(&runtime, &request) {
        return unauthorized();
    }
    let config = runtime.config();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let ttl = config.server.redirect_cache_ttl.max(1);
    let mut cache = serde_json::Map::new();
    let mut sequence = 0usize;
    for server in config.emby_servers.iter().filter(|item| item.switch) {
        let Some(proxy) = runtime.proxy_for(server.proxy_port) else {
            continue;
        };
        for entry in proxy.redirects.snapshot() {
            sequence += 1;
            let age = entry.created.elapsed().as_secs();
            let key = format!("{}:{}:{}", entry.device_id, entry.original_url, sequence);
            cache.insert(
                key,
                json!({
                    "original_url": entry.original_url,
                    "redirect_url": entry.url,
                    "user_agent": entry.user_agent,
                    "device_id": entry.device_id,
                    "timestamp": now.saturating_sub(age),
                    "server": server.name,
                    "port": server.proxy_port,
                }),
            );
        }
    }
    Json(json!({"success": true, "data": {"cache": cache, "cache_expire": ttl}})).into_response()
}

async fn clear_one(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if !authorized(&runtime, &request) {
        return unauthorized();
    }
    let bytes = axum::body::to_bytes(request.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let payload: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let key = payload.get("key").and_then(Value::as_str).unwrap_or("");
    let mut removed = false;
    for server in runtime
        .config()
        .emby_servers
        .iter()
        .filter(|item| item.switch)
    {
        if let Some(proxy) = runtime.proxy_for(server.proxy_port) {
            removed |= proxy.redirects.drop_key(key);
        }
    }
    Json(json!({"success": removed, "message": if removed { "已清除" } else { "未找到缓存" }}))
        .into_response()
}

/// Drop what the index knows about the account: the next play lists the folders.
async fn clear_index(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if !authorized(&runtime, &request) {
        return unauthorized();
    }
    for server in runtime
        .config()
        .emby_servers
        .iter()
        .filter(|item| item.switch)
    {
        if let Some(proxy) = runtime.proxy_for(server.proxy_port) {
            proxy.v115.clear_index();
        }
    }
    Json(json!({"success": true, "message": "索引已清空"})).into_response()
}

async fn clear_all(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if !authorized(&runtime, &request) {
        return unauthorized();
    }
    for server in runtime
        .config()
        .emby_servers
        .iter()
        .filter(|item| item.switch)
    {
        if let Some(proxy) = runtime.proxy_for(server.proxy_port) {
            proxy.redirects.clear();
            proxy.leases.clear();
            proxy.playback.clear();
            proxy.v115.clear();
        }
    }
    Json(json!({"success": true, "message": "已清空所有缓存"})).into_response()
}
