use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{ApiResult, Session, fail, random_key, require_session, storage_error};
use crate::admin::Runtime;
use crate::portal_store::Personal115;

const QR_AGE: Duration = Duration::from_secs(180);
const DEFAULT_QR_PLATFORM: &str = "web";
const FOLDER_AGE: Duration = Duration::from_secs(10 * 60);

pub(super) struct Qr {
    uid: String,
    sign: String,
    platform: &'static str,
    attempt: Option<String>,
    started: Instant,
    polled: Instant,
    client: driver115::Client,
}

pub(super) enum Binding {
    Scan(Qr),
    Choose(Box<FolderPicker>),
}

#[derive(Clone)]
struct Folder {
    id: String,
    name: String,
}

pub(super) struct FolderPicker {
    client: driver115::Client,
    origin: FolderOrigin,
    scan_attempt: Option<String>,
    opened: Instant,
    path: Vec<Folder>,
    children: Vec<Folder>,
    revision: Option<String>,
}

enum FolderOrigin {
    Scan,
    Personal(Personal115),
    Assigned(String),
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
    fn new(client: driver115::Client, origin: FolderOrigin, root: Folder) -> Self {
        Self {
            client,
            origin,
            scan_attempt: None,
            opened: Instant::now(),
            path: vec![root],
            children: Vec::new(),
            revision: None,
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
            fail(
                StatusCode::BAD_GATEWAY,
                match self.origin {
                    FolderOrigin::Assigned(_) => "无法读取 115 目录。请重试，或联系管理员检查账号",
                    _ => "无法读取 115 目录。请重试，或重新扫码更新登录状态",
                },
            )
        };
        let entries = tokio::time::timeout(
            Duration::from_secs(20),
            driver115::driver::list_files(&self.client, cid),
        )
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
        children.sort_by(|a, b| a.name.cmp(&b.name));
        let revision = random_key()?;
        self.path = path;
        self.children = children;
        self.revision = Some(revision);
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

fn root_folder(cid: &str) -> Folder {
    Folder {
        id: cid.into(),
        name: if cid == "0" {
            "根目录"
        } else {
            "默认播放目录"
        }
        .into(),
    }
}

pub(super) fn profile(runtime: &Runtime, user: &Session) -> ApiResult<Option<Value>> {
    let library = runtime.library();
    if let Some(profile) = library
        .personal_account(&user.server, &user.id)
        .map_err(storage_error)?
    {
        let folder = if !profile.folder.is_empty() {
            profile.folder.as_str()
        } else if profile.cid == "0" {
            "根目录"
        } else {
            "已保存目录"
        };
        return Ok(Some(json!({"folder": folder, "source": "personal"})));
    }
    let config = runtime.config();
    let Some((account, scope)) = user.assigned_115(&config) else {
        return Ok(None);
    };
    let folder = library
        .assigned_folder(&user.server, &user.id, &scope)
        .map_err(storage_error)?
        .map_or_else(
            || root_folder(account.target_cid.trim()).name,
            |(_, name)| name,
        );
    Ok(Some(json!({"folder": folder, "source": "assigned"})))
}

pub(super) fn routes() -> Router<Arc<Runtime>> {
    Router::new()
        .route("/api/portal/115", delete(unbind))
        .route("/api/portal/115/qr", post(start_qr))
        .route("/api/portal/115/qr/poll", post(poll_qr))
        .route(
            "/api/portal/115/folders",
            get(folders).post(navigate_folder),
        )
        .route("/api/portal/115/folders/open", post(open_saved_folders))
        .route("/api/portal/115/folders/save", post(save_folder))
}

async fn unbind(State(runtime): State<Arc<Runtime>>, headers: HeaderMap) -> ApiResult<StatusCode> {
    let user = require_session(&runtime, &headers)?;
    let mut binding = lock_binding(&user)?;
    runtime
        .library()
        .remove_personal_account(&user.server, &user.id)
        .map_err(storage_error)?;
    *binding = None;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct StartQr {
    platform: Option<String>,
}

impl StartQr {
    fn platform(&self) -> ApiResult<&'static str> {
        let platform = self.platform.as_deref().unwrap_or(DEFAULT_QR_PLATFORM);
        driver115::driver::qr_clients()
            .iter()
            .copied()
            .find(|&client| client == platform)
            .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "请选择支持的 115 登录端"))
    }
}

