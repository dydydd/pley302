use std::collections::HashMap;
use std::fmt::Display;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use crate::account_store::EXPIRED_MESSAGE;
use crate::admin::Runtime;
use crate::admin_credentials::verify_password;
use crate::config::{
    Config, MediaServer, MediaServerKind, Provider, normalize_user_id, normalize_username,
};

use crate::portal_store::WatchDashboard;
use crate::tmdb::TmdbError;
use crate::upstream;
use crate::watch;

mod folders;
mod guangya;

pub(crate) const PORTAL: &str = include_str!("../assets/portal.html");
const SESSION_COOKIE: &str = "pley302_session";
const SESSION_AGE: Duration = Duration::from_secs(12 * 60 * 60);
pub(crate) static MEDIA_HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("login HTTP client")
});
/// An HTTP error with a public message suitable for portal clients.
#[derive(Debug)]
pub(crate) struct ApiError {
    pub(crate) status: StatusCode,
    message: &'static str,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, message: &'static str) -> Self {
        Self { status, message }
    }

    pub(crate) fn storage(_: impl Display) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "无法保存或读取面板数据")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({"error": self.message}))).into_response()
    }
}

impl From<TmdbError> for ApiError {
    fn from(err: TmdbError) -> Self {
        let (status, message) = match err {
            TmdbError::NotConfigured => (
                StatusCode::SERVICE_UNAVAILABLE,
                "管理员还未配置 TMDB API Key 或读取令牌",
            ),
            TmdbError::Unavailable => (StatusCode::BAD_GATEWAY, "TMDB 暂时不可用，请稍后重试"),
            TmdbError::NotFound => (StatusCode::NOT_FOUND, "TMDB 中找不到该条目"),
            TmdbError::InvalidCredential => {
                (StatusCode::BAD_GATEWAY, "TMDB API Key 或读取令牌无效")
            }
            TmdbError::RateLimited(_) => {
                (StatusCode::TOO_MANY_REQUESTS, "TMDB 请求太频繁，请稍后重试")
            }
        };
        Self::new(status, message)
    }
}

pub(crate) type ApiResult<T> = Result<T, ApiError>;

#[derive(Clone)]
pub(crate) struct Session {
    pub server: String,
    pub server_kind: MediaServerKind,
    pub id: String,
    pub username: String,
    principal: Principal,
    server_name: String,
    expires: Instant,
    binding: Arc<tokio::sync::Mutex<Option<folders::Binding>>>,
    guangya: Arc<tokio::sync::Mutex<Option<guangya::Binding>>>,
}

#[derive(Clone)]
enum Principal {
    Local(Arc<str>),
    Media {
        port: u16,
        authenticated_name: Option<String>,
        token: Arc<str>,
    },
}

impl Session {
    pub(crate) fn media_token(&self) -> &str {
        match &self.principal {
            Principal::Media { token, .. } => token,
            Principal::Local(_) => "",
        }
    }

    fn media_server<'a>(&self, config: &'a Config) -> Option<&'a MediaServer> {
        let Principal::Media { port, .. } = &self.principal else {
            return None;
        };
        config.enabled().find(|server| {
            server.host.trim_end_matches('/') == self.server
                && server.proxy_port == *port
                && server.kind() == self.server_kind
        })
    }
}

pub(crate) enum Access {
    LocalAdmin,
    MediaAdmin,
    User,
}

impl Access {
    pub(crate) fn is_admin(&self) -> bool {
        matches!(self, Self::LocalAdmin | Self::MediaAdmin)
    }

    fn has_media(&self) -> bool {
        !matches!(self, Self::LocalAdmin)
    }
}

#[derive(Default)]
pub(crate) struct Sessions(Mutex<HashMap<String, Session>>);

fn random_key() -> ApiResult<String> {
    let mut random = [0u8; 32];
    getrandom::fill(&mut random)
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "无法创建会话状态"))?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn session_key(headers: &HeaderMap) -> Option<&str> {
    if headers
        .get("sec-fetch-site")
        .is_some_and(|site| site != "same-origin" && site != "none")
    {
        return None;
    }
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|part| {
            let (name, token) = part.trim().split_once('=')?;
            (name == SESSION_COOKIE
                && token.len() == 64
                && token.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then_some(token)
        })
}

