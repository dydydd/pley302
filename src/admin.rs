//! The panel and its JSON API, and the listeners the process owns.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::cache::{Redirects, Ttl};
use crate::config::{
    Config, EmbyServer, Provider, User115, mask_cookie, normalize_user_id, normalize_username,
};
use crate::guangya::Guangya;
use crate::library::Library;
use crate::mapping::{Mapping, StrmIndex};
use crate::portal;
use crate::proxy::{self, Proxy};
use crate::rapid115::Rapid115;
use crate::resolver::Resolver;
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
    library: RwLock<Arc<Library>>,
    settings_update: tokio::sync::Mutex<()>,
    pub(crate) http: reqwest::Client,
    upstream_http: reqwest::Client,
    pub(crate) sessions: portal::Sessions,
    started: Instant,
}

#[derive(Debug, Clone)]
pub struct Saved {
    pub ports: Vec<u16>,
    pub removed: Vec<u16>,
    pub admin_port_changed: bool,
}

impl Runtime {
    pub fn new(config_path: PathBuf, config: Config) -> Result<Arc<Self>, String> {
        let library = Self::build_library(&config)?;
        Ok(Arc::new(Self {
            config_path,
            config: RwLock::new(config),
            listeners: Mutex::new(HashMap::new()),
            library: RwLock::new(library),
            settings_update: tokio::sync::Mutex::new(()),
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
            sessions: portal::Sessions::default(),
        }))
    }

    pub(crate) fn library(&self) -> Arc<Library> {
        self.library.read().expect("library handle").clone()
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

    fn build_library(config: &Config) -> Result<Arc<Library>, String> {
        let shared = &config.server;
        let library_path = if shared.file_id_cache_file.is_empty() {
            PathBuf::from("library.sqlite3")
        } else {
            PathBuf::from(&shared.file_id_cache_file)
        };
        let library = Arc::new(Library::open(&library_path, shared.file_id_ttl)?);
        if library.ensure_provider(config.provider().as_str())? {
            tracing::info!(
                "index cleared because the active drive changed to {}",
                config.provider().as_str()
            );
        }
        let stats = library.stats();
        tracing::info!(
            "index: {} 目录 / {} 文件 / {} 旧记录",
            stats.directories,
            stats.files,
            stats.legacy
        );
        Ok(library)
    }

    fn build_proxy(
        &self,
        config: &Config,
        server: &EmbyServer,
        drive: Arc<dyn Resolver>,
        login_library: Option<Arc<Library>>,
    ) -> Proxy {
        let shared = &config.server;
        let private_115 = config.provider() == Provider::P115 && server.uses_user_115();
        let prefetch = shared.prefetch
            && !(config.provider() == Provider::P115 && config.p115.rapid_upload.enabled)
            && !private_115;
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
            playback: Ttl::new(shared.mediasources_cache_ttl),
            login_names: login_library,
            drive,
            provider_115: config.provider() == Provider::P115,
            http: self.http.clone(),
            upstream_http: self.upstream_http.clone(),
            rewrite_cors_js: shared.rewrite_cors_js,
            prefetch,
            verify: shared.verify_redirect,
        }
    }

    async fn start_port(
        self: &Arc<Self>,
        config: &Config,
        server: &EmbyServer,
        drive: Arc<dyn Resolver>,
        login_library: Option<Arc<Library>>,
    ) -> Result<(), String> {
        let proxy = Arc::new(self.build_proxy(config, server, drive, login_library));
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
            let served = axum::serve(listener, app)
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
        self.start_with(&config, self.library()).await
    }

