use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{ApiError, ApiResult, Session, random_key, require_session};
use crate::admin::Runtime;
use crate::config::{Config, Provider};
use crate::guangya::{self, DeviceLogin, DevicePoll, Guangya, LoginTokens, PersonalScope};
use crate::portal_store::{GuangyaOwner, PersonalGuangya};
use crate::watch;

const QR_AGE: Duration = Duration::from_secs(180);
const SMS_AGE: Duration = Duration::from_secs(10 * 60);
const SMS_RESEND: Duration = Duration::from_secs(60);
const FOLDER_AGE: Duration = Duration::from_secs(10 * 60);

pub(super) struct Scan {
    login: DeviceLogin,
    attempt: Option<String>,
    started: Instant,
    polled: Instant,
    context: BindingContext,
}

pub(super) struct Sms {
    phone: String,
    verification_id: String,
    attempt: Option<String>,
    started: Instant,
    context: BindingContext,
}

pub(super) enum Binding {
    Scan(Scan),
    Sms(Sms),
    Choose(Box<FolderPicker>),
}

#[derive(Clone)]
struct Folder {
    id: String,
    name: String,
}

impl Folder {
    fn root() -> Self {
        Self {
            id: String::new(),
            name: "根目录".into(),
        }
    }
}

pub(super) struct FolderPicker {
    drive: Arc<Guangya>,
    origin: FolderOrigin,
    scan_attempt: Option<String>,
    context: BindingContext,
    opened: Instant,
    path: Vec<Folder>,
    children: Vec<Folder>,
    revision: Option<String>,
}

enum FolderOrigin {
    NewBinding,
    Personal,
}

#[derive(Clone)]
struct BindingContext {
    service_scope: String,
    previous_revision: Option<String>,
}

impl BindingContext {
    fn begin(runtime: &Runtime, config: &Config, user: &Session) -> ApiResult<Self> {
        let previous_revision = runtime
            .library()
            .personal_guangya(owner(user))
            .map_err(ApiError::storage)?
            .map(|account| account.revision);
        Ok(Self {
            service_scope: config.guangya.service_scope(),
            previous_revision,
        })
    }

    fn check_service(&self, config: &Config) -> ApiResult<()> {
        if config.provider() != Provider::Guangya
            || self.service_scope != config.guangya.service_scope()
        {
            return Err(ApiError::new(
                StatusCode::GONE,
                "光鸭服务配置已变更，请重新绑定网盘",
            ));
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct FolderView<'a> {
    path: Vec<&'a str>,
    folders: Vec<&'a str>,
    revision: &'a str,
}

#[derive(Deserialize)]
#[serde(tag = "kind", content = "index", rename_all = "snake_case")]
enum FolderStep {
    Child(usize),
    Ancestor(usize),
}

impl FolderPicker {
    fn new(
        drive: Arc<Guangya>,
        origin: FolderOrigin,
        root: Folder,
        context: BindingContext,
    ) -> Self {
        Self {
            drive,
            origin,
            scan_attempt: None,
            context,
            opened: Instant::now(),
            path: vec![root],
            children: Vec::new(),
            revision: None,
        }
    }

    fn verify_revision(&self, revision: &str) -> ApiResult<()> {
        if self.revision.as_deref() == Some(revision) {
            Ok(())
        } else {
            Err(ApiError::new(
                StatusCode::CONFLICT,
                "光鸭目录列表已更新，请重新选择",
            ))
        }
    }

    fn next_path(&self, step: FolderStep) -> Option<Vec<Folder>> {
        match step {
            FolderStep::Child(index) => {
                let mut path = self.path.clone();
                path.push(self.children.get(index)?.clone());
                Some(path)
            }
            FolderStep::Ancestor(index) => self.path.get(..=index).map(<[Folder]>::to_vec),
        }
    }

    async fn load(&mut self, path: Vec<Folder>) -> ApiResult<()> {
        let cid = &path.last().expect("folder path contains root").id;
        let unavailable = || {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "无法读取光鸭目录，请稍后重试或重新扫码",
            )
        };
        let entries = tokio::time::timeout(Duration::from_secs(20), self.drive.list_dir(cid))
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| unavailable())?;
        let mut seen = std::collections::HashSet::new();
        let mut children = entries
            .into_iter()
            .filter(|entry| {
                entry.is_dir
                    && !entry.id.is_empty()
                    && !path.iter().any(|folder| folder.id == entry.id)
                    && seen.insert(entry.id.clone())
            })
            .map(|entry| Folder {
                id: entry.id,
                name: entry.name,
            })
            .collect::<Vec<_>>();
        children.sort_by(|left, right| left.name.cmp(&right.name));
        self.path = path;
        self.children = children;
        self.revision = Some(random_key()?);
        Ok(())
    }

