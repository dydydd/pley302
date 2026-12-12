use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::{get, put};
use axum::{Json, Router};
use diesel::result::{DatabaseErrorKind, Error as DbError};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::account_store::{AgentRules, LibraryAccess, PlaybackPermissions, TemplateDetails};
use crate::admin::{Runtime, require_local_admin};
use crate::config::{Config, MediaServer, normalize_user_id, normalize_username};
use crate::geoip;
use crate::media_admin::{AdminError, MediaAdmin, MediaLibrary, MediaUser};
use crate::portal::{ApiError, ApiResult};
use crate::watch;

const DAY_MS: i64 = 86_400_000;

pub(crate) fn routes() -> Router<Arc<Runtime>> {
    Router::new()
        .route("/api/v1/accounts", get(servers))
        .route("/api/v1/accounts/{port}", get(accounts).post(create))
        .route("/api/v1/accounts/{port}/users", get(list))
        .route("/api/v1/accounts/{port}/users/{id}", put(update))
        .route("/api/v1/accounts/{port}/connection", put(connection))
        .route("/api/v1/accounts/{port}/playback", get(playback))
        .route(
            "/api/v1/accounts/{port}/playback/poster/{id}",
            get(playback_poster),
        )
        .route("/api/v1/accounts/{port}/agents", put(agents))
        .route(
            "/api/v1/accounts/{port}/templates",
            get(templates).post(create_template),
        )
        .route(
            "/api/v1/accounts/{port}/templates/{id}",
            put(update_template).delete(remove_template),
        )
}

impl From<AdminError> for ApiError {
    fn from(err: AdminError) -> Self {
        let (status, message) = match err {
            AdminError::InvalidKey => (StatusCode::BAD_REQUEST, "管理 API Key 格式无效"),
            AdminError::Credentials => (StatusCode::BAD_GATEWAY, "上游管理 API Key 无效或权限不足"),
            AdminError::Unsupported => (StatusCode::BAD_GATEWAY, "上游不支持所需的用户管理接口"),
            AdminError::Conflict => (StatusCode::CONFLICT, "上游已存在同名账号"),
            AdminError::NotFound => (StatusCode::NOT_FOUND, "上游用户或所需接口不存在"),
            AdminError::Rejected => (
                StatusCode::BAD_REQUEST,
                "上游拒绝请求，请检查账号或媒体库设置",
            ),
            AdminError::Unavailable => (StatusCode::BAD_GATEWAY, "上游暂时不可用，请刷新后再试"),
        };
        Self::new(status, message)
    }
}

fn server(config: &Config, port: u16) -> ApiResult<&MediaServer> {
    config
        .enabled()
        .find(|server| server.proxy_port == port)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "找不到启用中的媒体服务器"))
}

fn required_token(token: &str) -> ApiResult<()> {
    if token.is_empty() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "请先在服务器配置中填写管理 API Key",
        ));
    }
    Ok(())
}

fn protected(user: &MediaUser, server: &MediaServer) -> bool {
    user.is_admin()
        || server
            .portal_admins
            .iter()
            .any(|name| normalize_username(&user.name) == normalize_username(name))
}

fn validate_expiry(expires_at: Option<i64>) -> ApiResult<Option<i64>> {
    if expires_at.is_some_and(|at| !(0..=253_402_300_799_999).contains(&at)) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "到期时间超出范围"));
    }
    Ok(expires_at)
}

impl LibraryAccess {
    fn validate(mut self, libraries: &[MediaLibrary]) -> ApiResult<Self> {
        if self.all_libraries {
            self.library_ids.clear();
            return Ok(self);
        }
        let mut seen = HashSet::new();
        let mut normalized = Vec::new();
        for id in &self.library_ids {
            let selected = normalize_user_id(id).and_then(|id| {
                libraries
                    .iter()
                    .find(|library| normalize_user_id(&library.id).as_ref() == Some(&id))
            });
            let Some(library) = selected else {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "选中的媒体库已不存在，请刷新后重新选择",
                ));
            };
            if seen.insert(&library.id) {
                normalized.push(library.id.clone());
            }
        }
        self.library_ids = normalized;
        Ok(self)
    }
}