    async fn start_with(
        self: &Arc<Self>,
        config: &Config,
        library: Arc<Library>,
    ) -> Result<(), String> {
        if config.enabled().next().is_none() {
            return Ok(());
        }
        let shared = &config.server;
        if config.provider() == Provider::Guangya {
            let drive: Arc<dyn Resolver> = Arc::new(Guangya::new(
                &config.guangya,
                library,
                shared.url_reuse_seconds,
                shared.url_share_limit,
                shared.relist_guard_seconds,
            ));
            for server in config.enabled() {
                self.start_port(config, server, drive.clone(), None).await?;
            }
        } else {
            let p115 = &config.p115;
            let rapid = p115.rapid_upload_scope()?.map(|scope| {
                Arc::new(Rapid115::new(
                    &p115.rapid_upload.cookie,
                    &p115.rapid_upload.target_cid,
                    scope,
                ))
            });
            for server in config.enabled() {
                let accounts_by_id = server.user_115.iter().flatten().map(|(key, account)| {
                    (normalize_user_id(key).map(|id| format!("id:{id}")), account)
                });
                let accounts_by_name =
                    server
                        .user_115_by_name
                        .iter()
                        .flatten()
                        .map(|(key, account)| {
                            (
                                normalize_username(key).map(|name| format!("name:{name}")),
                                account,
                            )
                        });
                let mut users = HashMap::new();
                for (key, account) in accounts_by_id.chain(accounts_by_name) {
                    let key = key.ok_or("Emby/Pley 用户绑定无效")?;
                    let scope = p115.copy_scope(&account.cookie, &account.target_cid)?;
                    users.insert(
                        key,
                        Arc::new(Rapid115::new(&account.cookie, &account.target_cid, scope)),
                    );
                }
                let v115 = V115::new(
                    &p115.cookie,
                    &p115.user_agent,
                    library.clone(),
                    shared.url_reuse_seconds,
                    shared.url_share_limit,
                    shared.relist_guard_seconds,
                )
                .with_rapid_accounts(rapid.clone(), server.uses_user_115().then_some(users))
                .with_personal_accounts(server.host.trim_end_matches('/'));
                let login = v115.library().clone();
                self.start_port(config, server, Arc::new(v115), Some(login))
                    .await?;
            }
        }
        Ok(())
    }