    fn view(&self) -> Json<Value> {
        Json(json!(FolderView {
            path: self
                .path
                .iter()
                .map(|folder| folder.name.as_str())
                .collect(),
            folders: self
                .children
                .iter()
                .map(|folder| folder.name.as_str())
                .collect(),
            revision: self.revision.as_deref().expect("folder listing was loaded"),
        }))
    }
}

fn owner(user: &Session) -> GuangyaOwner<'_> {
    GuangyaOwner {
        server: &user.server,
        user_id: &user.id,
    }
}

pub(super) fn profile(runtime: &Runtime, user: &Session) -> ApiResult<Option<Value>> {
    let config = runtime.config();
    if config.provider() != Provider::Guangya {
        return Ok(None);
    }
    let Some(account) = runtime
        .library()
        .personal_guangya(owner(user))
        .map_err(ApiError::storage)?
        .filter(|account| {
            account.has_folder() && account.service_scope == config.guangya.service_scope()
        })
    else {
        return Ok(None);
    };
    let folder = if !account.folder_name.is_empty() {
        account.folder_name
    } else if account.folder_id.is_empty() {
        "根目录".into()
    } else {
        "已保存目录".into()
    };
    Ok(Some(json!({
        "provider": "guangya",
        "folder": folder,
        "source": "personal",
    })))
}

pub(super) fn routes() -> Router<Arc<Runtime>> {
    Router::new()
        .route("/api/portal/guangya", delete(unbind))
        .route("/api/portal/guangya/qr", post(start_qr))
        .route("/api/portal/guangya/qr/poll", post(poll_qr))
        .route("/api/portal/guangya/sms", post(send_sms))
        .route("/api/portal/guangya/sms/login", post(login_sms))
        .route(
            "/api/portal/guangya/folders",
            get(folders).post(navigate_folder),
        )
        .route("/api/portal/guangya/folders/open", post(open_saved_folders))
        .route("/api/portal/guangya/folders/save", post(save_folder))
}

fn lock_binding(user: &Session) -> ApiResult<tokio::sync::MutexGuard<'_, Option<Binding>>> {
    user.guangya
        .try_lock()
        .map_err(|_| ApiError::new(StatusCode::CONFLICT, "正在处理光鸭绑定，请稍后再试"))
}

fn picker(binding: &mut Option<Binding>) -> ApiResult<&mut FolderPicker> {
    let Some(Binding::Choose(picker)) = binding else {
        return Err(ApiError::new(
            StatusCode::GONE,
            "本次光鸭选目录已过期，请重新开始",
        ));
    };
    if picker.opened.elapsed() >= FOLDER_AGE {
        return Err(ApiError::new(
            StatusCode::GONE,
            "本次光鸭选目录已过期，请重新开始",
        ));
    }
    Ok(picker)
}

fn begin_folder_choice(
    runtime: &Runtime,
    config: &Config,
    binding: &mut Option<Binding>,
    tokens: LoginTokens,
    context: BindingContext,
    attempt: Option<String>,
) -> ApiResult<Json<Value>> {
    context.check_service(config)?;
    let drive = Arc::new(Guangya::pending(&config.guangya, runtime.library(), tokens));
    let mut picker = FolderPicker::new(drive, FolderOrigin::NewBinding, Folder::root(), context);
    picker.scan_attempt = attempt;
    *binding = Some(Binding::Choose(Box::new(picker)));
    Ok(Json(json!({"status":"choose_folder"})))
}