async fn servers(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    require_local_admin(&runtime, &headers)?;
    let config = runtime.config();
    Ok(Json(json!({"items": config.enabled().map(|server| json!({
        "name":server.name, "port":server.proxy_port
    })).collect::<Vec<_>>() })))
}

async fn accounts(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path(port): Path<u16>,
) -> ApiResult<Json<Value>> {
    require_local_admin(&runtime, &headers)?;
    let config = runtime.config();
    let server = server(&config, port)?;
    let host = server.host.trim_end_matches('/');
    let db = runtime.library();
    let token = runtime.management_key(server)?;
    let rules = db.agent_rules(host).map_err(ApiError::storage)?;
    let bound_accounts = db.personal_binding_count(host).map_err(ApiError::storage)?;
    let bound_guangya = db
        .personal_guangya_binding_count()
        .map_err(ApiError::storage)?;
    Ok(Json(json!({"configured":!token.is_empty(), "rules":rules,
            "bound_accounts":bound_accounts, "bound_guangya":bound_guangya})))
}

async fn list(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path(port): Path<u16>,
) -> ApiResult<Json<Value>> {
    require_local_admin(&runtime, &headers)?;
    let config = runtime.config();
    let server = server(&config, port)?;
    let host = server.host.trim_end_matches('/');
    let db = runtime.library();
    let token = runtime.management_key(server)?;
    required_token(&token)?;
    let upstream = MediaAdmin::new(server, &token);
    let (items, libraries) = tokio::try_join!(upstream.users(), upstream.libraries())?;
    let dates = db.account_expirations(host).map_err(ApiError::storage)?;
    let personal = db.personal_bindings(host).map_err(ApiError::storage)?;
    let bindings: HashMap<_, _> = personal
        .iter()
        .map(|binding| (binding.user_id.as_str(), binding))
        .collect();
    let guangya = db.personal_guangya_bindings().map_err(ApiError::storage)?;
    let guangya_by_id: HashMap<_, _> = guangya
        .iter()
        .map(|(name, id, folder)| (id.as_str(), (name.as_str(), folder.as_str())))
        .collect();
    let guangya_by_name: HashMap<_, _> = guangya
        .iter()
        .map(|(name, _, folder)| (name.as_str(), (name.as_str(), folder.as_str())))
        .collect();
    let items = items
        .into_iter()
        .filter_map(|user| {
            let id = normalize_user_id(&user.id)?;
            let name = normalize_username(&user.name);
            let guangya_binding = guangya_by_id.get(id.as_str()).or_else(|| {
                name.as_deref()
                    .and_then(|name| guangya_by_name.get(name))
            });
            Some(
                json!({"id":user.id, "username":user.name, "is_admin":protected(&user, server),
            "disabled":user.is_disabled(), "editable":user.editable() && !protected(&user, server),
            "expire_at":dates.get(&id), "last_activity":user.last_activity_date,
            "access":user.access(), "permissions":user.permissions(),
            "binding":bindings.get(id.as_str()),
            "guangya_binding":guangya_binding.map(|(name, folder)| json!({
                "username":name, "folder":folder
            }))}),
            )
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({"items":items, "libraries":libraries})))
}

#[derive(Deserialize)]
struct Connection {
    token: String,
}