    pub async fn apply(self: &Arc<Self>, new_config: Config) -> Result<Saved, String> {
        new_config.check()?;
        let before = self.ports();
        let previous = self.config();
        let previous_library = self.library();
        let library = if new_config.server.file_id_cache_file == previous.server.file_id_cache_file
            && new_config.server.file_id_ttl == previous.server.file_id_ttl
        {
            previous_library.clone()
        } else {
            Self::build_library(&new_config)?
        };
        if library.ensure_provider(new_config.provider().as_str())? {
            tracing::info!(
                "index cleared because the active drive changed to {}",
                new_config.provider().as_str()
            );
        }
        self.stop_all().await;
        if let Err(err) = self
            .start_with(&new_config, library.clone())
            .await
            .and_then(|()| new_config.save(&self.config_path))
        {
            tracing::error!("could not apply the new configuration: {err}");
            self.stop_all().await;
            if let Err(err) = library.ensure_provider(previous.provider().as_str()) {
                tracing::error!("could not restore the previous drive index: {err}");
            }
            if let Err(rollback) = self.start_with(&previous, previous_library).await {
                tracing::error!("could not restore the previous configuration: {rollback}");
            }
            return Err(err);
        }
        if let Ok(mut guard) = self.config.write() {
            *self.library.write().expect("library handle") = library;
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
            admin_port_changed: previous.server.admin_port != new_config.server.admin_port,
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

fn authorize_request(runtime: &Runtime, request: &Request) -> portal::ApiResult<()> {
    // Retain token-in-query support for the existing settings and cache API.
    if let Err(error) = require_admin(runtime, request.headers()) {
        let token = runtime.config().server.admin_token;
        let query = request.uri().query().unwrap_or_default();
        if !token.trim().is_empty()
            && url::form_urlencoded::parse(query.as_bytes())
                .any(|(key, value)| key == "token" && value == token)
        {
            return Ok(());
        }
        return Err(error);
    }
    Ok(())
}

pub(crate) fn require_admin(runtime: &Runtime, headers: &HeaderMap) -> portal::ApiResult<()> {
    let token = runtime.config().server.admin_token;
    if !token.trim().is_empty()
        && headers
            .get(header::AUTHORIZATION)
            .and_then(|header| header.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(str::trim)
            == Some(token.as_str())
    {
        return Ok(());
    }
    let (_, access) = portal::session_access(runtime, headers)?;
    if access.is_admin() {
        Ok(())
    } else {
        Err(portal::fail(StatusCode::FORBIDDEN, "此账号没有管理权限"))
    }
}

async fn watch_stats(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> portal::ApiResult<Json<crate::portal_store::WatchDashboard>> {
    require_admin(&runtime, &headers)?;
    runtime
        .library()
        .watch_dashboard(None)
        .map(Json)
        .map_err(portal::storage_error)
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
                "portal_admins": item.portal_admins,
                "user_115": user_accounts_view(item.user_115.as_ref()),
                "user_115_by_name": user_accounts_view(item.user_115_by_name.as_ref()),
            })
        })
        .collect();
    json!({
        "server": {
            "admin_port": config.server.admin_port,
            "admin_username": config.server.admin_username,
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
            "rapid_upload": {
                "enabled": config.p115.rapid_upload.enabled,
                "target_cid": config.p115.rapid_upload.target_cid,
                "cookie_set": !config.p115.rapid_upload.cookie.is_empty(),
                "cookie_hint": mask_cookie(&config.p115.rapid_upload.cookie),
            },
        },
        "provider": config.provider(),
        "guangya": {
            "token_set": config.guangya.configured(),
            "token_hint": mask_secret(&config.guangya.refresh_token),
            "access_token_set": !config.guangya.access_token.is_empty(),
            "access_token_hint": mask_secret(&config.guangya.access_token),
            "client_id": config.guangya.client_id,
            "user_agent": config.guangya.user_agent,
            "api": config.guangya.api,
            "account_api": config.guangya.account_api,
            "timeout": config.guangya.timeout,
        },
        "emby_servers": servers,
        "tmdb_token_set": !config.tmdb_token.trim().is_empty()
            || std::env::var("PLEY302_TMDB_TOKEN").is_ok_and(|value| !value.trim().is_empty()),
    })
}

fn mask_secret(secret: &str) -> String {
    if secret.is_empty() {
        String::new()
    } else {
        format!("已设置（{} 字符）", secret.chars().count())
    }
}

fn user_accounts_view(
    users: Option<&BTreeMap<String, User115>>,
) -> Option<BTreeMap<&String, Value>> {
    users.map(|users| {
        users
            .iter()
            .map(|(key, account)| {
                (
                    key,
                    json!({
                        "name": account.name,
                        "target_cid": account.target_cid,
                        "cookie_set": !account.cookie.is_empty(),
                        "cookie_hint": mask_cookie(&account.cookie),
                    }),
                )
            })
            .collect()
    })
}

fn user_accounts_from_payload(
    value: Option<&Value>,
    previous: Option<&BTreeMap<String, User115>>,
    normalize: fn(&str) -> Option<String>,
    previous_legacy: Option<&BTreeMap<String, User115>>,
) -> Result<Option<BTreeMap<String, User115>>, String> {
    let Some(value) = value else {
        return Ok(previous.cloned());
    };
    if value.is_null() {
        return Ok(None);
    }
    let users = value.as_object().ok_or("115 用户绑定必须是对象")?;
    let previous: HashMap<_, _> = previous
        .into_iter()
        .flatten()
        .filter_map(|(key, account)| normalize(key).map(|key| (key, account)))
        .collect();
    let mut parsed = BTreeMap::new();
    for (key, fields) in users {
        let key = normalize(key).ok_or("Emby/Pley 用户绑定无效")?;
        if !fields.is_object() || parsed.contains_key(&key) {
            return Err(format!("用户 {key} 的 115 配置无效或重复"));
        }
        let migrated = fields["from_legacy_user"]
            .as_str()
            .and_then(normalize_user_id)
            .and_then(|id| {
                previous_legacy?
                    .iter()
                    .find(|(key, _)| normalize_user_id(key).as_deref() == Some(id.as_str()))
                    .map(|(_, account)| account)
            });
        let mut account = previous
            .get(&key)
            .copied()
            .or(migrated)
            .cloned()
            .unwrap_or_default();
        if let Some(name) = fields.get("name").and_then(Value::as_str) {
            account.name = name.trim().to_string();
        }
        if let Some(cid) = fields.get("target_cid").and_then(Value::as_str) {
            account.target_cid = cid.trim().to_string();
        }
        if let Some(cookie) = fields.get("cookie").and_then(Value::as_str) {
            let cookie = cookie.trim();
            if !cookie.is_empty() && cookie != "__keep__" {
                account.cookie = cookie.to_string();
            }
        }
        parsed.insert(key, account);
    }
    Ok(Some(parsed))
}

/// What the panel sent, folded onto what is running: blank fields keep their
/// value, and a payload without `emby_servers` leaves the servers alone.
pub fn config_from_payload(payload: &Value, current: &Config) -> Result<Config, String> {
    let mut next = current.clone();
    if let Some(token) = payload["tmdb_token"]
        .as_str()
        .map(str::trim)
        .filter(|token| !token.is_empty())
    {
        next.tmdb_token = token.to_string();
    }
    if let Some(server) = payload.get("server").and_then(Value::as_object) {
        let pick_u64 =
            |key: &str, fallback: u64| server.get(key).and_then(Value::as_u64).unwrap_or(fallback);
        next.server.admin_port = server
            .get("admin_port")
            .and_then(Value::as_u64)
            .map(|value| value as u16)
            .unwrap_or(current.server.admin_port);
        if let Some(username) = server.get("admin_username").and_then(Value::as_str) {
            next.server.admin_username = username.trim().to_string();
        }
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
        if let Some(rapid) = p115.get("rapid_upload").and_then(Value::as_object) {
            let target = &mut next.p115.rapid_upload;
            if let Some(enabled) = rapid.get("enabled").and_then(Value::as_bool) {
                target.enabled = enabled;
            }
            if let Some(cid) = rapid.get("target_cid").and_then(Value::as_str) {
                target.target_cid = cid.trim().to_string();
            }
            if let Some(cookie) = rapid.get("cookie").and_then(Value::as_str) {
                let cookie = cookie.trim();
                if !cookie.is_empty() && cookie != "__keep__" {
                    target.cookie = cookie.to_string();
                }
            }
        }
    }
    if let Some(provider) = payload.get("provider").and_then(Value::as_str) {
        next.provider = match provider.trim().to_ascii_lowercase().as_str() {
            "115" | "p115" => Provider::P115,
            "guangya" | "gyp" => Provider::Guangya,
            other => return Err(format!("未知的网盘来源 {other:?}")),
        };
    }
    if let Some(guangya) = payload.get("guangya").and_then(Value::as_object) {
        if let Some(token) = guangya.get("refresh_token").and_then(Value::as_str) {
            let token = token.trim();
            if !token.is_empty() && token != "__keep__" {
                next.guangya.refresh_token = token.to_string();
            }
        }
        if let Some(token) = guangya.get("access_token").and_then(Value::as_str) {
            let token = token.trim();
            if token == "__clear__" {
                next.guangya.access_token.clear();
            } else if !token.is_empty() && token != "__keep__" {
                next.guangya.access_token = token.to_string();
            }
        }
        for (key, target) in [
            ("client_id", &mut next.guangya.client_id),
            ("user_agent", &mut next.guangya.user_agent),
            ("api", &mut next.guangya.api),
            ("account_api", &mut next.guangya.account_api),
        ] {
            if let Some(value) = guangya.get(key).and_then(Value::as_str)
                && !value.trim().is_empty()
            {
                *target = value.trim().to_string();
            }
        }
        if let Some(timeout) = guangya.get("timeout").and_then(Value::as_f64) {
            next.guangya.timeout = timeout.max(1.0);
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
            let host = text("host").trim_end_matches('/').to_string();
            if host.is_empty() {
                return Err(format!("{name}: 地址不能为空"));
            }
            let proxy_port = entry
                .get("proxy_port")
                .and_then(Value::as_u64)
                .unwrap_or(8098) as u16;
            let mut matching = current
                .emby_servers
                .iter()
                .filter(|item| item.host.trim_end_matches('/') == host);
            let first = matching.next();
            let previous = first.filter(|_| matching.next().is_none()).or_else(|| {
                current.emby_servers.iter().find(|item| {
                    item.host.trim_end_matches('/') == host && item.proxy_port == proxy_port
                })
            });
            let user_115 = user_accounts_from_payload(
                entry.get("user_115"),
                previous.and_then(|server| server.user_115.as_ref()),
                normalize_user_id,
                None,
            )?;
            let user_115_by_name = user_accounts_from_payload(
                entry.get("user_115_by_name"),
                previous.and_then(|server| server.user_115_by_name.as_ref()),
                normalize_username,
                previous.and_then(|server| server.user_115.as_ref()),
            )?;
            let portal_admins = match entry.get("portal_admins") {
                Some(values) => values
                    .as_array()
                    .ok_or("面板管理员必须为用户名列表")?
                    .iter()
                    .map(|value| {
                        value
                            .as_str()
                            .map(|name| name.trim().to_string())
                            .ok_or("面板管理员用户名必须为文本")
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                None => previous
                    .map(|server| server.portal_admins.clone())
                    .unwrap_or_default(),
            };
            parsed.push(EmbyServer {
                name: if name.is_empty() { "emby".into() } else { name },
                host,
                public_address: text("public_address").trim_end_matches('/').to_string(),
                proxy_port,
                switch: entry.get("switch").and_then(Value::as_bool).unwrap_or(true),
                filepath_mapping: text("filepath_mapping"),
                local_filepath: text("local_filepath"),
                direct_path: text("direct_path"),
                library_roots: text("library_roots"),
                strm_link: entry
                    .get("strm_link")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                portal_admins,
                user_115,
                user_115_by_name,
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
        .route("/admin", get(panel))
        .merge(portal::routes())
        .merge(crate::media_requests::routes())
        .route("/api/v1/watch", get(watch_stats))
        .route("/api/v1/logs", get(crate::logs::stream))
        .route(
            "/assets/app.js",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
                        (header::CACHE_CONTROL, "no-cache"),
                    ],
                    include_str!("../assets/app.js"),
                )
            }),
        )
        .route(
            "/assets/console.css",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "text/css; charset=utf-8"),
                        (header::CACHE_CONTROL, "no-cache"),
                    ],
                    include_str!("../assets/console.css"),
                )
            }),
        )
        .route("/api/v1/system/app_version", get(version))
        .route("/api/v1/health", get(health))
        .route("/api/v1/settings", get(get_settings).post(put_settings))
        .route("/api/v1/p115/test", post(p115_test))
        .route("/api/v1/guangya/test", post(guangya_test))
        .route("/api/v1/reverse/cache/url_cache", get(url_cache))
        .route("/api/v1/reverse/cache/clear_url_cache", post(clear_one))
        .route("/api/v1/reverse/cache/clear_all_url_cache", post(clear_all))
        .route("/api/v1/reverse/cache/clear_index", post(clear_index))
        .with_state(runtime)
}