async fn start_qr(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    let config = runtime.config();
    if config.provider() != Provider::Guangya {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "当前未启用光鸭网盘"));
    }
    let mut session = lock_binding(&user)?;
    if matches!(session.as_ref(), Some(Binding::Scan(scan)) if scan.started.elapsed() < Duration::from_secs(3))
    {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "请稍后再获取光鸭二维码",
        ));
    }
    let context = BindingContext::begin(&runtime, &config, &user)?;
    let unavailable = || {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "暂时无法生成光鸭登录二维码，请稍后重试",
        )
    };
    let login = tokio::time::timeout(
        Duration::from_secs(20),
        guangya::start_device_login(&config.guangya),
    )
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())?;
    let image = qr_image(&login.verification_uri_complete)?;
    let user_code = login.user_code.clone();
    let verification_uri = login.verification_uri.clone();
    let attempt = Some(random_key()?);
    *session = Some(Binding::Scan(Scan {
        login,
        attempt: attempt.clone(),
        started: Instant::now(),
        polled: Instant::now(),
        context,
    }));
    Ok(Json(json!({
        "image": image,
        "expires_in": QR_AGE.as_secs(),
        "attempt": attempt,
        "user_code": user_code,
        "verification_uri": verification_uri,
    })))
}

#[derive(Deserialize)]
struct PollQr {
    attempt: Option<String>,
}

async fn poll_qr(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(input): Query<PollQr>,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    let mut session = lock_binding(&user)?;
    let scan = match session.as_mut() {
        Some(Binding::Scan(scan)) if scan.attempt == input.attempt => scan,
        Some(Binding::Choose(picker))
            if matches!(picker.origin, FolderOrigin::NewBinding)
                && picker.scan_attempt == input.attempt
                && picker.opened.elapsed() < FOLDER_AGE =>
        {
            return Ok(Json(json!({"status":"choose_folder"})));
        }
        _ => return Ok(Json(json!({"status":"expired"}))),
    };
    if scan.started.elapsed() >= QR_AGE {
        *session = None;
        return Ok(Json(json!({"status":"expired"})));
    }
    if scan.polled.elapsed() < Duration::from_secs(2) {
        return Ok(Json(json!({"status":"pending"})));
    }
    let config = runtime.config();
    scan.context.check_service(&config)?;
    scan.polled = Instant::now();
    let unavailable = || ApiError::new(StatusCode::BAD_GATEWAY, "暂时无法验证光鸭登录");
    let result = match tokio::time::timeout(
        Duration::from_secs(16),
        guangya::poll_device_login(&config.guangya, &scan.login.device_code),
    )
    .await
    {
        Ok(Ok(result)) => result,
        Ok(Err(err)) => {
            tracing::warn!(%err, "Guangya device login failed");
            *session = None;
            return Ok(Json(json!({"status":"expired"})));
        }
        Err(_) => return Err(unavailable()),
    };
    let tokens = match result {
        DevicePoll::Pending => return Ok(Json(json!({"status":"pending"}))),
        DevicePoll::Ready(tokens) => tokens,
    };
    let Some(Binding::Scan(scan)) = session.take() else {
        unreachable!()
    };
    begin_folder_choice(
        &runtime,
        &config,
        &mut session,
        tokens,
        scan.context,
        scan.attempt,
    )
}

#[derive(Deserialize)]
struct PhoneInput {
    phone: String,
}

async fn send_sms(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(input): Json<PhoneInput>,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    let config = runtime.config();
    if config.provider() != Provider::Guangya {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "当前未启用光鸭网盘"));
    }
    let phone = normalize_phone(&input.phone)?;
    let mut session = lock_binding(&user)?;
    if matches!(session.as_ref(), Some(Binding::Sms(sms)) if sms.started.elapsed() < SMS_RESEND) {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "验证码发送过于频繁，请稍后再试",
        ));
    }
    let context = BindingContext::begin(&runtime, &config, &user)?;
    let unavailable = || {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "暂时无法发送光鸭验证码，请稍后重试",
        )
    };
    let challenge = tokio::time::timeout(
        Duration::from_secs(20),
        guangya::send_phone_code(&config.guangya, &phone),
    )
    .await
    .map_err(|_| unavailable())?
    .map_err(|err| {
        tracing::warn!(%err, "could not send the Guangya SMS code");
        unavailable()
    })?;
    let attempt = Some(random_key()?);
    *session = Some(Binding::Sms(Sms {
        phone,
        verification_id: challenge.verification_id,
        attempt: attempt.clone(),
        started: Instant::now(),
        context,
    }));
    Ok(Json(json!({
        "attempt": attempt,
        "expires_in": challenge.expires_in.min(SMS_AGE.as_secs()),
    })))
}