async fn connection(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path(port): Path<u16>,
    Json(input): Json<Connection>,
) -> ApiResult<StatusCode> {
    require_local_admin(&runtime, &headers)?;
    let _update = runtime.settings_update.lock().await;
    let config = runtime.config();
    let server = server(&config, port)?;
    let host = server.host.trim_end_matches('/');
    let token = input.token.trim();
    if !token.is_empty() {
        MediaAdmin::new(server, token).validate_key().await?;
    }
    if server.management_api_key.is_some() {
        runtime.save_management_key(port, token.into())?;
    } else {
        runtime
            .library()
            .set_administration_token(host, token)
            .map_err(ApiError::storage)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Registration {
    username: String,
    password: String,
    template_id: Option<i64>,
    expire_at: Option<i64>,
    access: Option<LibraryAccess>,
    permissions: Option<PlaybackPermissions>,
}

async fn create(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path(port): Path<u16>,
    Json(input): Json<Registration>,
) -> ApiResult<StatusCode> {
    require_local_admin(&runtime, &headers)?;
    let username = input.username.trim();
    if normalize_username(username).is_none()
        || input.password.trim().is_empty()
        || input.password.len() > 1024
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "请填写有效的用户名和密码",
        ));
    }
    let _update = runtime.settings_update.lock().await;
    let config = runtime.config();
    let server = server(&config, port)?;
    if server
        .portal_admins
        .iter()
        .any(|name| normalize_username(name) == normalize_username(username))
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "此用户名已在面板管理员名单内",
        ));
    }
    let host = server.host.trim_end_matches('/');
    let db = runtime.library();
    let token = runtime.management_key(server)?;
    required_token(&token)?;
    let upstream = MediaAdmin::new(server, &token);
    let template = match input.template_id {
        Some(id) => Some(
            db.account_templates(host)
                .map_err(ApiError::storage)?
                .into_iter()
                .find(|item| item.id == id)
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "开户模板已删除"))?
                .details,
        ),
        None => None,
    };
    let expire_at = validate_expiry(input.expire_at.or_else(|| {
        template
            .as_ref()
            .and_then(|item| item.valid_days)
            .map(|days| watch::now_ms() + i64::from(days) * DAY_MS)
    }))?;
    let permissions = input
        .permissions
        .or_else(|| template.as_ref().map(|item| item.permissions.clone()))
        .unwrap_or_default();
    if !permissions.valid() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "并发路数或远程码率超出范围",
        ));
    }
    let access = input
        .access
        .or_else(|| template.map(|item| item.access))
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "请选择可访问的媒体库"))?
        .validate(&upstream.libraries().await?)?;
    if upstream
        .users()
        .await?
        .iter()
        .any(|user| normalize_username(&user.name) == normalize_username(username))
    {
        return Err(AdminError::Conflict.into());
    }

    let mut user = upstream.create(username, &input.password).await?;
    let id = normalize_user_id(&user.id).ok_or_else(|| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "上游返回的账号 ID 无效，请检查上游账号列表",
        )
    })?;
    let result: ApiResult<()> = async {
        if !user.policy.is_object() {
            let has_password = user.has_password;
            user = upstream.user(&user.id).await?;
            user.has_password |= has_password;
        }
        if !user.editable() {
            return Err(AdminError::Unsupported.into());
        }
        let mut policy = user.policy_for(Some(&access), &permissions);
        if permissions.hidden.is_none() {
            policy["IsHidden"] = json!(true);
        }
        policy["IsDisabled"] = json!(true);
        upstream.set_policy(&user.id, policy.clone()).await?;
        upstream.ensure_password(&user, &input.password).await?;
        db.set_account_expiration(host, &id, expire_at)
            .map_err(ApiError::storage)?;
        policy["IsDisabled"] = json!(false);
        upstream.set_policy(&user.id, policy).await?;
        Ok(())
    }
    .await;
    if let Err(err) = result {
        if upstream.rollback_create(&user.id).await {
            let _ = db.set_account_expiration(host, &id, None);
            return Err(err);
        }
        tracing::warn!(%id, "could not roll back incomplete media account");
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "开户未完成，且上游未能撤销账号，请在上游检查该账号",
        ));
    }
    Ok(StatusCode::CREATED)
}

#[derive(Deserialize)]
struct AccountUpdate {
    expire_at: Option<i64>,
    access: Option<LibraryAccess>,
    permissions: Option<PlaybackPermissions>,
}