async fn panel(State(runtime): State<Arc<Runtime>>, headers: HeaderMap) -> Response {
    let view = match portal::session_access(&runtime, &headers) {
        Ok((_, access)) if access.is_admin() => Html(PANEL).into_response(),
        Ok(_) => Redirect::to("/portal").into_response(),
        Err(_) => Redirect::to("/").into_response(),
    };
    ([(header::CACHE_CONTROL, "no-store")], view).into_response()
}

async fn version() -> Json<Value> {
    Json(json!({"success": true, "data": {"app_version": VERSION}}))
}

async fn health(State(runtime): State<Arc<Runtime>>, headers: HeaderMap) -> Response {
    let uptime = runtime.started.elapsed().as_secs();
    if require_admin(&runtime, &headers).is_err() {
        return (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "success": true,
                "data": { "version": VERSION, "uptime_seconds": uptime },
            })),
        )
            .into_response();
    }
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
            let index = runtime
                .proxy_for(item.proxy_port)
                .map(|proxy| proxy.drive.stats());
            json!({
                "name": item.name,
                "host": item.host,
                "proxy_port": item.proxy_port,
                "redirects": redirects,
                "directories": index.as_ref().map(|stats| stats.directories).unwrap_or(0),
                "files": index.as_ref().map(|stats| stats.files).unwrap_or(0),
            })
        })
        .collect();
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "success": true,
            "data": {
                "version": VERSION,
                "uptime_seconds": uptime,
                "counters": crate::metrics::snapshot(),
                "servers": servers,
            }
        })),
    )
        .into_response()
}

