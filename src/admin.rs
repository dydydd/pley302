//! The panel and its JSON API, and the listeners the process owns.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use url::Url;

use crate::admin_credentials::password_is_valid;
use crate::cache::{PlaybackLeases, Redirects, Ttl};
use crate::config::{
    Config, MediaServer, MediaServerKind, PlaybackLine, Provider, env_setting, mask_cookie,
    normalize_username,
};
use crate::geoip::GeoIp;
use crate::guangya::{self, DevicePoll, Guangya, GuangyaShared};
use crate::library::Library;
use crate::mapping::{Mapping, StrmIndex};
use crate::media_admin::MediaAdmin;
use crate::moviepilot::MoviePilot;
use crate::portal::{self, ApiError, ApiResult};
use crate::portal_store::WatchDashboard;
use crate::proxy::Proxy;
use crate::resolver::Resolver;
use crate::settings_store;
use crate::tmdb::{Tmdb, TmdbThrottle};
use crate::v115::V115;
use crate::watch_analytics;
use crate::{
    account_management, logs, media_automation, media_requests, metrics, portal_media,
    portal_notices,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const PANEL: &str = include_str!("../assets/panel.html");

struct Listener {
    // Dropping the sender stops accepting connections and lets current responses drain.
    stop: oneshot::Sender<()>,
    proxy: Arc<RwLock<Arc<Proxy>>>,
}

struct ListenerPlan {
    sockets: HashMap<u16, TcpListener>,
    proxies: Vec<Arc<Proxy>>,
}

/// Owns the current configuration, database and running proxy listeners.
pub struct Runtime {
    config: RwLock<Config>,
    setup_code: Option<String>,
    listeners: Mutex<HashMap<u16, Listener>>,
    bind_host: String,
    bound_admin_port: u16,
    startup_log_level: String,
    library: Arc<Library>,
    pub(crate) settings_update: tokio::sync::Mutex<()>,
    pub(crate) media_sync: media_automation::Coordinator,
    pub(crate) http: reqwest::Client,
    tmdb_throttle: TmdbThrottle,
    upstream_http: reqwest::Client,
    pub(crate) sessions: portal::Sessions,
    started: Instant,
}

#[derive(Debug, Clone)]
pub struct Saved {
    pub ports: Vec<u16>,
    pub removed: Vec<u16>,
    pub admin_port_changed: bool,
    pub restart_required: bool,
}

impl Runtime {
    /// Open the persistent runtime and import legacy YAML if the database has no settings.
    pub fn open(database: Option<&Path>, legacy_path: Option<&Path>) -> Result<Arc<Self>, String> {
        let (library, config) = settings_store::open(database, legacy_path)?;
        Self::new(library, config)
    }

    #[cfg(test)]
    pub(crate) fn test_with_config(mut config: Config) -> Result<Arc<Self>, String> {
        config.server.migrate_admin_password()?;
        let library = Library::memory(config.server.file_id_ttl)?;
        library.initialize_settings(&config)?;
        Self::new(library, config)
    }

    fn new(library: Library, config: Config) -> Result<Arc<Self>, String> {
        let setup_code = if config.server.has_admin() {
            None
        } else {
            let mut bytes = [0; 24];
            getrandom::fill(&mut bytes).map_err(|err| format!("无法生成初始化码: {err}"))?;
            Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
        };
        Ok(Arc::new(Self {
            bind_host: config.server.host.clone(),
            bound_admin_port: config.server.admin_port,
            startup_log_level: config.server.log_level.clone(),
            config: RwLock::new(config),
            setup_code,
            listeners: Mutex::new(HashMap::new()),
            library: Arc::new(library),
            settings_update: tokio::sync::Mutex::new(()),
            media_sync: media_automation::Coordinator::default(),
            tmdb_throttle: TmdbThrottle::default(),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_default(),
            upstream_http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_default(),
            started: Instant::now(),
            sessions: portal::Sessions::default(),
        }))
    }

    pub(crate) fn library(&self) -> Arc<Library> {
        self.library.clone()
    }

    /// The code is available to the process operator while setup is pending.
    pub fn setup_code(&self) -> Option<&str> {
        self.setup_code.as_deref().filter(|_| {
            !self
                .config
                .read()
                .expect("settings lock")
                .server
                .has_admin()
        })
    }

    pub(crate) fn geoip(&self) -> Option<Arc<GeoIp>> {
        self.library().geoip()
    }

    pub fn config(&self) -> Config {
        self.config
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    pub fn start_media_automation(self: &Arc<Self>) {
        media_automation::spawn(self);
    }

    /// Refresh the active drive once per interval. Personal accounts are
    /// shared across the media listeners for that drive generation.
    pub fn start_token_refresh(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(600));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let Some(runtime) = weak.upgrade() else {
                    break;
                };
                let drive = runtime
                    .active_proxies()
                    .first()
                    .map(|proxy| proxy.drive.clone());
                if let Some(drive) = drive
                    && let Err(err) = drive.refresh_tokens().await
                {
                    tracing::warn!(%err, "could not refresh drive tokens");
                }
            }
        });
    }

    pub(crate) fn tmdb(&self) -> Tmdb<'_> {
        let token = env_setting("TMDB_TOKEN").unwrap_or_else(|| self.config().tmdb_token);
        Tmdb::new(&self.http, token, &self.tmdb_throttle)
    }

    pub(crate) fn management_key(&self, server: &MediaServer) -> ApiResult<String> {
        match &server.management_api_key {
            Some(key) => Ok(key.trim().into()),
            None => self
                .library()
                .administration_token(server.host.trim_end_matches('/'))
                .map_err(ApiError::storage),
        }
    }

    pub(crate) fn save_management_key(&self, port: u16, key: String) -> ApiResult<()> {
        let mut config = self.config.write().map_err(ApiError::storage)?;
        let mut next = config.clone();
        let server = next
            .emby_servers
            .iter_mut()
            .find(|item| item.proxy_port == port && item.is_enabled())
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "找不到启用中的媒体服务器"))?;
        server.management_api_key = Some(key);
        self.library
            .save_settings(&next)
            .map_err(ApiError::storage)?;
        *config = next;
        Ok(())
    }

    pub fn proxy_for(&self, port: u16) -> Option<Arc<Proxy>> {
        self.listeners.lock().ok().and_then(|listeners| {
            listeners
                .get(&port)?
                .proxy
                .read()
                .ok()
                .map(|proxy| proxy.clone())
        })
    }

    fn active_proxies(&self) -> Vec<Arc<Proxy>> {
        self.listeners
            .lock()
            .map(|listeners| {
                listeners
                    .values()
                    .filter(|listener| !listener.stop.is_closed())
                    .filter_map(|listener| listener.proxy.read().ok().map(|proxy| proxy.clone()))
                    .collect()
            })
            .unwrap_or_default()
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

    fn build_proxy(
        &self,
        config: &Config,
        server: &MediaServer,
        drive: Arc<dyn Resolver>,
        login_library: Option<Arc<Library>>,
    ) -> Proxy {
        let shared = &config.server;
        let mut index = StrmIndex::new(&server.roots());
        index.set_enabled(server.strm_link);
        let count = index.refresh();
        tracing::info!("indexed {count} .strm files for {}", server.name);
        Proxy {
            server: server.clone(),
            mapping: Mapping::new(server),
            index: Arc::new(Mutex::new(index)),
            redirects: Redirects::new(
                shared.redirect_cache_ttl,
                shared.url_share_limit,
                shared.max_cache_entries,
            ),
            leases: PlaybackLeases::new(shared.max_cache_entries),
            playback: Ttl::with_capacity(shared.mediasources_cache_ttl, shared.max_cache_entries),
            login_names: login_library,
            drive,
            http: self.http.clone(),
            upstream_http: self.upstream_http.clone(),
            rewrite_cors_js: shared.rewrite_cors_js,
            trusted_proxies: shared
                .trusted_proxies
                .iter()
                .map(|ip| ip.to_canonical())
                .collect(),
        }
    }

    fn serve_listener(socket: TcpListener, proxy: Arc<Proxy>) -> Listener {
        let (stop, stopped) = oneshot::channel();
        let port = proxy.server.proxy_port;
        let address = socket.local_addr().ok();
        tracing::info!(server = %proxy.server.name, ?address, "proxy listener started");
        let proxy = Arc::new(RwLock::new(proxy));
        let current = proxy.clone();
        let app = Router::new().fallback(move |request: Request| {
            let proxy = current.read().expect("proxy snapshot").clone();
            async move { proxy.handle(request).await }
        });
        tokio::spawn(async move {
            let served = axum::serve(
                socket,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = stopped.await;
            })
            .await;
            match served {
                Ok(()) => tracing::info!(port, "proxy listener stopped"),
                Err(err) => tracing::error!(port, %err, "proxy listener stopped"),
            }
        });
        Listener { stop, proxy }
    }

    fn publish_listeners(listeners: &mut HashMap<u16, Listener>, mut plan: ListenerPlan) {
        let enabled: Vec<_> = plan
            .proxies
            .iter()
            .map(|proxy| proxy.server.proxy_port)
            .collect();
        for proxy in plan.proxies {
            let port = proxy.server.proxy_port;
            if let Some(listener) = listeners.get(&port) {
                *listener.proxy.write().expect("proxy snapshot") = proxy;
            } else {
                let socket = plan.sockets.remove(&port).expect("prepared proxy socket");
                listeners.insert(port, Self::serve_listener(socket, proxy));
            }
        }
        listeners.retain(|port, _| enabled.contains(port));
    }

    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        let _update = self.settings_update.lock().await;
        let config = self.config();
        config.check()?;
        let library = self.library();
        if library.ensure_configured_source(&config)? {
            tracing::info!(provider = %config.provider().as_str(), "drive index reset");
        }
        let geoip = GeoIp::open(&config.server.geoip_database).unwrap_or_else(|err| {
            tracing::warn!(%err, "could not load GeoIP database");
            None
        });
        library.set_geoip(geoip);
        let stats = library.stats();
        tracing::info!(
            directories = stats.directories,
            files = stats.files,
            legacy = stats.legacy,
            "drive index loaded"
        );
        let plan = self.prepare_listeners(&config, &self.ports()).await?;
        Self::publish_listeners(&mut self.listeners.lock().expect("listener table"), plan);
        Ok(())
    }

    async fn prepare_listeners(
        self: &Arc<Self>,
        config: &Config,
        active: &[u16],
    ) -> Result<ListenerPlan, String> {
        let mut sockets = HashMap::new();
        for server in config
            .enabled()
            .filter(|server| !active.contains(&server.proxy_port))
        {
            let port = server.proxy_port;
            // The bind host is shared with the admin listener and applied at startup.
            let socket = TcpListener::bind((self.bind_host.as_str(), port))
                .await
                .map_err(|err| format!("{}:{port}: {err}", self.bind_host))?;
            sockets.insert(port, socket);
        }
        let runtime = self.clone();
        let config = config.clone();
        let proxies = tokio::task::spawn_blocking(move || runtime.build_proxies(&config))
            .await
            .map_err(|err| format!("无法准备媒体代理: {err}"))?;
        Ok(ListenerPlan { sockets, proxies })
    }

    fn build_proxies(&self, config: &Config) -> Vec<Arc<Proxy>> {
        let mut proxies = Vec::new();
        if config.enabled().next().is_none() {
            return proxies;
        }
        let library = self.library();
        let shared = &config.server;
        let source_scope = config.source_index_scope();
        let guangya_source = (config.provider() == Provider::Guangya).then(|| {
            Arc::new(
                Guangya::new(
                    &config.guangya,
                    library.clone(),
                    shared.url_reuse_seconds,
                    shared.url_share_limit,
                    shared.relist_guard_seconds,
                )
                .with_source_scope(&source_scope),
            )
        });
        for server in config.enabled() {
            let (drive, login): (Arc<dyn Resolver>, Option<Arc<Library>>) =
                if config.provider() == Provider::Guangya {
                    let source = guangya_source
                        .as_ref()
                        .expect("the Guangya source exists when the provider is Guangya");
                    let drive = Arc::new(GuangyaShared::new(
                        &config.guangya,
                        source.clone(),
                        library.clone(),
                        server.host.trim_end_matches('/'),
                        shared.url_reuse_seconds,
                        shared.url_share_limit,
                        shared.relist_guard_seconds,
                    ));
                    (drive, Some(library.clone()))
                } else {
                    let p115 = &config.p115;
                    let v115 = V115::new(
                        &p115.cookie,
                        &p115.user_agent,
                        library.clone(),
                        shared.url_reuse_seconds,
                        shared.url_share_limit,
                        shared.relist_guard_seconds,
                    )
                    .with_source_scope(&source_scope)
                    .with_personal_accounts(server.host.trim_end_matches('/'));
                    let login = v115.library().clone();
                    (Arc::new(v115), Some(login))
                };
            proxies.push(Arc::new(self.build_proxy(config, server, drive, login)));
        }
        proxies
    }

    fn same_proxy_settings(previous: &Config, next: &Config) -> bool {
        let options = |config: &Config| {
            let server = &config.server;
            (
                server.redirect_cache_ttl,
                server.url_share_limit,
                server.max_cache_entries,
                server.mediasources_cache_ttl,
                server.url_reuse_seconds,
                server.relist_guard_seconds,
                server.rewrite_cors_js,
                server.verify_redirect,
            )
        };
        previous.enabled().eq(next.enabled())
            && options(previous) == options(next)
            && previous.server.trusted_proxies == next.server.trusted_proxies
            && previous.provider() == next.provider()
            && match next.provider() {
                Provider::P115 => previous.p115 == next.p115,
                Provider::Guangya => previous.guangya == next.guangya,
            }
    }

    fn restart_required(&self, config: &Config) -> bool {
        self.bound_admin_port != config.server.admin_port
            || self.bind_host != config.server.host
            || self.startup_log_level != config.server.log_level
    }

    async fn apply(self: &Arc<Self>, new_config: Config) -> Result<Saved, String> {
        let started = Instant::now();
        let result = self.apply_config(new_config).await;
        metrics::SETTINGS_APPLY.record(started.elapsed(), result.is_err());
        result
    }

    async fn apply_config(self: &Arc<Self>, new_config: Config) -> Result<Saved, String> {
        new_config.check()?;
        if new_config
            .enabled()
            .any(|server| server.proxy_port == self.bound_admin_port)
        {
            return Err("媒体代理不能使用当前管理端口".into());
        }
        let before = self.ports();
        let previous = self.config();
        let geoip = if new_config.server.geoip_database == previous.server.geoip_database {
            self.geoip()
        } else {
            GeoIp::open(&new_config.server.geoip_database)?
        };
        let plan = if Self::same_proxy_settings(&previous, &new_config)
            && before.len() == new_config.enabled().count()
        {
            None
        } else {
            Some(self.prepare_listeners(&new_config, &before).await?)
        };
        let admin_port_changed = previous.server.admin_port != new_config.server.admin_port;
        let restart_required = self.restart_required(&new_config);
        {
            let mut config = self.config.write().map_err(|err| err.to_string())?;
            let mut listeners = self.listeners.lock().map_err(|err| err.to_string())?;
            self.library.save_settings(&new_config)?;
            self.library.set_ttl(new_config.server.file_id_ttl);
            self.library.set_geoip(geoip);
            *config = new_config;
            if let Some(plan) = plan {
                Self::publish_listeners(&mut listeners, plan);
            }
        }
        let ports = self.ports();
        let removed = before
            .into_iter()
            .filter(|port| !ports.contains(port))
            .collect();
        Ok(Saved {
            ports,
            removed,
            admin_port_changed,
            restart_required,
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

fn authorize_request(runtime: &Runtime, request: &Request) -> ApiResult<()> {
    require_local_admin(runtime, request.headers())
}

fn has_admin_token(runtime: &Runtime, headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|header| header.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|token| runtime.config().server.api_token_matches(token.trim()))
}

pub(crate) fn require_local_admin(runtime: &Runtime, headers: &HeaderMap) -> ApiResult<()> {
    if has_admin_token(runtime, headers) {
        return Ok(());
    }
    let (_, access) = portal::session_access(runtime, headers)?;
    if matches!(access, portal::Access::LocalAdmin) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "请使用本地管理员入口管理媒体账号",
        ))
    }
}