#[derive(Deserialize)]
struct SmsLogin {
    attempt: Option<String>,
    code: String,
}

async fn login_sms(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(input): Json<SmsLogin>,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    let config = runtime.config();
    if config.provider() != Provider::Guangya {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "当前未启用光鸭网盘"));
    }
    let code = input.code.trim().to_string();
    if code.is_empty() || code.len() > 12 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "请填写手机收到的验证码",
        ));
    }
    let mut session = lock_binding(&user)?;
    let (phone, verification_id, attempt, context) = match session.as_ref() {
        Some(Binding::Sms(sms))
            if sms.attempt == input.attempt && sms.started.elapsed() < SMS_AGE =>
        {
            (
                sms.phone.clone(),
                sms.verification_id.clone(),
                sms.attempt.clone(),
                sms.context.clone(),
            )
        }
        _ => {
            return Err(ApiError::new(StatusCode::GONE, "验证码已过期，请重新获取"));
        }
    };
    context.check_service(&config)?;
    let unavailable = || {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "暂时无法完成光鸭手机号登录，请稍后重试",
        )
    };
    let tokens = tokio::time::timeout(
        Duration::from_secs(20),
        guangya::signin_phone(&config.guangya, &phone, &verification_id, &code),
    )
    .await
    .map_err(|_| unavailable())?
    .map_err(|err| {
        tracing::warn!(%err, "Guangya phone login failed");
        ApiError::new(StatusCode::BAD_REQUEST, "手机号或验证码不正确，请重试")
    })?;
    begin_folder_choice(&runtime, &config, &mut session, tokens, context, attempt)
}

fn normalize_phone(input: &str) -> ApiResult<String> {
    guangya::normalize_phone(input)
        .map_err(|message| ApiError::new(StatusCode::BAD_REQUEST, message))
}

async fn folders(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    let mut binding = lock_binding(&user)?;
    let picker = picker(&mut binding)?;
    picker.context.check_service(&runtime.config())?;
    if picker.revision.is_none() {
        picker.load(picker.path.clone()).await?;
    }
    Ok(picker.view())
}

async fn open_saved_folders(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> ApiResult<StatusCode> {
    let user = require_session(&runtime, &headers)?;
    let mut binding = lock_binding(&user)?;
    let config = runtime.config();
    if config.provider() != Provider::Guangya {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "当前未启用光鸭网盘"));
    }
    let scope = config.guangya.service_scope();
    let owner = owner(&user);
    let saved = runtime
        .library()
        .personal_guangya(owner)
        .map_err(ApiError::storage)?
        .filter(|account| account.has_folder() && account.service_scope == scope)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "请先扫码绑定光鸭账号"))?;
    let drive = Arc::new(
        Guangya::personal(
            &config.guangya,
            runtime.library(),
            PersonalScope {
                owner,
                account: &saved,
            },
            config.server.url_reuse_seconds,
            config.server.url_share_limit,
            config.server.relist_guard_seconds,
        )
        .map_err(ApiError::storage)?,
    );
    let context = BindingContext {
        service_scope: scope,
        previous_revision: Some(saved.revision),
    };
    let picker = FolderPicker::new(drive, FolderOrigin::Personal, Folder::root(), context);
    *binding = Some(Binding::Choose(Box::new(picker)));
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct FolderInput {
    revision: String,
}

#[derive(Deserialize)]
struct NavigateFolder {
    revision: String,
    #[serde(flatten)]
    step: FolderStep,
}

async fn navigate_folder(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(input): Json<NavigateFolder>,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    let mut binding = lock_binding(&user)?;
    let picker = picker(&mut binding)?;
    picker.context.check_service(&runtime.config())?;
    picker.verify_revision(&input.revision)?;
    let path = picker
        .next_path(input.step)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "请从当前列表选择目录"))?;
    picker.load(path).await?;
    Ok(picker.view())
}