pub(crate) fn session_access(
    runtime: &Runtime,
    headers: &HeaderMap,
) -> ApiResult<(Session, Access)> {
    let login = || ApiError::new(StatusCode::UNAUTHORIZED, "请先登录");
    let key = session_key(headers).ok_or_else(login)?;
    let session = {
        let sessions = runtime.sessions.0.lock().map_err(ApiError::storage)?;
        sessions
            .get(key)
            .filter(|session| session.expires > Instant::now())
            .cloned()
            .ok_or_else(login)?
    };
    let config = runtime.config();
    let access = match &session.principal {
        Principal::Local(hash)
            if hash.as_ref() == config.server.admin_password_hash
                && session.username == config.server.admin_username =>
        {
            Access::LocalAdmin
        }
        Principal::Local(_) => return Err(login()),
        Principal::Media {
            authenticated_name, ..
        } => {
            let server = session.media_server(&config).ok_or_else(login)?;
            if runtime
                .library()
                .account_expired(&session.server, &session.id, watch::now_ms())
                .map_err(ApiError::storage)?
            {
                return Err(ApiError::new(StatusCode::UNAUTHORIZED, EXPIRED_MESSAGE));
            }
            if authenticated_name.as_deref().is_some_and(|name| {
                server
                    .portal_admins
                    .iter()
                    .any(|admin| admin.trim() == name)
            }) {
                Access::MediaAdmin
            } else {
                Access::User
            }
        }
    };
    Ok((session, access))
}

pub(crate) async fn verify_media_admin(runtime: &Runtime, session: &Session) -> ApiResult<()> {
    let denied = || ApiError::new(StatusCode::UNAUTHORIZED, "媒体账号登录状态已失效");
    let config = runtime.config();
    let server = session.media_server(&config).ok_or_else(denied)?;
    let Principal::Media {
        authenticated_name,
        token,
        ..
    } = &session.principal
    else {
        return Err(denied());
    };
    let user = upstream::current_user(&MEDIA_HTTP, Some(runtime.library().as_ref()), server, token)
        .await
        .map_err(|err| {
            if err.status == 401 || err.status == 403 {
                denied()
            } else {
                ApiError::new(StatusCode::BAD_GATEWAY, "无法核验媒体账号，请稍后再试")
            }
        })?;
    if user.id == session.id
        && user.username.is_some()
        && user.username == authenticated_name.as_deref().and_then(normalize_username)
    {
        Ok(())
    } else {
        Err(denied())
    }
}

pub(crate) fn require_session(runtime: &Runtime, headers: &HeaderMap) -> ApiResult<Session> {
    let (session, access) = session_access(runtime, headers)?;
    if access.has_media() {
        Ok(session)
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "此功能需要使用媒体账号登录",
        ))
    }
}

fn set_cookie(response: &mut Response, headers: &HeaderMap, token: &str, age: u64) {
    let secure = if headers
        .get("x-forwarded-proto")
        .is_some_and(|value| value == "https")
    {
        "; Secure"
    } else {
        ""
    };
    let cookie = format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={age}{secure}"
    );
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
}

pub(crate) fn routes() -> Router<Arc<Runtime>> {
    Router::new()
        .route("/", get(login_page))
        .route("/portal", get(login_page))
        .route("/admin/login", get(login_page))
        .route("/api/portal/servers", get(servers))
        .route("/api/portal/login", post(login))
        .route("/api/portal/logout", post(logout))
        .route("/api/portal/me", get(me))
        .route("/api/portal/watch", get(watch))
        .merge(folders::routes())
        .merge(guangya::routes())
}

async fn login_page(
    State(runtime): State<Arc<Runtime>>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let view = if runtime.setup_code().is_some()
        && (uri.path() == "/admin/login" || runtime.config().enabled().next().is_none())
    {
        Redirect::to("/setup").into_response()
    } else {
        Html(PORTAL).into_response()
    };
    ([(header::CACHE_CONTROL, "no-store")], view).into_response()
}

async fn servers(State(runtime): State<Arc<Runtime>>) -> Json<Value> {
    let config = runtime.config();
    let servers: Vec<_> = config
        .enabled()
        .map(
            |server| json!({"name": server.name, "port": server.proxy_port, "kind": server.kind()}),
        )
        .collect();
    Json(json!({"servers": servers, "local_login": config.server.has_admin()}))
}

#[derive(Deserialize)]
struct Login {
    server: u16,
    username: String,
    password: String,
}

async fn login(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(input): Json<Login>,
) -> ApiResult<Response> {
    let config = runtime.config();
    let username = normalize_username(&input.username)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "请填写登录用户名"))?;
    if input.password.len() > 1024 {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "密码长度超出范围"));
    }
    let session = if input.server == 0 {
        let hash = config.server.admin_password_hash;
        if normalize_username(&config.server.admin_username).as_deref() != Some(username.as_str())
            || !verify_password(hash.clone(), input.password)
                .await
                .map_err(|_| {
                    ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "登录请求繁忙，请稍后再试")
                })?
        {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "登录失败，请检查用户名和密码",
            ));
        }
        Session {
            server: String::new(),
            server_kind: MediaServerKind::Emby,
            id: String::new(),
            username: config.server.admin_username,
            principal: Principal::Local(hash.into()),
            server_name: "本地账号".into(),
            expires: Instant::now() + SESSION_AGE,
            binding: Default::default(),
            guangya: Default::default(),
        }
    } else {
        let server = config
            .enabled()
            .find(|server| server.proxy_port == input.server)
            .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "请选择已启用的服务器"))?;
        authenticate_media(&runtime, server, input, username).await?
    };
    let key = random_key()?;
    let mut sessions = runtime.sessions.0.lock().map_err(ApiError::storage)?;
    sessions.retain(|_, session| session.expires > Instant::now());
    if let Some(old) = session_key(&headers) {
        sessions.remove(old);
    }
    if sessions.len() >= 4096 {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "当前登录会话过多，请稍后再试",
        ));
    }
    sessions.insert(key.clone(), session);
    let mut response = Json(json!({"ok": true})).into_response();
    set_cookie(&mut response, &headers, &key, SESSION_AGE.as_secs());
    Ok(response)
}