pub(crate) async fn require_admin(runtime: &Runtime, headers: &HeaderMap) -> ApiResult<()> {
    if has_admin_token(runtime, headers) {
        return Ok(());
    }
    let (session, access) = portal::session_access(runtime, headers)?;
    match access {
        portal::Access::LocalAdmin => Ok(()),
        portal::Access::MediaAdmin => portal::verify_media_admin(runtime, &session).await,
        portal::Access::User => Err(ApiError::new(StatusCode::FORBIDDEN, "此账号没有管理权限")),
    }
}

async fn watch_stats(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> ApiResult<Json<WatchDashboard>> {
    require_admin(&runtime, &headers).await?;
    runtime
        .library()
        .watch_dashboard(None)
        .map(Json)
        .map_err(ApiError::storage)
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
                "playback_lines": item.playback_lines,
                "legacy_line": item.legacy_public_url().map(|url| url.to_string()),
                "proxy_port": item.proxy_port,
                "switch": item.is_enabled(),
                "kind": item.kind(),
                "filepath_mapping": item.filepath_mapping,
                "local_filepath": item.local_filepath,
                "direct_path": item.direct_path,
                "library_roots": item.library_roots,
                "strm_link": item.strm_link,
                "portal_admins": item.portal_admins,
            })
        })
        .collect();
    json!({
        "server": {
            "host": config.server.host,
            "admin_port": config.server.admin_port,
            "admin_username": config.server.admin_username,
            "admin_token_set": config.server.has_admin(),
            "admin_api_token_set": !config.server.admin_api_token_hash.is_empty(),
            "redirect_cache_ttl": config.server.redirect_cache_ttl,
            "file_id_ttl": config.server.file_id_ttl,
            "relist_guard_seconds": config.server.relist_guard_seconds,
            "file_id_cache_file": config.server.file_id_cache_file,
            "geoip_database": config.server.geoip_database,
            "trusted_proxies": config.server.trusted_proxies,
            "log_level": config.server.log_level,
            "url_reuse_seconds": config.server.url_reuse_seconds,
            "url_share_limit": config.server.url_share_limit,
            "mediasources_cache_ttl": config.server.mediasources_cache_ttl,
            "max_cache_entries": config.server.max_cache_entries,
            "rewrite_cors_js": config.server.rewrite_cors_js,
            "verify_redirect": config.server.verify_redirect,
        },
        "p115": {
            "cookie_set": !config.p115.cookie.is_empty(),
            "cookie_hint": mask_cookie(&config.p115.cookie),
            "user_agent": config.p115.user_agent,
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
        "media_automation": {
            "moviepilot_url": config.media_automation.moviepilot_url,
            "moviepilot_key_set": !config.media_automation.moviepilot_key.trim().is_empty(),
            "auto_repair": false,
        },
        "tmdb_token_set": !config.tmdb_token.trim().is_empty()
            || env_setting("TMDB_TOKEN").is_some(),
    })
}