async fn update(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path((port, raw_id)): Path<(u16, String)>,
    Json(input): Json<AccountUpdate>,
) -> ApiResult<StatusCode> {
    require_local_admin(&runtime, &headers)?;
    let id = normalize_user_id(&raw_id)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "用户 ID 无效"))?;
    let expire_at = validate_expiry(input.expire_at)?;
    let _update = runtime.settings_update.lock().await;
    let config = runtime.config();
    let server = server(&config, port)?;
    let host = server.host.trim_end_matches('/');
    let db = runtime.library();
    let token = runtime.management_key(server)?;
    required_token(&token)?;
    let upstream = MediaAdmin::new(server, &token);
    let user = upstream.user(raw_id.trim()).await?;
    if normalize_user_id(&user.id).as_deref() != Some(&id)
        || protected(&user, server)
        || !user.editable()
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "此账号的权限由上游管理员维护",
        ));
    }
    let has_permissions = input.permissions.is_some();
    let permissions = input.permissions.unwrap_or_default();
    if !permissions.valid() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "并发路数或远程码率超出范围",
        ));
    }
    let access = match input.access {
        Some(access) => Some(access.validate(&upstream.libraries().await?)?),
        None => None,
    };
    let changed = if access.is_some() || has_permissions {
        let policy = user.policy_for(access.as_ref(), &permissions);
        if policy != user.policy {
            upstream.set_policy(&user.id, policy).await?;
            true
        } else {
            false
        }
    } else {
        false
    };
    if let Err(err) = db.set_account_expiration(host, &id, expire_at) {
        if changed && upstream.set_policy(&user.id, user.policy).await.is_err() {
            tracing::warn!(%id, "could not restore user policy after storage failure");
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "到期时间未保存，媒体库权限可能已更新，请刷新核对",
            ));
        }
        return Err(ApiError::storage(err));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn playback(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path(port): Path<u16>,
) -> ApiResult<Json<Value>> {
    require_local_admin(&runtime, &headers)?;
    let config = runtime.config();
    let server = server(&config, port)?;
    let host = server.host.trim_end_matches('/');
    let db = runtime.library();
    let now = watch::now_ms();
    let proxy = db.active_playbacks(host, now).map_err(ApiError::storage)?;
    let token = runtime.management_key(server)?;
    let mut seen = HashSet::new();
    let observed: Vec<_> = proxy
        .iter()
        .filter(|item| !item.paused)
        .filter_map(|item| {
            (!item.client.is_empty() && seen.insert(&item.client)).then_some(item.client.clone())
        })
        .collect();
    let upstream = if token.is_empty() {
        None
    } else {
        MediaAdmin::new(server, &token)
            .active_playbacks()
            .await
            .ok()
    };
    let fallback = !token.is_empty() && upstream.is_none();
    let source = if upstream.is_some() {
        "upstream"
    } else {
        "proxy"
    };
    let mut sessions = if let Some(mut sessions) = upstream {
        for session in &mut sessions {
            session.with_proxy(&proxy);
        }
        sessions
    } else {
        proxy
    };
    let geoip = runtime.geoip();
    for session in &mut sessions {
        session.region = session
            .ip
            .and_then(|ip| geoip::region(ip, geoip.as_deref()));
        if token.is_empty() {
            session.poster_id = None;
        }
    }
    let (paused, items): (Vec<_>, Vec<_>) =
        sessions.into_iter().partition(|session| session.paused);
    let viewers = items
        .iter()
        .map(|item| &item.user_id)
        .collect::<HashSet<_>>()
        .len();
    Ok(Json(json!({
        "items": items, "paused_items": paused, "streams": items.len(), "viewers": viewers,
        "source": source, "fallback": fallback, "observed_agents": observed,
        "geoip_configured": geoip.is_some(),
        "geoip_db_ip": geoip.as_ref().is_some_and(|db| db.db_ip()),
    })))
}