async fn start_qr(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Query(input): Query<StartQr>,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    let platform = input.platform()?;
    let mut session = lock_binding(&user)?;
    if matches!(session.as_ref(), Some(Binding::Scan(qr)) if qr.started.elapsed() < Duration::from_secs(3))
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
        driver115::driver::qr_start_with(&client, platform),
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
    // A page opened before the platform selector still uses the original web flow.
    let attempt = input.platform.is_some().then(random_key).transpose()?;
    *session = Some(Binding::Scan(Qr {
        uid: field("uid")?.into(),
        sign: field("sign")?.into(),
        platform,
        attempt: attempt.clone(),
        client,
        started: Instant::now(),
        polled: Instant::now(),
    }));
    Ok(Json(
        json!({"image": image, "expires_in": QR_AGE.as_secs(), "platform": platform, "attempt": attempt}),
    ))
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
    let qr = match session.as_mut() {
        Some(Binding::Scan(qr)) if qr.attempt == input.attempt => qr,
        Some(Binding::Choose(picker))
            if matches!(picker.origin, FolderOrigin::Scan)
                && picker.scan_attempt == input.attempt
                && picker.opened.elapsed() < FOLDER_AGE =>
        {
            return Ok(Json(json!({"status":"choose_folder"})));
        }
        _ => return Ok(Json(json!({"status":"expired"}))),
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
            driver115::driver::qr_poll_with(&qr.client, &qr.uid, &qr.sign, qr.platform),
        )
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
        if reply["confirmed"] != true {
            return Ok(Json(json!({"status":"pending"})));
        }
    }
    if let Err(error) = playback_cookie(&runtime, &qr.client) {
        *session = None;
        return Err(error);
    }
    let Some(Binding::Scan(qr)) = session.take() else {
        unreachable!()
    };
    let mut picker = FolderPicker::new(qr.client, FolderOrigin::Scan, root_folder("0"));
    picker.scan_attempt = qr.attempt;
    *session = Some(Binding::Choose(Box::new(picker)));
    Ok(Json(json!({"status":"choose_folder"})))
}

fn playback_cookie(runtime: &Runtime, client: &driver115::Client) -> ApiResult<String> {
    let unavailable = || fail(StatusCode::BAD_GATEWAY, "115 尚未返回可用账号，请重新扫码");
    let cookie = driver115::driver::cookie(client).map_err(|_| unavailable())?;
    let destination = driver115::driver::user_id_from_cookie(&cookie).ok_or_else(unavailable)?;
    let source = driver115::driver::user_id_from_cookie(&runtime.config().p115.cookie);
    if source.as_deref() == Some(destination.as_str()) {
        return Err(fail(StatusCode::BAD_REQUEST, "请使用自己的 115 播放账号"));
    }
    Ok(cookie)
}

fn lock_binding(user: &Session) -> ApiResult<tokio::sync::MutexGuard<'_, Option<Binding>>> {
    user.binding
        .try_lock()
        .map_err(|_| fail(StatusCode::CONFLICT, "正在处理 115 绑定，请稍后再试"))
}

fn picker<'a>(
    binding: &'a mut Option<Binding>,
    runtime: &Runtime,
    user: &Session,
) -> ApiResult<&'a mut FolderPicker> {
    let Some(Binding::Choose(picker)) = binding else {
        return Err(fail(StatusCode::GONE, "本次选目录已过期，请重新开始"));
    };
    if picker.opened.elapsed() >= FOLDER_AGE {
        return Err(fail(StatusCode::GONE, "本次选目录已过期，请重新开始"));
    }
    if let FolderOrigin::Assigned(scope) = &picker.origin {
        let config = runtime.config();
        let cookie = driver115::driver::cookie(&picker.client).ok();
        if !user
            .assigned_115(&config)
            .is_some_and(|(account, current)| {
                &current == scope && cookie.as_deref() == Some(account.cookie.trim())
            })
        {
            return Err(fail(
                StatusCode::GONE,
                "管理员已更新播放账号，请重新打开目录选择",
            ));
        }
    }
    Ok(picker)
}