fn mask_secret(secret: &str) -> String {
    if secret.is_empty() {
        String::new()
    } else {
        format!("已设置（{} 字符）", secret.chars().count())
    }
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
    if let Some(automation) = payload["media_automation"].as_object() {
        let settings = &mut next.media_automation;
        if let Some(url) = automation.get("moviepilot_url").and_then(Value::as_str) {
            let url = url.trim().trim_end_matches('/');
            if url != settings.moviepilot_url.trim().trim_end_matches('/') {
                // Credentials belong to the old MoviePilot destination.
                settings.moviepilot_key.clear();
            }
            settings.moviepilot_url = url.into();
        }
        if let Some(key) = automation
            .get("moviepilot_key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|key| !key.is_empty())
        {
            if key.len() > 4096 || header::HeaderValue::from_str(key).is_err() {
                return Err("MoviePilot API Key 格式无效".into());
            }
            settings.moviepilot_key = key.into();
        }
    }
    if let Some(server) = payload.get("server").and_then(Value::as_object) {
        if let Some(host) = server.get("host").and_then(Value::as_str) {
            next.server.host = host.trim().into();
        }
        if let Some(proxies) = server.get("trusted_proxies") {
            next.server.trusted_proxies = serde_json::from_value(proxies.clone())
                .map_err(|_| "可信前置反代须填写 IP 地址")?;
        }
        if let Some(level) = server.get("log_level").and_then(Value::as_str) {
            if tracing_subscriber::EnvFilter::try_new(level).is_err() || level.trim().is_empty() {
                return Err("终端日志级别无效".into());
            }
            next.server.log_level = level.trim().into();
        }
        if let Some(path) = server.get("geoip_database").and_then(Value::as_str) {
            next.server.geoip_database = path.trim().into();
        }
        let pick_u64 =
            |key: &str, fallback: u64| server.get(key).and_then(Value::as_u64).unwrap_or(fallback);
        if let Some(value) = server.get("admin_port") {
            next.server.admin_port = value
                .as_u64()
                .and_then(|port| u16::try_from(port).ok())
                .filter(|port| *port != 0)
                .ok_or("管理端口须为 1 至 65535 的整数")?;
        }
        if let Some(username) = server.get("admin_username").and_then(Value::as_str) {
            next.server.admin_username = username.trim().to_string();
        }
        if let Some(token) = server.get("admin_token").and_then(Value::as_str)
            && !token.trim().is_empty()
        {
            if !password_is_valid(token) {
                return Err(
                    "管理员密码至少 12 个字符、最多 1024 字节，且首尾不能有空白或包含控制字符"
                        .into(),
                );
            }
            next.server.set_admin_password(token)?;
        }
        next.server.redirect_cache_ttl =
            pick_u64("redirect_cache_ttl", current.server.redirect_cache_ttl);
        next.server.file_id_ttl = pick_u64("file_id_ttl", current.server.file_id_ttl);
        next.server.relist_guard_seconds =
            pick_u64("relist_guard_seconds", current.server.relist_guard_seconds);
        if let Some(path) = server.get("file_id_cache_file").and_then(Value::as_str)
            && path != current.server.file_id_cache_file
        {
            return Err("请通过部署环境的 YINGDU_DATABASE 指定 SQLite 数据库路径".into());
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
        if let Some(value) = server.get("max_cache_entries") {
            next.server.max_cache_entries = value
                .as_u64()
                .and_then(|count| usize::try_from(count).ok())
                .filter(|count| *count != 0)
                .ok_or("直链缓存容量须为正整数")?;
        }
        for (key, target) in [
            ("rewrite_cors_js", &mut next.server.rewrite_cors_js),
            ("verify_redirect", &mut next.server.verify_redirect),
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
    }
    if let Some(provider) = payload.get("provider").and_then(Value::as_str) {
        next.provider = match provider.trim().to_ascii_lowercase().as_str() {
            "115" | "p115" => Provider::P115,
            "guangya" | "gyp" => Provider::Guangya,
            other => return Err(format!("未知的网盘来源 {other:?}")),
        };
    }
    if let Some(guangya) = payload.get("guangya").and_then(Value::as_object) {
        for (key, target) in [
            ("api", &mut next.guangya.api),
            ("account_api", &mut next.guangya.account_api),
        ] {
            if let Some(value) = guangya.get(key).and_then(Value::as_str)
                && !value.trim().is_empty()
            {
                let url = PlaybackLine::url(value.trim())
                    .ok_or("光鸭 API 须为无凭据、查询参数和片段的 HTTP(S) 地址")?;
                *target = url.as_str().trim_end_matches('/').into();
            }
        }
        if next.guangya.api.trim_end_matches('/') != current.guangya.api.trim_end_matches('/')
            || next.guangya.account_api.trim_end_matches('/')
                != current.guangya.account_api.trim_end_matches('/')
        {
            // Existing credentials belong to the old endpoints.
            next.guangya.refresh_token.clear();
            next.guangya.access_token.clear();
        }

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
            let proxy_port = entry.get("proxy_port").map_or(Ok(8098), |value| {
                value
                    .as_u64()
                    .and_then(|port| u16::try_from(port).ok())
                    .filter(|port| *port != 0)
                    .ok_or("反代端口须为 1 至 65535 的整数")
            })?;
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
            let kind = match entry.get("kind") {
                Some(kind) => {
                    serde_json::from_value(kind.clone()).map_err(|_| "无效的媒体服务器类型")?
                }
                None => previous.map_or(MediaServerKind::Emby, MediaServer::kind),
            };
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
                    .filter(|server| server.kind() == kind)
                    .map(|server| server.portal_admins.clone())
                    .unwrap_or_default(),
            };
            let management_api_key = if entry["clear_management_api_key"] == true {
                Some(String::new())
            } else {
                entry["management_api_key"]
                    .as_str()
                    .map(str::trim)
                    .filter(|key| !key.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        previous.and_then(|server| {
                            if server.kind() == kind {
                                server.management_api_key.clone()
                            } else {
                                // Prevent the old host-scoped SQLite key from being used with the new kind.
                                Some(String::new())
                            }
                        })
                    })
            };
            let playback_lines = match entry.get("playback_lines") {
                Some(value) => {
                    serde_json::from_value(value.clone()).map_err(|_| "播放线路格式无效")?
                }
                None => previous.and_then(|server| server.playback_lines.clone()),
            };
            let public_address = entry
                .get("public_address")
                .and_then(Value::as_str)
                .map(|address| address.trim().trim_end_matches('/').to_owned())
                .or_else(|| previous.map(|server| server.public_address.clone()))
                .unwrap_or_default();
            parsed.push(MediaServer {
                name: if name.is_empty() {
                    kind.name().into()
                } else {
                    name
                },
                kind: Some(kind),
                host,
                public_address,
                playback_lines,
                proxy_port,
                switch: kind != MediaServerKind::RetiredPley
                    && entry.get("switch").and_then(Value::as_bool).unwrap_or(true),
                filepath_mapping: text("filepath_mapping"),
                local_filepath: text("local_filepath"),
                direct_path: text("direct_path"),
                library_roots: text("library_roots"),
                strm_link: entry
                    .get("strm_link")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                portal_admins,
                management_api_key,
            });
        }
        next.emby_servers = parsed;
    }
    next.check()?;
    Ok(next)
}