async fn get_settings(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if let Err(error) = authorize_request(&runtime, &request) {
        return error.into_response();
    }
    Json(json!({"success": true, "data": settings_view(&runtime.config())})).into_response()
}

async fn put_settings(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if let Err(error) = authorize_request(&runtime, &request) {
        return error.into_response();
    }
    let bytes = match axum::body::to_bytes(request.into_body(), 4 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(err) => return bad(&format!("body: {err}")),
    };
    let payload: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(err) => return bad(&format!("body: {err}")),
    };
    let _update = runtime.settings_update.lock().await;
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
    if let Err(error) = authorize_request(&runtime, &request) {
        return error.into_response();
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
    let cookie =
        if asked.is_empty() {
            let config = runtime.config();
            match payload.get("account").and_then(Value::as_str) {
                Some("secondary") => config.p115.rapid_upload.cookie,
                Some("user") => {
                    let host = payload["host"]
                        .as_str()
                        .map(|host| host.trim_end_matches('/'));
                    let port = payload["proxy_port"].as_u64();
                    let id = payload["user_id"].as_str().and_then(normalize_user_id);
                    let name = payload["username"].as_str().and_then(normalize_username);
                    config
                        .emby_servers
                        .iter()
                        .find(|server| {
                            host == Some(server.host.trim_end_matches('/'))
                                && port == Some(u64::from(server.proxy_port))
                        })
                        .and_then(|server| {
                            if let Some(name) = name.as_deref() {
                                server.user_115_by_name.as_ref()?.iter().find(|(key, _)| {
                                    normalize_username(key).as_deref() == Some(name)
                                })
                            } else {
                                server
                                    .user_115
                                    .as_ref()?
                                    .iter()
                                    .find(|(key, _)| normalize_user_id(key) == id)
                            }
                        })
                        .map(|(_, account)| account.cookie.clone())
                        .unwrap_or_default()
                }
                _ => config.p115.cookie,
            }
        } else {
            asked
        };
    if cookie.is_empty() {
        return Json(json!({"success": true, "data": {"ok": false, "error": "还没有 cookie"}}))
            .into_response();
    }
    Json(json!({"success": true, "data": runtime.test_cookie(&cookie).await})).into_response()
}