async fn folders(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    let mut binding = lock_binding(&user)?;
    let picker = picker(&mut binding, &runtime, &user)?;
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
    let saved = runtime
        .library()
        .personal_account(&user.server, &user.id)
        .map_err(storage_error)?;
    let picker = if let Some(saved) = saved {
        let client = driver115::Client::new(&saved.cookie);
        playback_cookie(&runtime, &client)?;
        FolderPicker::new(client, FolderOrigin::Personal(saved), root_folder("0"))
    } else {
        let config = runtime.config();
        let (account, scope) = user
            .assigned_115(&config)
            .ok_or_else(|| fail(StatusCode::NOT_FOUND, "请先扫码绑定 115 账号"))?;
        FolderPicker::new(
            driver115::Client::new(&account.cookie),
            FolderOrigin::Assigned(scope),
            root_folder(account.target_cid.trim()),
        )
    };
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

fn verify_revision(picker: &FolderPicker, revision: &str) -> ApiResult<()> {
    if picker.revision.as_deref() == Some(revision) {
        Ok(())
    } else {
        Err(fail(StatusCode::CONFLICT, "目录列表已更新，请重新选择"))
    }
}

async fn navigate_folder(
    State(runtime): State<Arc<Runtime>>,
    headers: HeaderMap,
    Json(input): Json<NavigateFolder>,
) -> ApiResult<Json<Value>> {
    let user = require_session(&runtime, &headers)?;
    let mut binding = lock_binding(&user)?;
    let picker = picker(&mut binding, &runtime, &user)?;
    verify_revision(picker, &input.revision)?;
    let path = picker
        .next_path(input.step)
        .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "请从当前列表选择目录"))?;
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
    let picker = picker(&mut binding, &runtime, &user)?;
    verify_revision(picker, &input.revision)?;
    let folder = picker
        .path
        .iter()
        .map(|folder| folder.name.as_str())
        .collect::<Vec<_>>()
        .join(" / ");
    let cid = &picker.path.last().expect("folder path contains root").id;
    let library = runtime.library();
    let saved = if let FolderOrigin::Assigned(scope) = &picker.origin {
        library
            .save_assigned_folder(&user.server, &user.id, scope, cid, &folder)
            .map_err(storage_error)?;
        true
    } else {
        let previous = match &picker.origin {
            FolderOrigin::Personal(saved) => Some(saved),
            _ => None,
        };
        let account = Personal115 {
            cookie: playback_cookie(&runtime, &picker.client)?,
            cid: cid.clone(),
            folder,
        };
        library
            .save_personal_account(&user.server, &user.id, &account, previous)
            .map_err(storage_error)?
    };
    *binding = None;
    if !saved {
        return Err(fail(
            StatusCode::GONE,
            "绑定已在其他会话中更改，请重新打开目录选择",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assigned_folder_selection_only_follows_its_owner_and_assignment() {
        use crate::config::{EmbyServer, User115};
        use crate::library::Library;

        let library = Library::memory(0).unwrap();
        let server = EmbyServer::default();
        let mut account = User115 {
            cookie: "UID=123_R2_stamp".into(),
            target_cid: "11".into(),
            ..User115::default()
        };
        let scope = server.assigned_folder_scope(&account).unwrap();
        library
            .save_assigned_folder(&server.host, "alice", &scope, "22", "默认播放目录 / 动画")
            .unwrap();
        assert_eq!(
            library
                .assigned_folder(&server.host, "alice", &scope)
                .unwrap()
                .unwrap()
                .0,
            "22"
        );
        assert_eq!(
            library
                .assigned_folder(&server.host, "bob", &scope)
                .unwrap(),
            None
        );

        account.cookie = "UID=123_R2_new_stamp".into();
        assert_eq!(server.assigned_folder_scope(&account).unwrap(), scope);
        account.target_cid = "33".into();
        let changed = server.assigned_folder_scope(&account).unwrap();
        assert_eq!(
            library
                .assigned_folder(&server.host, "alice", &changed)
                .unwrap(),
            None
        );
        account.cookie = "UID=456_R2_stamp".into();
        account.target_cid = "11".into();
        let changed = server.assigned_folder_scope(&account).unwrap();
        assert_eq!(
            library
                .assigned_folder(&server.host, "alice", &changed)
                .unwrap(),
            None
        );
    }
    use crate::library::Library;

    #[test]
    fn folder_view_only_exposes_names_and_navigation_requires_the_current_listing() {
        let mut picker = FolderPicker::new(
            driver115::Client::new(""),
            FolderOrigin::Scan,
            root_folder("0"),
        );
        picker.children.push(Folder {
            id: "541298741506".into(),
            name: "最爱".into(),
        });
        picker.revision = Some("current-listing".into());

        let view = picker.view().0;
        assert_eq!(
            view,
            json!({"path":["根目录"], "folders":["最爱"], "revision":"current-listing"})
        );
        let input: NavigateFolder = serde_json::from_value(json!({
            "revision": "current-listing", "kind": "child", "index": 0
        }))
        .unwrap();
        verify_revision(&picker, &input.revision).unwrap();
        let child_path = picker.next_path(input.step).unwrap();
        assert_eq!(child_path.last().unwrap().id, "541298741506");
        assert!(picker.next_path(FolderStep::Child(1)).is_none());
        assert_eq!(
            verify_revision(&picker, "old-listing").unwrap_err().0,
            StatusCode::CONFLICT
        );
        picker.path = child_path;
        assert_eq!(picker.next_path(FolderStep::Ancestor(0)).unwrap().len(), 1);
        assert!(picker.next_path(FolderStep::Ancestor(2)).is_none());
    }

    #[test]
    fn a_folder_change_cannot_restore_a_binding_removed_in_another_session() {
        let library = Library::memory(0).unwrap();
        let original = Personal115 {
            cookie: "test-cookie".into(),
            cid: "0".into(),
            folder: "根目录".into(),
        };
        let moved = Personal115 {
            cid: "1".into(),
            folder: "根目录 / 电影".into(),
            ..original.clone()
        };
        assert!(
            library
                .save_personal_account("media", "alice", &original, None)
                .unwrap()
        );
        assert!(
            library
                .save_personal_account("media", "alice", &moved, Some(&original))
                .unwrap()
        );
        assert!(
            !library
                .save_personal_account("media", "alice", &original, Some(&original))
                .unwrap()
        );
        assert_eq!(
            library
                .personal_account("media", "alice")
                .unwrap()
                .unwrap()
                .folder,
            moved.folder
        );
        library.remove_personal_account("media", "alice").unwrap();
        assert!(
            !library
                .save_personal_account("media", "alice", &moved, Some(&moved))
                .unwrap()
        );
        assert!(
            library
                .personal_account("media", "alice")
                .unwrap()
                .is_none()
        );
    }
}