pub fn app(runtime: Arc<Runtime>) -> Router {
    Router::new()
        .route("/admin", get(panel))
        .route("/setup", get(setup_page))
        .route("/api/portal/setup", post(complete_setup))
        .merge(portal::routes())
        .merge(account_management::routes())
        .merge(media_requests::routes())
        .merge(media_automation::routes())
        .merge(watch_analytics::routes())
        .route("/api/v1/watch", get(watch_stats))
        .merge(portal_media::routes())
        .merge(portal_notices::routes())
        .route("/api/v1/logs", get(logs::stream))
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
        .route(
            "/assets/logo.svg",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "image/svg+xml"),
                        (header::CACHE_CONTROL, "no-cache"),
                    ],
                    include_str!("../assets/logo.svg"),
                )
            }),
        )
        .route(
            "/assets/world-regions.json",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "application/json"),
                        (header::CACHE_CONTROL, "public, max-age=86400"),
                    ],
                    include_str!("../assets/world-regions.json"),
                )
            }),
        )
        .route("/api/v1/system/app_version", get(version))
        .route("/api/v1/health", get(health))
        .route("/api/v1/settings", get(get_settings).post(put_settings))
        .route("/api/v1/settings/api-token", post(rotate_api_token))
        .route("/api/v1/network/probe", post(network_probe))
        .route("/api/v1/p115/test", post(p115_test))
        .route("/api/v1/guangya/test", post(guangya_test))
        .route("/api/v1/guangya/qr", post(guangya_qr))
        .route("/api/v1/guangya/qr/poll", get(guangya_qr_poll))
        .route("/api/v1/guangya/sms", post(guangya_sms))
        .route("/api/v1/guangya/sms/login", post(guangya_sms_login))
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
        Err(_) if runtime.setup_code().is_some() => Redirect::to("/setup").into_response(),
        Err(_) => Redirect::to("/admin/login").into_response(),
    };
    ([(header::CACHE_CONTROL, "no-store")], view).into_response()
}

