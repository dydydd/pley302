use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::admin::Runtime;
use crate::config::{mask_cookie, normalize_user_id, normalize_username};

const PORTAL: &str = include_str!("../assets/portal.html");
const SESSION_COOKIE: &str = "pley302_portal";
const SESSION_AGE: Duration = Duration::from_secs(12 * 60 * 60);
const QR_AGE: Duration = Duration::from_secs(180);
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
    qr: Arc<tokio::sync::Mutex<Option<Qr>>>,
}

struct Qr {
    uid: String,
    sign: String,
    cid: String,
    started: Instant,
    polled: Instant,
    client: driver115::Client,
}

#[derive(Default)]
pub(crate) struct Sessions(Mutex<HashMap<String, Session>>);

pub(crate) fn fail(status: StatusCode, message: &str) -> ApiError {
    (status, Json(json!({"error": message})))
}

pub(crate) fn storage_error(_: String) -> ApiError {
    fail(StatusCode::INTERNAL_SERVER_ERROR, "无法保存或读取面板数据")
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
        .route("/api/portal/115", delete(unbind))
        .route("/api/portal/115/qr", post(start_qr))
        .route("/api/portal/115/qr/poll", post(poll_qr))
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

    let mut random = [0u8; 32];
    getrandom::fill(&mut random)
        .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "无法生成登录会话"))?;
    let key: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let session = Session {
        server: host.into(),
        id,
        username,
        port: input.server,
        server_name: server.name.clone(),
        expires: Instant::now() + SESSION_AGE,
        qr: Arc::new(tokio::sync::Mutex::new(None)),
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
            "cookie_hint": mask_cookie(&profile.cookie), "target_cid": profile.cid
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

async fn unbind(State(runtime): State<Arc<Runtime>>, headers: HeaderMap) -> ApiResult<StatusCode> {
    let user = require_session(&runtime, &headers)?;
    let mut qr = user
        .qr
        .try_lock()
        .map_err(|_| fail(StatusCode::CONFLICT, "正在验证二维码，请稍后操作"))?;
    *qr = None;
    runtime
        .library()
        .remove_personal_account(&user.server, &user.id)
        .map_err(storage_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct QrInput {
    target_cid: String,
}

async fn start_qr(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(input): Json<QrInput>,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    let cid = input.target_cid.trim();
    if cid.is_empty() || cid.len() > 24 || !cid.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "目标目录 ID 应为数字，0 代表根目录",
        ));
    }
    let mut session = user
        .qr
        .try_lock()
        .map_err(|_| fail(StatusCode::CONFLICT, "正在验证二维码，请稍后操作"))?;
    if session
        .as_ref()
        .is_some_and(|qr| qr.started.elapsed() < Duration::from_secs(3))
    {
        return Err(fail(StatusCode::TOO_MANY_REQUESTS, "请稍后再获取二维码"));
    }
    let client = driver115::Client::new("");
    let unavailable = || {
        fail(
            StatusCode::BAD_GATEWAY,
            "暂时无法生成 115 二维码，请稍后重试",
        )
    };
    let reply = tokio::time::timeout(
        Duration::from_secs(20),
        driver115::driver::qr_start_with(&client, "web"),
    )
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())?;
    let field = |name: &str| {
        reply[name]
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or_else(unavailable)
    };
    let image = field("image_base64")?;
    if !image.starts_with("iVBORw0KGgo") || image.len() > 512 * 1024 {
        return Err(unavailable());
    }
    *session = Some(Qr {
        uid: field("uid")?.into(),
        sign: field("sign")?.into(),
        cid: cid.into(),
        client,
        started: Instant::now(),
        polled: Instant::now(),
    });
    Ok(Json(
        json!({"image": image, "expires_in": QR_AGE.as_secs()}),
    ))
}

async fn poll_qr(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    let mut session = user
        .qr
        .try_lock()
        .map_err(|_| fail(StatusCode::CONFLICT, "正在验证二维码"))?;
    let Some(qr) = session.as_mut() else {
        return Ok(Json(json!({"status":"expired"})));
    };
    if qr.started.elapsed() >= QR_AGE {
        *session = None;
        return Ok(Json(json!({"status":"expired"})));
    }
    if qr.polled.elapsed() < Duration::from_secs(2) {
        return Ok(Json(json!({"status":"pending"})));
    }
    qr.polled = Instant::now();
    if driver115::driver::cookie(&qr.client).is_err() {
        let unavailable = || fail(StatusCode::BAD_GATEWAY, "暂时无法验证 115 二维码");
        let reply = tokio::time::timeout(
            Duration::from_secs(16),
            driver115::driver::qr_poll_with(&qr.client, &qr.uid, &qr.sign, "web"),
        )
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
        if reply["confirmed"] != true {
            return Ok(Json(json!({"status":"pending"})));
        }
    }
    let cookie = driver115::driver::cookie(&qr.client).map_err(|_| {
        fail(
            StatusCode::BAD_GATEWAY,
            "115 尚未返回可用登录态，请重新扫码",
        )
    })?;
    let destination = driver115::driver::user_id_from_cookie(&cookie)
        .ok_or_else(|| fail(StatusCode::BAD_GATEWAY, "115 尚未返回可用账号"))?;
    let source = driver115::driver::user_id_from_cookie(&runtime.config().p115.cookie);
    if source.as_deref() == Some(destination.as_str()) {
        *session = None;
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "请使用自己的 115 播放账号扫码",
        ));
    }
    runtime
        .library()
        .save_personal_account(&user.server, &user.id, &cookie, &qr.cid)
        .map_err(storage_error)?;
    *session = None;
    Ok(Json(json!({"status":"saved"})))
}
