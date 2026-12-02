use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::admin::Runtime;
use crate::config::{normalize_user_id, normalize_username};

mod folders;

const PORTAL: &str = include_str!("../assets/portal.html");
const SESSION_COOKIE: &str = "pley302_portal";
const SESSION_AGE: Duration = Duration::from_secs(12 * 60 * 60);
static LOGIN_HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("login HTTP client")
});
pub(crate) type ApiError = (StatusCode, Json<Value>);
pub(crate) type ApiResult<T> = Result<T, ApiError>;

#[derive(Clone)]
pub(crate) struct Session {
    pub server: String,
    pub id: String,
    pub username: String,
    port: u16,
    server_name: String,
    expires: Instant,
    binding: Arc<tokio::sync::Mutex<Option<folders::Binding>>>,
}

#[derive(Default)]
pub(crate) struct Sessions(Mutex<HashMap<String, Session>>);

pub(crate) fn fail(status: StatusCode, message: &str) -> ApiError {
    (status, Json(json!({"error": message})))
}

pub(crate) fn storage_error(_: String) -> ApiError {
    fail(StatusCode::INTERNAL_SERVER_ERROR, "无法保存或读取面板数据")
}

fn random_key() -> ApiResult<String> {
    let mut random = [0u8; 32];
    getrandom::fill(&mut random)
        .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "无法创建会话状态"))?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn session_key(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|part| {
            part.trim().strip_prefix("pley302_portal=").filter(|token| {
                token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
        })
}

pub(crate) fn require_session(runtime: &Runtime, headers: &HeaderMap) -> ApiResult<Session> {
    let login = || fail(StatusCode::UNAUTHORIZED, "请先登录用户面板");
    let key = session_key(headers).ok_or_else(login)?;
    let session = {
        let sessions = runtime
            .sessions
            .0
            .lock()
            .map_err(|_| storage_error(String::new()))?;
        sessions
            .get(key)
            .filter(|session| session.expires > Instant::now())
            .cloned()
            .ok_or_else(login)?
    };
    let active = runtime.config().enabled().any(|server| {
        server.host.trim_end_matches('/') == session.server && server.proxy_port == session.port
    });
    if !active {
        return Err(login());
    }
    Ok(session)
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
        "{SESSION_COOKIE}={token}; Path=/api/portal; HttpOnly; SameSite=Strict; Max-Age={age}{secure}"
    );
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
}

pub(crate) fn routes() -> Router<Arc<Runtime>> {
    Router::new()
        .route("/portal", get(|| async { Html(PORTAL) }))
        .route("/api/portal/servers", get(servers))
        .route("/api/portal/login", post(login))
        .route("/api/portal/logout", post(logout))
        .route("/api/portal/me", get(me))
        .route("/api/portal/watch", get(watch))
        .merge(folders::routes())
}

async fn servers(State(runtime): State<Arc<Runtime>>) -> Json<Value> {
    let config = runtime.config();
    let servers: Vec<_> = config
        .enabled()
        .map(|server| json!({"name": server.name, "port": server.proxy_port}))
        .collect();
    Json(json!({"servers": servers}))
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
    if config.server.admin_token.trim().is_empty() {
        return Err(fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "管理员需先设置管理令牌",
        ));
    }
    let username = normalize_username(&input.username)
        .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "请填写登录用户名"))?;
    if input.password.len() > 1024 {
        return Err(fail(StatusCode::BAD_REQUEST, "密码长度超出范围"));
    }
    let server = config
        .enabled()
        .find(|server| server.proxy_port == input.server)
        .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "请选择已启用的服务器"))?;
    let host = server.host.trim_end_matches('/');
    use sha1::{Digest, Sha1};
    let device = Sha1::digest(format!("{host}\n{username}"));
    let authorization = format!(
        r#"Emby Client="pley302", Device="Portal", DeviceId="pley302-{device:x}", Version="2.0""#
    );
    let reply = LOGIN_HTTP
        .post(format!("{host}/Users/AuthenticateByName"))
        .header("X-Emby-Authorization", authorization)
        .json(&json!({"Username": input.username.trim(), "Pw": input.password}))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|_| fail(StatusCode::BAD_GATEWAY, "暂时无法连接媒体服务器"))?;
    if !reply.status().is_success() {
        return Err(match reply.status().as_u16() {
            401 | 403 => fail(
                StatusCode::UNAUTHORIZED,
                "登录失败，请检查用户名、密码和账号登录设置",
            ),
            429 => fail(StatusCode::TOO_MANY_REQUESTS, "登录尝试过多，请稍后再试"),
            _ => fail(StatusCode::BAD_GATEWAY, "媒体服务器无法完成登录"),
        });
    }
    let account: Value = reply
        .json()
        .await
        .map_err(|_| fail(StatusCode::BAD_GATEWAY, "媒体服务器返回的登录结果无效"))?;
    let token = account["AccessToken"]
        .as_str()
        .filter(|token| !token.is_empty())
        .ok_or_else(|| fail(StatusCode::BAD_GATEWAY, "媒体服务器未返回登录令牌"))?;
    let id = account["User"]["Id"]
        .as_str()
        .and_then(normalize_user_id)
        .ok_or_else(|| fail(StatusCode::BAD_GATEWAY, "媒体服务器未返回用户身份"))?;
    if account["User"]["Policy"]["IsDisabled"] == true {
        return Err(fail(StatusCode::UNAUTHORIZED, "此账号已被停用"));
    }
    if token.starts_with(crate::emby::PLEY_COMPAT_TOKEN_PREFIX) {
        runtime
            .library()
            .store_pley_username(host, &id, &username)
            .map_err(storage_error)?;
    }

    let key = random_key()?;
    let session = Session {
        server: host.into(),
        id,
        username,
        port: input.server,
        server_name: server.name.clone(),
        expires: Instant::now() + SESSION_AGE,
        binding: Arc::new(tokio::sync::Mutex::new(None)),
    };
    let mut sessions = runtime
        .sessions
        .0
        .lock()
        .map_err(|_| storage_error(String::new()))?;
    sessions.retain(|_, session| session.expires > Instant::now());
    if let Some(old) = session_key(&headers) {
        sessions.remove(old);
    }
    if sessions.len() >= 4096 {
        return Err(fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "当前登录会话过多，请稍后再试",
        ));
    }
    sessions.insert(key.clone(), session);
    let mut response = Json(json!({"ok": true})).into_response();
    set_cookie(&mut response, &headers, &key, SESSION_AGE.as_secs());
    Ok(response)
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
    let user = require_session(&runtime, &headers)?;
    let profile = runtime
        .library()
        .personal_account(&user.server, &user.id)
        .map_err(storage_error)?;
    Ok(Json(json!({
        "username": user.username, "server": user.server_name,
        "account": profile.map(|profile| json!({
            "folder": if !profile.folder.is_empty() { profile.folder.as_str() }
                else if profile.cid == "0" { "根目录" }
                else { "已保存目录" }
        })),
    })))
}

async fn watch(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> ApiResult<Json<crate::portal_store::WatchDashboard>> {
    let user = require_session(&runtime, &headers)?;
    runtime
        .library()
        .watch_dashboard(Some((&user.server, &user.id)))
        .map(Json)
        .map_err(storage_error)
}