async fn authenticate_media(
    runtime: &Runtime,
    server: &MediaServer,
    input: Login,
    username: String,
) -> ApiResult<Session> {
    let host = server.host.trim_end_matches('/');
    let device = Sha1::digest(format!("{host}\n{username}"));
    let (header, scheme) = if server.kind() == MediaServerKind::Jellyfin {
        ("Authorization", "MediaBrowser")
    } else {
        ("X-Emby-Authorization", "Emby")
    };
    let authorization = format!(
        r#"{scheme} Client="Yingdu", Device="Portal", DeviceId="yingdu-{device:x}", Version="{}""#,
        env!("CARGO_PKG_VERSION"),
    );
    let reply = MEDIA_HTTP
        .post(format!("{host}/Users/AuthenticateByName"))
        .header(header, authorization)
        .json(&json!({"Username": input.username.trim(), "Pw": input.password}))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|_| ApiError::new(StatusCode::BAD_GATEWAY, "暂时无法连接媒体服务器"))?;
    if !reply.status().is_success() {
        return Err(match reply.status().as_u16() {
            401 | 403 => ApiError::new(
                StatusCode::UNAUTHORIZED,
                "登录失败，请检查用户名、密码和账号登录设置",
            ),
            429 => ApiError::new(StatusCode::TOO_MANY_REQUESTS, "登录尝试过多，请稍后再试"),
            _ => ApiError::new(StatusCode::BAD_GATEWAY, "媒体服务器无法完成登录"),
        });
    }
    let account: Value = reply
        .json()
        .await
        .map_err(|_| ApiError::new(StatusCode::BAD_GATEWAY, "媒体服务器返回的登录结果无效"))?;
    let token = account["AccessToken"]
        .as_str()
        .filter(|token| !token.is_empty())
        .ok_or_else(|| ApiError::new(StatusCode::BAD_GATEWAY, "媒体服务器未返回登录令牌"))?;
    let id = account["User"]["Id"]
        .as_str()
        .and_then(normalize_user_id)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_GATEWAY, "媒体服务器未返回用户身份"))?;
    if account["User"]["Policy"]["IsDisabled"] == true {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "此账号已被停用"));
    }
    if runtime
        .library()
        .account_expired(host, &id, watch::now_ms())
        .map_err(ApiError::storage)?
    {
        return Err(ApiError::new(StatusCode::FORBIDDEN, EXPIRED_MESSAGE));
    }
    if upstream::is_retired_token(token) {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "该上游是已停用的 Pley，请联系管理员替换线路",
        ));
    }
    let authenticated_name = account["User"]["Name"]
        .as_str()
        .filter(|name| normalize_username(name).is_some())
        .map(|name| name.trim().to_string());
    upstream::remember_playback_login(runtime.library().as_ref(), host, token, &id)
        .map_err(ApiError::storage)?;
    Ok(Session {
        server: host.into(),
        server_kind: server.kind(),
        id,
        username,
        principal: Principal::Media {
            port: input.server,
            authenticated_name,
            token: token.into(),
        },
        server_name: server.name.clone(),
        expires: Instant::now() + SESSION_AGE,
        binding: Default::default(),
        guangya: Default::default(),
    })
}

async fn logout(State(runtime): State<Arc<Runtime>>, headers: HeaderMap) -> Response {
    if let Some(key) = session_key(&headers)
        && let Ok(mut sessions) = runtime.sessions.0.lock()
    {
        sessions.remove(key);
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    set_cookie(&mut response, &headers, "", 0);
    response
}

async fn me(State(runtime): State<Arc<Runtime>>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let (user, access) = session_access(&runtime, &headers)?;
    if matches!(access, Access::MediaAdmin) {
        verify_media_admin(&runtime, &user).await?;
    }
    let provider = runtime.config().provider();
    let profile = if access.has_media() {
        match provider {
            Provider::Guangya => guangya::profile(&runtime, &user)?,
            Provider::P115 => folders::profile(&runtime, &user)?,
        }
    } else {
        None
    };
    Ok(Json(json!({
        "username": user.username, "server": user.server_name,
        "role": if access.is_admin() { "admin" } else { "user" },
        "media": access.has_media(),
        "provider": provider,
        "account": profile,
    })))
}

async fn watch(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> ApiResult<Json<WatchDashboard>> {
    let user = require_session(&runtime, &headers)?;
    runtime
        .library()
        .watch_dashboard(Some((&user.server, &user.id)))
        .map(Json)
        .map_err(ApiError::storage)
}