async fn setup_page(State(runtime): State<Arc<Runtime>>) -> Response {
    let view = if runtime.setup_code().is_some() {
        Html(portal::PORTAL).into_response()
    } else {
        Redirect::to("/admin/login").into_response()
    };
    ([(header::CACHE_CONTROL, "no-store")], view).into_response()
}

#[derive(Deserialize)]
struct Setup {
    code: String,
    username: String,
    password: String,
}

async fn complete_setup(
    State(runtime): State<Arc<Runtime>>,
    Json(input): Json<Setup>,
) -> ApiResult<StatusCode> {
    let already_configured = || ApiError::new(StatusCode::CONFLICT, "映渡已初始化，请登录");
    let _update = runtime.settings_update.lock().await;
    let code = runtime.setup_code().ok_or_else(already_configured)?;
    if input.code.trim() != code {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "初始化码无效，请查看本次启动日志",
        ));
    }
    let username = input.username.trim();
    if normalize_username(username).is_none() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "请输入有效的管理员用户名",
        ));
    }
    let password = &input.password;
    if !password_is_valid(password) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "密码至少 12 个字符、最多 1024 字节，且首尾不能有空白或包含控制字符",
        ));
    }
    let mut next = runtime.config();
    next.server.admin_username = username.into();
    let next = tokio::task::spawn_blocking(move || {
        next.server.set_admin_password(&input.password)?;
        Ok::<_, String>(next)
    })
    .await
    .map_err(ApiError::storage)?
    .map_err(ApiError::storage)?;
    let mut config = runtime.config.write().map_err(ApiError::storage)?;
    if !runtime
        .library
        .complete_setup(&next)
        .map_err(ApiError::storage)?
    {
        return Err(already_configured());
    }
    *config = next;
    Ok(StatusCode::NO_CONTENT)
}

async fn version() -> Json<Value> {
    Json(json!({"success": true, "data": {"app_version": VERSION}}))
}

async fn health(State(runtime): State<Arc<Runtime>>, headers: HeaderMap) -> Response {
    let uptime = runtime.started.elapsed().as_secs();
    if require_admin(&runtime, &headers).await.is_err() {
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
    let proxies: HashMap<_, _> = runtime
        .active_proxies()
        .into_iter()
        .map(|proxy| (proxy.server.proxy_port, proxy))
        .collect();
    let index = if let Some(proxy) = proxies.values().next() {
        let drive = proxy.drive.clone();
        tokio::task::spawn_blocking(move || drive.stats())
            .await
            .inspect_err(|err| tracing::warn!(%err, "could not read drive index statistics"))
            .ok()
    } else {
        None
    };
    let servers: Vec<Value> = config
        .enabled()
        .map(|server| {
            let proxy = proxies.get(&server.proxy_port);
            json!({
                "name": server.name,
                "host": server.host,
                "proxy_port": server.proxy_port,
                "listening": proxy.is_some(),
                "redirects": proxy.map_or(0, |proxy| proxy.redirects.active_count()),
                "leases": proxy.map_or(0, |proxy| proxy.leases.active_count()),
                "directories": index.as_ref().map_or(0, |stats| stats.directories),
                "files": index.as_ref().map_or(0, |stats| stats.files),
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
                "counters": metrics::snapshot(),
                "restart_required": runtime.restart_required(&config),
                "servers": servers,
            }
        })),
    )
        .into_response()
}

async fn get_settings(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if let Err(err) = require_admin(&runtime, request.headers()).await {
        return err.into_response();
    }
    let config = runtime.config();
    let mut view = settings_view(&config);
    if let Some(items) = view["emby_servers"].as_array_mut() {
        for (item, server) in items.iter_mut().zip(&config.emby_servers) {
            match runtime.management_key(server) {
                Ok(key) => item["management_key_set"] = json!(!key.is_empty()),
                Err(err) => return err.into_response(),
            }
        }
    }
    Json(json!({"success": true, "data": view})).into_response()
}

async fn rotate_api_token(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let _update = runtime.settings_update.lock().await;
    let (_, access) = portal::session_access(&runtime, &headers)?;
    if !matches!(access, portal::Access::LocalAdmin) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "请通过本地管理员会话生成 API 令牌",
        ));
    }
    let mut config = runtime.config.write().map_err(ApiError::storage)?;
    let mut next = config.clone();
    let token = next.server.rotate_api_token().map_err(ApiError::storage)?;
    runtime
        .library
        .save_settings(&next)
        .map_err(ApiError::storage)?;
    *config = next;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"success": true, "data": {"token": token}})),
    )
        .into_response())
}