async fn playback_poster(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path((port, id)): Path<(u16, String)>,
) -> ApiResult<Response> {
    require_local_admin(&runtime, &headers)?;
    let config = runtime.config();
    let server = server(&config, port)?;
    if normalize_user_id(&id).is_none() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "媒体 ID 无效"));
    }
    let token = runtime.management_key(server)?;
    if token.is_empty() {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "未配置上游管理 API Key",
        ));
    }
    let reply = MediaAdmin::new(server, &token).playback_poster(&id).await?;
    let content_type = reply
        .headers()
        .get(header::CONTENT_TYPE)
        .filter(|value| {
            value.to_str().is_ok_and(|value| {
                matches!(
                    value.split(';').next(),
                    Some("image/jpeg" | "image/png" | "image/webp" | "image/avif" | "image/gif")
                )
            })
        })
        .cloned()
        .ok_or_else(|| ApiError::new(StatusCode::BAD_GATEWAY, "上游未返回海报图片"))?;
    Ok(Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from_stream(reply.bytes_stream()))
        .expect("valid poster response"))
}

async fn agents(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path(port): Path<u16>,
    Json(rules): Json<AgentRules>,
) -> ApiResult<StatusCode> {
    require_local_admin(&runtime, &headers)?;
    if !rules.valid() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "UA 规则每行最多 256 字节，总长度最多 8192 字节",
        ));
    }
    let config = runtime.config();
    let host = server(&config, port)?.host.trim_end_matches('/');
    runtime
        .library()
        .set_agent_rules(host, &rules)
        .map_err(ApiError::storage)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn templates(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path(port): Path<u16>,
) -> ApiResult<Json<Value>> {
    require_local_admin(&runtime, &headers)?;
    let config = runtime.config();
    let host = server(&config, port)?.host.trim_end_matches('/');
    let items = runtime
        .library()
        .account_templates(host)
        .map_err(ApiError::storage)?;
    Ok(Json(json!({"items":items})))
}

async fn create_template(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path(port): Path<u16>,
    Json(input): Json<TemplateDetails>,
) -> ApiResult<StatusCode> {
    require_local_admin(&runtime, &headers)?;
    save_template(&runtime, port, None, input).await
}

async fn update_template(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path((port, id)): Path<(u16, i64)>,
    Json(input): Json<TemplateDetails>,
) -> ApiResult<StatusCode> {
    require_local_admin(&runtime, &headers)?;
    save_template(&runtime, port, Some(id), input).await
}

async fn save_template(
    runtime: &Runtime,
    port: u16,
    id: Option<i64>,
    mut input: TemplateDetails,
) -> ApiResult<StatusCode> {
    input.name = input.name.trim().into();
    if normalize_username(&input.name).is_none()
        || input
            .valid_days
            .is_some_and(|days| !(1..=3650).contains(&days))
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "请输入模板名称，有效期可设为 1 至 3650 天",
        ));
    }
    input.note = input.note.trim().into();
    if input.note.chars().count() > 200 || !input.permissions.valid() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "模板说明最多 200 字，或检查并发与远程码率设置",
        ));
    }
    let config = runtime.config();
    let server = server(&config, port)?;
    let host = server.host.trim_end_matches('/');
    let db = runtime.library();
    let libraries = if input.access.all_libraries || input.access.library_ids.is_empty() {
        Vec::new()
    } else {
        let token = runtime.management_key(server)?;
        required_token(&token)?;
        MediaAdmin::new(server, &token).libraries().await?
    };
    input.access = input.access.validate(&libraries)?;
    match db.save_account_template(host, id, &input) {
        Ok(0) => Err(ApiError::new(StatusCode::NOT_FOUND, "开户模板已删除")),
        Ok(_) if id.is_none() => Ok(StatusCode::CREATED),
        Ok(_) => Ok(StatusCode::NO_CONTENT),
        Err(DbError::DatabaseError(DatabaseErrorKind::UniqueViolation, _)) => {
            Err(ApiError::new(StatusCode::CONFLICT, "已有同名模板"))
        }
        Err(err) => Err(ApiError::storage(err)),
    }
}

async fn remove_template(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Path((port, id)): Path<(u16, i64)>,
) -> ApiResult<StatusCode> {
    require_local_admin(&runtime, &headers)?;
    let config = runtime.config();
    let host = server(&config, port)?.host.trim_end_matches('/');
    if runtime
        .library()
        .remove_account_template(host, id)
        .map_err(ApiError::storage)?
        == 0
    {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "开户模板已删除"));
    }
    Ok(StatusCode::NO_CONTENT)
}