async fn guangya_test(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if let Err(error) = authorize_request(&runtime, &request) {
        return error.into_response();
    }
    let bytes = axum::body::to_bytes(request.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let payload: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let mut config = runtime.config().guangya;
    if let Some(token) = payload.get("refresh_token").and_then(Value::as_str) {
        let token = token.trim();
        if !token.is_empty() && token != "__keep__" {
            config.refresh_token = token.to_string();
        }
    }
    if let Some(token) = payload.get("access_token").and_then(Value::as_str) {
        let token = token.trim();
        if !token.is_empty() && token != "__keep__" {
            config.access_token = token.to_string();
        }
    }
    if !config.configured() {
        return Json(json!({
            "success": true,
            "data": {"ok": false, "error": "还没有配置光鸭令牌"}
        }))
        .into_response();
    }
    let probe = Guangya::new(
        &config,
        Arc::new(Library::memory(0).expect("memory index")),
        runtime.config().server.url_reuse_seconds,
        runtime.config().server.url_share_limit,
        runtime.config().server.relist_guard_seconds,
    );
    Json(json!({"success": true, "data": probe.test().await})).into_response()
}

async fn url_cache(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if let Err(error) = authorize_request(&runtime, &request) {
        return error.into_response();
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
    if let Err(error) = authorize_request(&runtime, &request) {
        return error.into_response();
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
    if let Err(error) = authorize_request(&runtime, &request) {
        return error.into_response();
    }
    for server in runtime
        .config()
        .emby_servers
        .iter()
        .filter(|item| item.switch)
    {
        if let Some(proxy) = runtime.proxy_for(server.proxy_port) {
            proxy.drive.clear_index();
        }
    }
    Json(json!({"success": true, "message": "索引已清空"})).into_response()
}

async fn clear_all(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if let Err(error) = authorize_request(&runtime, &request) {
        return error.into_response();
    }
    for server in runtime
        .config()
        .emby_servers
        .iter()
        .filter(|item| item.switch)
    {
        if let Some(proxy) = runtime.proxy_for(server.proxy_port) {
            proxy.redirects.clear();
            proxy.playback.clear();
            proxy.drive.clear();
        }
    }
    Json(json!({"success": true, "message": "已清空所有缓存"})).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_drive_choice_round_trips_and_hides_its_tokens() {
        let mut config = Config::default();
        config.emby_servers.push(EmbyServer::default());
        config.guangya.refresh_token = "refresh-fixture".into();
        let view = settings_view(&config);
        assert_eq!(view["provider"], "115");
        assert_eq!(view["guangya"]["token_set"], true);
        assert!(!view["guangya"].to_string().contains("refresh-fixture"));

        let next = config_from_payload(
            &json!({
                "provider": "guangya",
                "guangya": {"client_id": "client-fixture"}
            }),
            &config,
        )
        .unwrap();
        assert_eq!(next.provider(), Provider::Guangya);
        assert_eq!(next.guangya.client_id, "client-fixture");
        assert_eq!(next.guangya.refresh_token, "refresh-fixture");
    }

    #[test]
    fn per_user_cookie_stays_secret_and_survives_saving_a_masked_view() {
        let mut config = Config::default();
        config.server.admin_token = "admin-fixture".into();
        config.p115.cookie = "UID=1_A1_x; SEID=main-fixture".into();
        config.emby_servers.push(EmbyServer::default());
        let host = config.emby_servers[0].host.clone();
        let configured = config_from_payload(
            &json!({"emby_servers": [{
                "host": host, "proxy_port": 8098, "switch": true,
                "user_115": {
                    "AABBCCDD-EEFF-0011-2233-445566778899": {
                        "cookie": "UID=2_A1_x; SEID=alice-fixture",
                        "target_cid": "42"
                    }
                }
            }]}),
            &config,
        )
        .unwrap();
        let id = "aabbccddeeff00112233445566778899";
        let view = settings_view(&configured);
        assert!(!view.to_string().contains("alice-fixture"));
        assert_eq!(view["emby_servers"][0]["user_115"][id]["cookie_set"], true);
        let saved = config_from_payload(&view, &configured).unwrap();
        assert_eq!(
            saved.emby_servers[0].user_115.as_ref().unwrap()[id].cookie,
            "UID=2_A1_x; SEID=alice-fixture"
        );

        let mut migration = settings_view(&saved);
        migration["emby_servers"][0]["user_115"] = Value::Null;
        migration["emby_servers"][0]["user_115_by_name"] = json!({
            " Alice ": {"from_legacy_user": id, "target_cid": "42"}
        });
        let migrated = config_from_payload(&migration, &saved).unwrap();
        assert!(migrated.emby_servers[0].user_115.is_none());
        let view = settings_view(&migrated);
        assert!(!view.to_string().contains("alice-fixture"));
        let migrated = config_from_payload(&view, &migrated).unwrap();
        assert_eq!(
            migrated.emby_servers[0].user_115_by_name.as_ref().unwrap()["alice"].cookie,
            "UID=2_A1_x; SEID=alice-fixture"
        );

        let mut removed = settings_view(&saved);
        removed["emby_servers"][0]["user_115"] = json!({});
        let removed = config_from_payload(&removed, &saved).unwrap();
        assert_eq!(removed.emby_servers[0].user_115.as_ref().unwrap().len(), 0);
    }
}