async fn put_settings(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if let Err(err) = authorize_request(&runtime, &request) {
        return err.into_response();
    }
    let headers = request.headers().clone();
    let bytes = match axum::body::to_bytes(request.into_body(), 4 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(err) => return bad(&format!("body: {err}")),
    };
    let payload: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(err) => return bad(&format!("body: {err}")),
    };
    let _update = runtime.settings_update.lock().await;
    if let Err(err) = require_local_admin(&runtime, &headers) {
        return err.into_response();
    }
    let current = runtime.config();
    let parse_payload = payload.clone();
    let next =
        match tokio::task::spawn_blocking(move || config_from_payload(&parse_payload, &current))
            .await
        {
            Ok(Ok(next)) => next,
            Ok(Err(err)) => return bad(&err),
            Err(err) => return ApiError::storage(err).into_response(),
        };
    let edited_keys = payload["emby_servers"]
        .as_array()
        .into_iter()
        .flatten()
        .zip(&next.emby_servers)
        .filter(|(entry, _)| {
            entry["clear_management_api_key"] == true
                || entry["management_api_key"]
                    .as_str()
                    .is_some_and(|key| !key.trim().is_empty())
        });
    for (_, server) in edited_keys {
        if let Some(key) = server
            .management_api_key
            .as_deref()
            .filter(|key| !key.is_empty())
            && let Err(err) = MediaAdmin::new(server, key).validate_key().await
        {
            return ApiError::from(err).into_response();
        }
    }
    match runtime.apply(next).await {
        Ok(saved) => {
            runtime.media_sync.wake();
            Json(json!({
                "success": true,
                "data": {
                    "ports": saved.ports,
                    "removed": saved.removed,
                    "admin_port_changed": saved.admin_port_changed,
                    "restart_required": saved.restart_required,
                }
            }))
            .into_response()
        }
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

/// Which upstream group a network diagnostic request should test.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
enum ProbeTarget {
    #[default]
    All,
    Tmdb,
    Emby,
    Moviepilot,
}

#[derive(Default, Deserialize)]
struct ProbeRequest {
    #[serde(default)]
    target: ProbeTarget,
}

/// Outcome of a single upstream connectivity check.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum ProbeStatus {
    Ok,
    Error,
    Unconfigured,
}

/// One upstream probe result returned to the admin console.
#[derive(Debug, Serialize)]
struct ProbeResult {
    id: String,
    kind: &'static str,
    name: String,
    status: ProbeStatus,
    latency_ms: Option<u64>,
    detail: String,
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn short_host(raw: &str) -> String {
    let Ok(parsed) = Url::parse(raw) else {
        return raw.trim().into();
    };
    match (parsed.host_str(), parsed.port()) {
        (Some(host), Some(port)) => format!("{host}:{port}"),
        (Some(host), None) => host.into(),
        _ => raw.trim().into(),
    }
}

async fn probe_tmdb(runtime: &Runtime) -> ProbeResult {
    let tmdb = runtime.tmdb();
    if !tmdb.is_configured() {
        return ProbeResult {
            id: "tmdb".into(),
            kind: "tmdb",
            name: "TMDB".into(),
            status: ProbeStatus::Unconfigured,
            latency_ms: None,
            detail: "未配置 TMDB 密钥".into(),
        };
    }
    let started = Instant::now();
    match tmdb.ping().await {
        Ok(()) => ProbeResult {
            id: "tmdb".into(),
            kind: "tmdb",
            name: "TMDB".into(),
            status: ProbeStatus::Ok,
            latency_ms: Some(elapsed_ms(started)),
            detail: "api.themoviedb.org".into(),
        },
        Err(err) => ProbeResult {
            id: "tmdb".into(),
            kind: "tmdb",
            name: "TMDB".into(),
            status: ProbeStatus::Error,
            latency_ms: Some(elapsed_ms(started)),
            detail: err.message().into(),
        },
    }
}

async fn probe_media_servers(config: &Config) -> Vec<ProbeResult> {
    let enabled: Vec<&MediaServer> = config
        .emby_servers
        .iter()
        .filter(|server| server.is_enabled())
        .collect();
    if enabled.is_empty() {
        return vec![ProbeResult {
            id: "emby".into(),
            kind: "emby",
            name: "媒体服务器".into(),
            status: ProbeStatus::Unconfigured,
            latency_ms: None,
            detail: "未启用媒体服务器".into(),
        }];
    }
    join_all(enabled.into_iter().map(|server| async move {
        let name = if server.name.trim().is_empty() {
            format!("{} :{}", server.kind().name(), server.proxy_port)
        } else {
            server.name.clone()
        };
        let id = format!("emby:{}", server.proxy_port);
        let url = server.upstream_url("/System/Info/Public");
        let started = Instant::now();
        match portal::MEDIA_HTTP
            .get(url)
            .timeout(Duration::from_secs(5))
            .send()
            .await
        {
            Ok(reply) if reply.status().is_success() => ProbeResult {
                id,
                kind: "emby",
                name,
                status: ProbeStatus::Ok,
                latency_ms: Some(elapsed_ms(started)),
                detail: short_host(&server.host),
            },
            Ok(reply) => ProbeResult {
                id,
                kind: "emby",
                name,
                status: ProbeStatus::Error,
                latency_ms: Some(elapsed_ms(started)),
                detail: format!("HTTP {}", reply.status().as_u16()),
            },
            Err(err) => ProbeResult {
                id,
                kind: "emby",
                name,
                status: ProbeStatus::Error,
                latency_ms: Some(elapsed_ms(started)),
                detail: if err.is_timeout() {
                    "连接超时".into()
                } else {
                    "无法连接上游".into()
                },
            },
        }
    }))
    .await
}

async fn probe_moviepilot(config: &Config) -> ProbeResult {
    let Some(client) = MoviePilot::configured(&config.media_automation) else {
        return ProbeResult {
            id: "moviepilot".into(),
            kind: "moviepilot",
            name: "MoviePilot".into(),
            status: ProbeStatus::Unconfigured,
            latency_ms: None,
            detail: "未配置 MoviePilot".into(),
        };
    };
    let started = Instant::now();
    match client.check().await {
        Ok(()) => ProbeResult {
            id: "moviepilot".into(),
            kind: "moviepilot",
            name: "MoviePilot".into(),
            status: ProbeStatus::Ok,
            latency_ms: Some(elapsed_ms(started)),
            detail: short_host(client.origin),
        },
        Err(err) => ProbeResult {
            id: "moviepilot".into(),
            kind: "moviepilot",
            name: "MoviePilot".into(),
            status: ProbeStatus::Error,
            latency_ms: Some(elapsed_ms(started)),
            detail: err.into(),
        },
    }
}

async fn network_probe(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if let Err(err) = authorize_request(&runtime, &request) {
        return err.into_response();
    }
    let bytes = axum::body::to_bytes(request.into_body(), 64 * 1024)
        .await
        .unwrap_or_default();
    let probe: ProbeRequest = serde_json::from_slice(&bytes).unwrap_or_default();
    let config = runtime.config();
    let items = match probe.target {
        ProbeTarget::All => {
            let (tmdb, emby, mp) = tokio::join!(
                probe_tmdb(&runtime),
                probe_media_servers(&config),
                probe_moviepilot(&config),
            );
            let mut items = Vec::with_capacity(emby.len() + 2);
            items.push(tmdb);
            items.extend(emby);
            items.push(mp);
            items
        }
        ProbeTarget::Tmdb => vec![probe_tmdb(&runtime).await],
        ProbeTarget::Emby => probe_media_servers(&config).await,
        ProbeTarget::Moviepilot => vec![probe_moviepilot(&config).await],
    };
    let checked_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "success": true,
            "data": {
                "checked_at": checked_at,
                "items": items,
            }
        })),
    )
        .into_response()
}