async fn save_folder(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(input): Json<FolderInput>,
) -> ApiResult<StatusCode> {
    let user = require_session(&runtime, &headers)?;
    let mut binding = lock_binding(&user)?;
    let picker = picker(&mut binding)?;
    picker.context.check_service(&runtime.config())?;
    picker.verify_revision(&input.revision)?;
    let folder = picker
        .path
        .iter()
        .map(|folder| folder.name.as_str())
        .collect::<Vec<_>>()
        .join(" / ");
    let folder_id = picker
        .path
        .last()
        .expect("folder path contains root")
        .id
        .clone();
    let library = runtime.library();
    let owner = owner(&user);
    let gate = Guangya::binding_gate(&library, owner).map_err(ApiError::storage)?;
    let _held = gate.lock().await;
    picker.context.check_service(&runtime.config())?;
    let previous = picker.context.previous_revision.as_deref();
    let saved = match picker.origin {
        FolderOrigin::NewBinding => {
            let (access_token, refresh_token) = picker.drive.token_snapshot();
            let account = PersonalGuangya {
                access_token,
                refresh_token,
                folder_id,
                folder_name: folder,
                updated_at: watch::now_ms(),
                revision: PersonalGuangya::new_revision().map_err(ApiError::storage)?,
                service_scope: picker.context.service_scope.clone(),
            };
            library.save_personal_guangya(owner, &user.username, previous, &account)
        }
        FolderOrigin::Personal => library.move_guangya_folder(
            owner,
            previous.expect("folder picker opened with a saved binding"),
            (&folder_id, &folder),
        ),
    }
    .map_err(ApiError::storage)?;
    *binding = None;
    if !saved {
        return Err(ApiError::new(
            StatusCode::GONE,
            "光鸭绑定已在其他会话中更改，请重新打开目录选择",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn unbind(State(runtime): State<Arc<Runtime>>, headers: HeaderMap) -> ApiResult<StatusCode> {
    let user = require_session(&runtime, &headers)?;
    let mut binding = lock_binding(&user)?;
    let owner = owner(&user);
    let library = runtime.library();
    let gate = Guangya::binding_gate(&library, owner).map_err(ApiError::storage)?;
    let _held = gate.lock().await;
    library
        .remove_personal_guangya(owner)
        .map_err(ApiError::storage)?;
    *binding = None;
    Ok(StatusCode::NO_CONTENT)
}

fn qr_image(url: &str) -> ApiResult<String> {
    guangya::qr_data_url(url)
        .map_err(|message| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_view_only_exposes_names_and_navigation_requires_the_current_listing() {
        let library = crate::library::Library::memory(0).unwrap();
        let config = crate::config::Guangya::default();
        let drive = Arc::new(Guangya::new(&config, Arc::new(library), 60, 2, 0));
        let context = BindingContext {
            service_scope: config.service_scope(),
            previous_revision: None,
        };
        let mut picker =
            FolderPicker::new(drive, FolderOrigin::NewBinding, Folder::root(), context);
        picker.children.push(Folder {
            id: "folder-1".into(),
            name: "电影".into(),
        });
        picker.revision = Some("current-listing".into());

        let view = picker.view().0;
        assert_eq!(
            view,
            json!({"path":["根目录"], "folders":["电影"], "revision":"current-listing"})
        );
        let input: NavigateFolder = serde_json::from_value(json!({
            "revision": "current-listing", "kind": "child", "index": 0
        }))
        .unwrap();
        picker.verify_revision(&input.revision).unwrap();
        let child_path = picker.next_path(input.step).unwrap();
        assert_eq!(child_path.last().unwrap().id, "folder-1");
        assert!(picker.next_path(FolderStep::Child(1)).is_none());
        assert_eq!(
            picker.verify_revision("old-listing").unwrap_err().status,
            StatusCode::CONFLICT
        );
        picker.path = child_path;
        assert_eq!(picker.next_path(FolderStep::Ancestor(0)).unwrap().len(), 1);
        assert!(picker.next_path(FolderStep::Ancestor(2)).is_none());
    }
}