async fn p115_test(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if let Err(err) = authorize_request(&runtime, &request) {
        return err.into_response();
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

fn guangya_login_error(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({"success": false, "error": message.into()})),
    )
        .into_response()
}

async fn guangya_login_body(request: Request) -> Value {
    let bytes = axum::body::to_bytes(request.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

async fn guangya_qr(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if let Err(error) = authorize_request(&runtime, &request) {
        return error.into_response();
    }
    let login = match guangya::start_device_login(&runtime.config().guangya).await {
        Ok(login) => login,
        Err(err) => {
            tracing::warn!(%err, "could not start the Guangya device login");
            return guangya_login_error(
                StatusCode::BAD_GATEWAY,
                "暂时无法生成光鸭登录二维码，请稍后重试",
            );
        }
    };
    let image = match guangya::qr_data_url(&login.verification_uri_complete) {
        Ok(image) => image,
        Err(err) => {
            tracing::warn!(%err, "could not render the Guangya login QR code");
            return guangya_login_error(StatusCode::INTERNAL_SERVER_ERROR, err);
        }
    };
    Json(json!({
        "success": true,
        "data": {
            "image": image,
            "device_code": login.device_code,
            "user_code": login.user_code,
            "verification_uri": login.verification_uri,
            "expires_in": login.expires_in,
            "interval": login.interval,
        }
    }))
    .into_response()
}

#[derive(Deserialize)]
struct GuangyaQrPoll {
    device_code: String,
}

async fn guangya_qr_poll(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(input): Query<GuangyaQrPoll>,
) -> Response {
    if let Err(error) = require_local_admin(&runtime, &headers) {
        return error.into_response();
    }
    if input.device_code.trim().is_empty() {
        return guangya_login_error(StatusCode::BAD_REQUEST, "缺少光鸭设备码");
    }
    match guangya::poll_device_login(&runtime.config().guangya, input.device_code.trim()).await {
        Ok(DevicePoll::Pending) => {
            Json(json!({"success": true, "data": {"status": "pending"}})).into_response()
        }
        Ok(DevicePoll::Ready(tokens)) => Json(json!({
            "success": true,
            "data": {
                "status": "ready",
                "access_token": tokens.access,
                "refresh_token": tokens.refresh,
            }
        }))
        .into_response(),
        Err(err) => {
            tracing::warn!(%err, "Guangya device login did not complete");
            Json(json!({
                "success": true,
                "data": {"status": "expired", "message": err}
            }))
            .into_response()
        }
    }
}

async fn guangya_sms(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if let Err(error) = authorize_request(&runtime, &request) {
        return error.into_response();
    }
    let payload = guangya_login_body(request).await;
    let phone = payload
        .get("phone")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let phone = match guangya::normalize_phone(phone) {
        Ok(phone) => phone,
        Err(message) => return guangya_login_error(StatusCode::BAD_REQUEST, message),
    };
    match guangya::send_phone_code(&runtime.config().guangya, &phone).await {
        Ok(challenge) => Json(json!({
            "success": true,
            "data": {
                "verification_id": challenge.verification_id,
                "expires_in": challenge.expires_in,
            }
        }))
        .into_response(),
        Err(err) => {
            tracing::warn!(%err, "could not send the Guangya SMS code");
            guangya_login_error(
                StatusCode::BAD_GATEWAY,
                format!("发送光鸭验证码失败：{err}"),
            )
        }
    }
}

async fn guangya_sms_login(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if let Err(error) = authorize_request(&runtime, &request) {
        return error.into_response();
    }
    let payload = guangya_login_body(request).await;
    let text = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let phone = match guangya::normalize_phone(&text("phone")) {
        Ok(phone) => phone,
        Err(message) => return guangya_login_error(StatusCode::BAD_REQUEST, message),
    };
    let verification_id = text("verification_id");
    let code = text("code");
    if verification_id.is_empty() {
        return guangya_login_error(StatusCode::BAD_REQUEST, "请先获取光鸭验证码");
    }
    if code.is_empty() || code.len() > 12 {
        return guangya_login_error(StatusCode::BAD_REQUEST, "请填写手机收到的验证码");
    }
    match guangya::signin_phone(&runtime.config().guangya, &phone, &verification_id, &code).await {
        Ok(tokens) => Json(json!({
            "success": true,
            "data": {
                "access_token": tokens.access,
                "refresh_token": tokens.refresh,
            }
        }))
        .into_response(),
        Err(err) => {
            tracing::warn!(%err, "Guangya phone login failed");
            guangya_login_error(
                StatusCode::BAD_REQUEST,
                format!("光鸭手机号登录失败：{err}"),
            )
        }
    }
}

async fn url_cache(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if let Err(err) = authorize_request(&runtime, &request) {
        return err.into_response();
    }
    let config = runtime.config();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let ttl = config.server.redirect_cache_ttl.max(1);
    let mut cache = serde_json::Map::new();
    for proxy in runtime.active_proxies() {
        for entry in proxy.redirects.snapshot() {
            let age = entry.created.elapsed().as_secs();
            cache.insert(
                entry.key(),
                json!({
                    "original_url": entry.original_url,
                    "redirect_url": entry.url,
                    "user_agent": entry.user_agent,
                    "device_id": entry.device_id,
                    "timestamp": now.saturating_sub(age),
                    "server": proxy.server.name,
                    "port": proxy.server.proxy_port,
                }),
            );
        }
    }
    (
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(json!({"success": true, "data": {"cache": cache, "cache_expire": ttl}})),
    )
        .into_response()
}

async fn clear_one(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if let Err(err) = authorize_request(&runtime, &request) {
        return err.into_response();
    }
    let bytes = axum::body::to_bytes(request.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let payload: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let key = payload.get("key").and_then(Value::as_str).unwrap_or("");
    let mut removed = false;
    for proxy in runtime.active_proxies() {
        for entry in proxy.redirects.remove_entries(key) {
            proxy.drive.clear_url(&entry.url);
            removed = true;
        }
    }
    Json(json!({"success": removed, "message": if removed { "已清除" } else { "未找到缓存" }}))
        .into_response()
}

/// Drop what the index knows about the account: the next play lists the folders.
async fn clear_index(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if let Err(err) = authorize_request(&runtime, &request) {
        return err.into_response();
    }
    if let Some(proxy) = runtime.active_proxies().first() {
        proxy.drive.clear_index();
    }
    Json(json!({"success": true, "message": "索引已清空"})).into_response()
}

async fn clear_all(State(runtime): State<Arc<Runtime>>, request: Request) -> Response {
    if let Err(err) = authorize_request(&runtime, &request) {
        return err.into_response();
    }
    for proxy in runtime.active_proxies() {
        proxy.redirects.clear();
        proxy.leases.clear();
        proxy.playback.clear();
        proxy.drive.clear();
    }
    Json(json!({"success": true, "message": "已清空所有缓存"})).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    use diesel::connection::SimpleConnection;

    #[tokio::test]
    async fn settings_publish_to_the_same_listener_and_a_failed_bind_keeps_the_snapshot() {
        let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let normal_port = reserved.local_addr().unwrap().port();
        let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let occupied_port = occupied.local_addr().unwrap().port();

        let mut config = Config::default();
        config.server.host = "127.0.0.1".into();
        config.emby_servers.push(MediaServer {
            proxy_port: normal_port,
            ..MediaServer::default()
        });
        let runtime = Runtime::test_with_config(config.clone()).unwrap();
        drop(reserved);
        runtime.start().await.unwrap();
        let listener_slot = runtime.listeners.lock().unwrap()[&normal_port]
            .proxy
            .clone();
        let initial = runtime.proxy_for(normal_port).unwrap();

        config.server.log_level = "debug".into();
        let saved = runtime.apply(config.clone()).await.unwrap();
        assert!(saved.restart_required);
        assert!(Arc::ptr_eq(
            &runtime.proxy_for(normal_port).unwrap(),
            &initial
        ));

        config.emby_servers[0].name = "Updated".into();
        let saved = runtime.apply(config.clone()).await.unwrap();
        assert!(saved.restart_required);
        assert_eq!(saved.ports, [normal_port]);
        let updated = runtime.proxy_for(normal_port).unwrap();
        assert_eq!(updated.server.name, "Updated");
        assert!(Arc::ptr_eq(
            &listener_slot,
            &runtime.listeners.lock().unwrap()[&normal_port].proxy
        ));

        config.emby_servers[0].name = "Unpublished".into();
        config.emby_servers.push(MediaServer {
            proxy_port: occupied_port,
            ..MediaServer::default()
        });
        assert!(runtime.apply(config).await.is_err());
        assert_eq!(runtime.ports(), [normal_port]);
        assert!(Arc::ptr_eq(
            &runtime.proxy_for(normal_port).unwrap(),
            &updated
        ));
        assert_eq!(
            runtime.library().settings().unwrap().unwrap().emby_servers[0].name,
            "Updated"
        );
    }

    #[tokio::test]
    async fn settings_write_failure_closes_prepared_sockets() {
        let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = reserved.local_addr().unwrap().port();
        let mut config = Config::default();
        config.server.host = "127.0.0.1".into();
        let runtime = Runtime::test_with_config(config.clone()).unwrap();
        runtime
            .library()
            .lock()
            .unwrap()
            .batch_execute(
                "CREATE TRIGGER refuse_settings BEFORE UPDATE OF config ON settings
                 BEGIN SELECT RAISE(ABORT, 'fixture write failure'); END;",
            )
            .unwrap();
        config.emby_servers.push(MediaServer {
            proxy_port: port,
            ..MediaServer::default()
        });
        drop(reserved);

        let err = runtime.apply(config).await.unwrap_err();
        assert!(err.contains("fixture write failure"));
        assert!(runtime.ports().is_empty());
        assert!(runtime.config().emby_servers.is_empty());
        TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    }

    #[tokio::test]
    async fn settings_reject_ports_conflicting_with_current_or_planned_admin() {
        let mut current = Config::default();
        current.server.host = "127.0.0.1".into();
        let runtime = Runtime::test_with_config(current.clone()).unwrap();
        let mut changed = current.clone();
        changed.emby_servers.push(MediaServer {
            proxy_port: current.server.admin_port,
            ..MediaServer::default()
        });
        assert!(changed.check().is_err());

        changed.server.admin_port += 1;
        assert!(changed.check().is_ok());
        assert!(runtime.apply(changed).await.is_err());
        assert_eq!(
            runtime.config().server.admin_port,
            current.server.admin_port
        );
        assert!(runtime.ports().is_empty());
    }

    #[test]
    fn server_credentials_are_masked_and_only_reused_for_the_same_upstream() {
        let config = Config {
            emby_servers: vec![MediaServer {
                management_api_key: Some("test-fixture-key".into()),
                ..MediaServer::default()
            }],
            ..Config::default()
        };
        let mut payload = settings_view(&config);
        assert!(!payload.to_string().contains("test-fixture-key"));
        let restored = config_from_payload(&payload, &config).unwrap();
        assert_eq!(
            restored.emby_servers[0].management_api_key.as_deref(),
            Some("test-fixture-key")
        );

        payload["emby_servers"][0]["host"] = json!("http://127.0.0.1:9000");
        let different_host = config_from_payload(&payload, &config).unwrap();
        assert_eq!(different_host.emby_servers[0].management_api_key, None);

        payload["emby_servers"][0]["host"] = json!(config.emby_servers[0].host);
        payload["emby_servers"][0]["kind"] = json!("jellyfin");
        let changed = config_from_payload(&payload, &config).unwrap();
        assert_eq!(
            changed.emby_servers[0].management_api_key.as_deref(),
            Some("")
        );
        payload["emby_servers"][0]["kind"] = json!("emby");
        payload["emby_servers"][0]["clear_management_api_key"] = json!(true);
        let cleared = config_from_payload(&payload, &config).unwrap();
        assert_eq!(
            cleared.emby_servers[0].management_api_key.as_deref(),
            Some("")
        );
    }

    #[test]
    fn the_drive_choice_round_trips_and_hides_its_tokens() {
        let mut config = Config::default();
        config.emby_servers.push(MediaServer::default());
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
    fn probe_request_defaults_to_all_and_short_host_strips_paths() {
        let default_req: ProbeRequest = serde_json::from_str("{}").unwrap();
        assert_eq!(default_req.target, ProbeTarget::All);
        let tmdb_req: ProbeRequest = serde_json::from_str(r#"{"target":"tmdb"}"#).unwrap();
        assert_eq!(tmdb_req.target, ProbeTarget::Tmdb);
        assert_eq!(short_host("http://127.0.0.1:8096/emby"), "127.0.0.1:8096");
        assert_eq!(
            short_host("https://media.example.com/web/index.html"),
            "media.example.com"
        );
    }
}
