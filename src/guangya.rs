//! Guangya (光鸭网盘) over its HTTP API.
//!
//! The shape is close to 115: list a folder once, keep the tree in SQLite, and
//! exchange a file id for a signed URL when a player asks. The source account
//! is configured by the administrator; portal users may bind their own account
//! and a playback is then served from a flash transfer into their folder.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Serialize;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tokio::sync::Mutex as AsyncMutex;

use crate::cache::Redirects;
use crate::config::Guangya as GuangyaConfig;
use crate::library::{Entry, FileId, Library, Node, ROOT, Stats};
use crate::mapping::{Kind, Target};
use crate::metrics;
use crate::portal_store::{GuangyaCopy, GuangyaOwner, PersonalGuangya};
use crate::resolver::{Resolver, Viewer};

const PAGE_SIZE: usize = 1000;
const FLASH_POLLS: usize = 20;
const FLASH_POLL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Default, Clone, PartialEq, Eq)]
struct Tokens {
    access: String,
    refresh: String,
}

#[derive(Debug, Clone)]
enum TokenStore {
    Admin {
        seed: String,
    },
    Personal {
        server: String,
        user_id: String,
        revision: String,
    },
    Pending,
}

impl TokenStore {
    fn refresh_key(&self) -> Option<String> {
        match self {
            Self::Admin { .. } => Some("source:guangya".into()),
            Self::Personal {
                server, user_id, ..
            } => Some(Self::personal_refresh_key(GuangyaOwner { server, user_id })),
            Self::Pending => None,
        }
    }

    fn personal_refresh_key(owner: GuangyaOwner<'_>) -> String {
        json!(["refresh", owner.server, owner.user_id]).to_string()
    }
}

/// The result of asking Guangya for a device login code.
#[derive(Debug, Clone, Serialize)]
pub struct DeviceLogin {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// One poll of a device login. `Pending` means the user has not confirmed yet.
#[derive(Debug)]
pub enum DevicePoll {
    Pending,
    Ready(LoginTokens),
}

/// Tokens returned by a successful device or phone login.
#[derive(Debug, Clone)]
pub struct LoginTokens {
    pub access: String,
    pub refresh: String,
}

/// The server-side state for a phone login that is waiting for its SMS code.
#[derive(Debug)]
pub struct PhoneChallenge {
    pub verification_id: String,
    pub expires_in: u64,
}

/// A file as the source account reports it, including the hashes a flash
/// transfer needs.
#[derive(Debug, Clone)]
pub struct SourceFile {
    pub id: String,
    pub name: String,
    pub size: i64,
    pub md5: String,
    pub gcid: String,
}

/// The portal user whose own Guangya account should receive flash transfers.
pub(crate) struct PersonalScope<'a> {
    pub owner: GuangyaOwner<'a>,
    pub account: &'a PersonalGuangya,
}

pub struct Guangya {
    client: reqwest::Client,
    api: String,
    account_api: String,
    client_id: String,
    ua: String,
    device_id: String,
    store: TokenStore,
    source_scope: Option<String>,
    tokens: Mutex<Tokens>,
    refresh_gate: AsyncMutex<()>,
    library: Arc<Library>,
    urls: Redirects,
    gates: Mutex<HashMap<i64, Arc<AsyncMutex<()>>>>,
    guard: u64,
}

impl Guangya {
    pub fn new(
        config: &GuangyaConfig,
        library: Arc<Library>,
        reuse_secs: u64,
        share_limit: usize,
        guard: u64,
    ) -> Self {
        let access = clean_token(&config.access_token);
        let refresh = clean_token(&config.refresh_token);
        let seed = config.source_index_scope();
        let stored = if access.is_empty() && refresh.is_empty() {
            None
        } else {
            library
                .drive_tokens("guangya", &seed)
                .ok()
                .flatten()
                .or_else(|| {
                    if config.service_scope() != GuangyaConfig::default().service_scope() {
                        return None;
                    }
                    // Old databases used a token-only seed. Keep rotated credentials
                    // for the default service when upgrading those configurations.
                    library
                        .drive_tokens("guangya", &token_seed(&access, &refresh))
                        .ok()
                        .flatten()
                })
        };
        let tokens = stored
            .map(|(access, refresh)| Tokens { access, refresh })
            .unwrap_or(Tokens { access, refresh });
        Self::build(
            config,
            library,
            TokenStore::Admin { seed },
            tokens,
            reuse_secs,
            share_limit,
            guard,
        )
    }

    /// A client for one portal user's own Guangya account.
    pub(crate) fn personal(
        config: &GuangyaConfig,
        library: Arc<Library>,
        scope: PersonalScope<'_>,
        reuse_secs: u64,
        share_limit: usize,
        guard: u64,
    ) -> Result<Self, String> {
        if scope.account.service_scope != config.service_scope() {
            return Err("光鸭服务配置已变更，请重新绑定网盘".into());
        }
        let tokens = Tokens {
            access: clean_token(&scope.account.access_token),
            refresh: clean_token(&scope.account.refresh_token),
        };
        Ok(Self::build(
            config,
            library,
            TokenStore::Personal {
                server: scope.owner.server.to_string(),
                user_id: scope.owner.user_id.to_string(),
                revision: scope.account.revision.clone(),
            },
            tokens,
            reuse_secs,
            share_limit,
            guard,
        ))
    }

    pub(crate) fn pending(
        config: &GuangyaConfig,
        library: Arc<Library>,
        tokens: LoginTokens,
    ) -> Self {
        Self::build(
            config,
            library,
            TokenStore::Pending,
            Tokens {
                access: clean_token(&tokens.access),
                refresh: clean_token(&tokens.refresh),
            },
            1,
            1,
            0,
        )
    }

    pub(crate) fn binding_gate(
        library: &Library,
        owner: GuangyaOwner<'_>,
    ) -> Result<Arc<AsyncMutex<()>>, String> {
        library.guangya_gate(TokenStore::personal_refresh_key(owner))
    }

    pub(crate) fn with_source_scope(mut self, scope: &str) -> Self {
        self.source_scope = Some(scope.to_string());
        self
    }

    fn build(
        config: &GuangyaConfig,
        library: Arc<Library>,
        store: TokenStore,
        tokens: Tokens,
        reuse_secs: u64,
        share_limit: usize,
        guard: u64,
    ) -> Self {
        let device_id = match &store {
            TokenStore::Admin { .. } => {
                let seed = token_seed(
                    &clean_token(&config.access_token),
                    &clean_token(&config.refresh_token),
                );
                format!("{:x}", Sha1::digest(seed.as_bytes()))
                    .chars()
                    .take(32)
                    .collect()
            }
            TokenStore::Personal { .. } | TokenStore::Pending => auth_device_id(config),
        };
        let timeout = request_timeout(config.timeout);
        Self {
            client: reqwest::Client::builder()
                .timeout(timeout)
                .build()
                .unwrap_or_default(),
            api: config.api.trim().trim_end_matches('/').to_string(),
            account_api: config.account_api.trim().trim_end_matches('/').to_string(),
            client_id: config.client_id.trim().to_string(),
            ua: config.user_agent.clone(),
            device_id,
            store,
            source_scope: None,
            tokens: Mutex::new(tokens),
            refresh_gate: AsyncMutex::new(()),
            library,
            urls: Redirects::new(reuse_secs, share_limit, 4096),
            gates: Mutex::new(HashMap::new()),
            guard,
        }
    }

    pub fn library(&self) -> &Arc<Library> {
        &self.library
    }

    pub fn clear(&self) {
        self.urls.clear();
    }

    pub fn clear_index(&self) {
        let _ = self
            .library
            .clear_source_index(self.source_scope.as_deref());
    }

    pub fn token_snapshot(&self) -> (String, String) {
        self.tokens
            .lock()
            .map(|tokens| (tokens.access.clone(), tokens.refresh.clone()))
            .unwrap_or_default()
    }

    /// Refresh this account's token pair if it has a refresh token.
    pub async fn refresh_now(&self) -> Result<(), String> {
        let observed = self.current_tokens()?;
        if !observed.refresh.is_empty() {
            self.refresh_token(observed).await
        } else {
            Ok(())
        }
    }

    /// Confirm the source account can list its root.
    pub async fn test(&self) -> Value {
        match self.list_dir("").await {
            Ok(items) => {
                let roots: Vec<String> = items
                    .iter()
                    .filter(|item| item.is_dir)
                    .take(8)
                    .map(|item| item.name.clone())
                    .collect();
                json!({"ok": true, "roots": roots})
            }
            Err(err) => json!({"ok": false, "error": err}),
        }
    }

    /// Resolve a media path through the administrator's source index.
    pub async fn resolve(
        &self,
        target: &Target,
        user_agent: &str,
        fresh: bool,
    ) -> Result<String, String> {
        match target.kind {
            Kind::Http => Ok(target.value.clone()),
            Kind::Local => Err("local paths are served by the proxy".into()),
            Kind::Pickcode => {
                let file = FileId {
                    id: target.value.clone(),
                    pickcode: String::new(),
                };
                self.link(&target.value, &file, user_agent, fresh).await
            }
            Kind::Path => {
                let file = self.lookup(&target.value).await?;
                self.link(&target.value, &file, user_agent, fresh).await
            }
        }
    }

    async fn link(
        &self,
        key: &str,
        file: &FileId,
        ua: &str,
        fresh: bool,
    ) -> Result<String, String> {
        let ua = if ua.is_empty() { self.ua.as_str() } else { ua };
        if !fresh && let Some(url) = self.urls.reuse(key, ua, "") {
            return Ok(url);
        }
        match self.mint(file).await {
            Ok(url) => {
                self.urls.put(key, ua, "", &url);
                Ok(url)
            }
            Err(err) => {
                if let Some(fresher) = self.refresh_path(key).await?
                    && fresher != *file
                {
                    metrics::add(&metrics::REFRESHES);
                    let url = self.mint(&fresher).await?;
                    self.urls.put(key, ua, "", &url);
                    return Ok(url);
                }
                Err(err)
            }
        }
    }

    pub async fn lookup(&self, path: &str) -> Result<FileId, String> {
        self.library
            .check_source_scope(self.source_scope.as_deref())?;
        let result = self.lookup_path(path).await;
        self.library
            .check_source_scope(self.source_scope.as_deref())?;
        result
    }

    async fn lookup_path(&self, path: &str) -> Result<FileId, String> {
        if let Some(node) = self.library.find(path)?
            && !node.is_dir
            && node.cid.is_some()
        {
            metrics::add(&metrics::INDEX_HITS);
            return Ok(file_from_node(&node));
        }

        let segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        if segments.is_empty() {
            return Err("路径是空的".into());
        }
        let mut parent = ROOT;
        for (index, segment) in segments.iter().enumerate() {
            let last = index + 1 == segments.len();
            let mut node = match self.child_or_list(parent, segment).await? {
                Some(node) => node,
                None => return Err(format!("光鸭里没有 {segment:?}")),
            };
            if last && !node.is_dir && node.cid.is_none() {
                node = self
                    .refresh_child(parent, segment)
                    .await?
                    .ok_or_else(|| format!("光鸭没有给出 {path:?} 的文件 ID"))?;
            }
            if last {
                if node.is_dir {
                    return Err(format!("{path:?} 是目录，不是文件"));
                }
                if node.cid.is_none() {
                    return Err(format!("光鸭没有给出 {path:?} 的文件 ID"));
                }
                return Ok(file_from_node(&node));
            }
            parent = node.row;
        }
        Err(format!("{path:?} 解析不到文件"))
    }

    async fn child_or_list(&self, parent: i64, name: &str) -> Result<Option<Node>, String> {
        if let Some(node) = self.library.child(parent, name)? {
            return Ok(Some(node));
        }
        if self.library.listed(parent) {
            return self.refresh_child(parent, name).await;
        }
        self.list_once(parent).await?;
        self.library.child(parent, name)
    }

    async fn refresh_child(&self, parent: i64, name: &str) -> Result<Option<Node>, String> {
        if self.library.absent_recently(parent, self.guard) {
            metrics::add(&metrics::ABSENT_HITS);
            return Ok(None);
        }
        self.list_force(parent).await?;
        let found = self.library.child(parent, name)?;
        if found.is_none() {
            self.library
                .mark_source_absent(self.source_scope.as_deref(), parent)?;
        }
        Ok(found)
    }

    async fn list_once(&self, parent: i64) -> Result<(), String> {
        if self.library.listed(parent) {
            metrics::add(&metrics::LISTING_HITS);
            return Ok(());
        }
        self.list_force(parent).await
    }

    async fn list_force(&self, parent: i64) -> Result<(), String> {
        let gate = {
            let mut gates = self.gates.lock().map_err(|_| "门闩被锁死".to_string())?;
            gates
                .entry(parent)
                .or_insert_with(|| Arc::new(AsyncMutex::new(())))
                .clone()
        };
        let _held = gate.lock().await;
        self.library
            .check_source_scope(self.source_scope.as_deref())?;
        let cid = if parent == ROOT {
            String::new()
        } else {
            self.library.listing_id(parent)
        };
        metrics::add(&metrics::LISTINGS);
        let items = self.list_dir(&cid).await?;
        self.library
            .store_source_entries(self.source_scope.as_deref(), parent, &cid, &items)
    }

    pub async fn list_dir(&self, parent: &str) -> Result<Vec<Entry>, String> {
        let mut entries = Vec::new();
        // Guangya paginates on `pageIndex`; a bare `page` makes the server
        // answer with a total but no rows.
        let mut page = 1u64;
        loop {
            let body = json!({
                "parentId": parent,
                "pageIndex": page,
                "pageSize": PAGE_SIZE,
                "orderBy": 0,
                "sortType": 0,
                "fileTypes": [],
            });
            let value = self
                .post("/userres/v1/file/get_file_list", &body, true)
                .await?;
            ensure_ok(&value)?;
            let data = &value["data"];
            let list = data["list"].as_array().cloned().unwrap_or_default();
            let total = data["total"].as_u64().unwrap_or(0);
            entries.extend(list.iter().filter_map(entry_from_json));
            page += 1;
            if list.len() < PAGE_SIZE || (total > 0 && entries.len() as u64 >= total) {
                break;
            }
        }
        Ok(entries)
    }

    /// Fetch the hashes the resource center uses for an instant transfer.
    pub async fn file_detail(&self, file_id: &str) -> Result<SourceFile, String> {
        let body = json!({"fileId": file_id});
        let value = self
            .post("/userres/v1/file/get_file_detail", &body, true)
            .await?;
        ensure_ok(&value)?;
        let info = &value["data"]["fileInfo"];
        let name = text(info, &["fileName", "file_name", "name"])
            .ok_or_else(|| "光鸭没有返回文件名".to_string())?;
        let size = number(&info["fileSize"])
            .or_else(|| number(&info["size"]))
            .ok_or_else(|| "光鸭没有返回文件大小".to_string())?;
        let gcid = text(info, &["gcid", "GCID"])
            .or_else(|| {
                value["data"]["videoResource"]
                    .as_array()
                    .and_then(|items| items.first())
                    .and_then(|item| text(item, &["gcid", "GCID"]))
            })
            .unwrap_or_default();
        Ok(SourceFile {
            id: file_id.to_string(),
            name,
            size,
            md5: text(info, &["md5", "MD5"]).unwrap_or_default(),
            gcid,
        })
    }

    /// Find a file the user already has in a folder.
    pub async fn find_entry(
        &self,
        parent: &str,
        name: &str,
        size: i64,
    ) -> Result<Option<Entry>, String> {
        Ok(self
            .list_dir(parent)
            .await?
            .into_iter()
            .find(|entry| !entry.is_dir && entry.size == size && same_name(&entry.name, name)))
    }

    /// Create a server-side copy in the user's folder through the resource
    /// center. Guangya returns code 156 when the file was already reusable;
    /// otherwise the task must be checked and polled for its file id.
    pub async fn flash(
        &self,
        source: &SourceFile,
        parent: &str,
        md5: &str,
    ) -> Result<String, String> {
        let md5 = md5.to_string();
        let mut value = self.request_flash(source, parent, &md5).await?;
        let mut code = value["code"].as_i64().unwrap_or(0);
        if code != 0 && code != 156 && !md5.is_empty() {
            // Some accounts report a different MD5 encoding in file details.
            // Retrying without it still lets the resource center answer with
            // its own GCID, which is all the flash check needs.
            value = self.request_flash(source, parent, "").await?;
            code = value["code"].as_i64().unwrap_or(0);
        }
        if code == 156 {
            if let Some(id) = file_id_in(&value) {
                return Ok(id);
            }
            // "上传已完成" still carries the upload task. The task response
            // contains the file id, so poll it before falling back to a
            // directory lookup.
            if let Some(task) = task_id_in(&value)
                && let Ok(id) = self.wait_task(&task).await
            {
                return Ok(id);
            }
            for _ in 0..20 {
                if let Some(entry) = self.find_entry(parent, &source.name, source.size).await? {
                    return Ok(entry.id);
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            return Err("光鸭秒传成功，但还没有返回文件 ID".into());
        }
        if code != 0 {
            return Err(api_error(&value));
        }
        if let Some(message) = value["msg"]
            .as_str()
            .map(str::trim)
            .filter(|message| !message.is_empty() && *message != "success")
        {
            return Err(format!("光鸭: {message}"));
        }
        if let Some(id) = file_id_in(&value) {
            return Ok(id);
        }
        let data = &value["data"];
        let task = text(data, &["taskId", "task_id"]).ok_or_else(|| api_error(&value))?;
        let gcid = text(data, &["gcid", "GCID"])
            .filter(|gcid| !gcid.is_empty())
            .unwrap_or_else(|| source.gcid.clone());
        if gcid.is_empty() {
            return Err("光鸭没有返回秒传所需的 gcid".into());
        }
        let check = self
            .post(
                "/userres/v1/check_can_flash_upload",
                &json!({"taskId": task, "gcid": gcid}),
                true,
            )
            .await?;
        ensure_ok(&check)?;
        let can_flash = check["data"]["canFlashUpload"]
            .as_bool()
            .or_else(|| {
                check["data"]["canFlashUpload"]
                    .as_i64()
                    .map(|value| value == 1)
            })
            .unwrap_or(false);
        if !can_flash {
            // The resource center may finish the transfer asynchronously and
            // still answer the check with a bare success. Give the file a
            // short window to appear before treating the transfer as failed.
            for _ in 0..20 {
                if let Some(entry) = self.find_entry(parent, &source.name, source.size).await? {
                    return Ok(entry.id);
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            return Err("光鸭资源中心没有这个文件，无法秒传到个人账号".into());
        }
        match self.wait_task(&task).await {
            Ok(id) => Ok(id),
            Err(err) => {
                if let Some(entry) = self.find_entry(parent, &source.name, source.size).await? {
                    Ok(entry.id)
                } else {
                    Err(err)
                }
            }
        }
    }

    async fn request_flash(
        &self,
        source: &SourceFile,
        parent: &str,
        md5: &str,
    ) -> Result<Value, String> {
        let mut res = serde_json::Map::new();
        res.insert("fileSize".into(), json!(source.size));
        if !md5.is_empty() {
            res.insert("md5".into(), json!(md5));
        }
        if !source.gcid.is_empty() {
            res.insert("gcid".into(), json!(source.gcid));
        }
        self.post(
            "/userres/v1/get_res_center_token",
            &json!({
                "res": res,
                "name": source.name,
                "parentId": parent,
                "capacity": 2,
            }),
            true,
        )
        .await
    }

    /// Read the multipart MD5 prefix from the object's ETag. Guangya's file
    /// detail omits MD5 for files imported from another cloud, but the CDN
    /// still exposes this value and the resource center accepts it.
    /// Read the multipart MD5 prefix from the object's ETag. Guangya's file
    /// detail omits MD5 for files imported from another cloud, but the
    /// resource center accepts the ETag prefix together with the GCID.
    pub(crate) async fn md5_hint(&self, file_id: &str) -> Result<String, String> {
        let url = self
            .mint(&FileId {
                id: file_id.to_string(),
                pickcode: String::new(),
            })
            .await?;
        let response = self
            .client
            .get(url)
            .header("Range", "bytes=0-0")
            .send()
            .await
            .map_err(|err| format!("光鸭读取文件摘要失败: {err}"))?;
        let etag = response
            .headers()
            .get("etag")
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| "光鸭文件没有 ETag".to_string())?;
        let digest = etag
            .trim()
            .trim_matches('"')
            .split('-')
            .next()
            .unwrap_or("")
            .to_string();
        if digest.len() == 32 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            Ok(digest)
        } else {
            Err("光鸭文件 ETag 不是 MD5".into())
        }
    }

    async fn wait_task(&self, task: &str) -> Result<String, String> {
        for _ in 0..FLASH_POLLS {
            let value = self
                .post(
                    "/userres/v1/file/get_info_by_task_id",
                    &json!({"taskId": task}),
                    true,
                )
                .await?;
            if let Some(id) = file_id_in(&value) {
                return Ok(id);
            }
            let code = value["code"].as_i64().unwrap_or(0);
            let message = value["msg"].as_str().unwrap_or("").trim();
            if code != 0 && code != 147 && message != "文件上传中" {
                return Err(api_error(&value));
            }
            tokio::time::sleep(FLASH_POLL_INTERVAL).await;
        }
        Err("光鸭秒传任务还没有完成，请稍后重试".into())
    }

    /// Mint a link for a file id using this account's token, with a short URL
    /// reuse window. The user client owns its own cache, so users cannot see
    /// each other's links.
    pub async fn mint_id(
        &self,
        key: &str,
        id: &str,
        gcid: &str,
        ua: &str,
        fresh: bool,
    ) -> Result<String, String> {
        let ua = if ua.is_empty() { self.ua.as_str() } else { ua };
        if !fresh && let Some(url) = self.urls.reuse(key, ua, "") {
            return Ok(url);
        }
        let file = FileId {
            id: id.to_string(),
            pickcode: gcid.to_string(),
        };
        let url = self.mint(&file).await?;
        self.urls.put(key, ua, "", &url);
        Ok(url)
    }

    async fn mint(&self, file: &FileId) -> Result<String, String> {
        metrics::add(&metrics::MINTS);
        let body = json!({"fileId": file.id});
        let value = self
            .post("/userres/v1/get_res_download_url", &body, true)
            .await?;
        if let Some(url) = signed_url(&value) {
            return Ok(url);
        }
        let code = value["code"].as_i64().unwrap_or(0);
        // 143 is the usual "use the VOD endpoint" answer. 254 means the web
        // download endpoint refuses a large file for a non-member account;
        // the VOD endpoint still returns a playable link in that case.
        if code == 143 || code == 254 {
            let gcid = if file.pickcode.is_empty() {
                self.detail_gcid(&file.id).await?
            } else {
                file.pickcode.clone()
            };
            let body = json!({"fileId": file.id, "gcid": gcid});
            let value = self
                .post("/userres/v1/file/get_vod_download_url", &body, true)
                .await?;
            if let Some(url) = signed_url(&value) {
                return Ok(url);
            }
            return Err(api_error(&value));
        }
        Err(api_error(&value))
    }

    async fn detail_gcid(&self, file_id: &str) -> Result<String, String> {
        let body = json!({"fileId": file_id});
        let value = self
            .post("/userres/v1/file/get_file_detail", &body, true)
            .await?;
        ensure_ok(&value)?;
        value["data"]["fileInfo"]["gcid"]
            .as_str()
            .map(str::to_string)
            .filter(|gcid| !gcid.is_empty())
            .ok_or_else(|| "光鸭没有返回文件的 gcid".to_string())
    }

    async fn refresh_path(&self, path: &str) -> Result<Option<FileId>, String> {
        let mut segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        let Some(name) = segments.pop() else {
            return Ok(None);
        };
        let mut parent = ROOT;
        for segment in segments {
            match self.library.child(parent, segment)? {
                Some(node) => parent = node.row,
                None => return Ok(None),
            }
        }
        Ok(self
            .refresh_child(parent, name)
            .await?
            .filter(|node| !node.is_dir && node.cid.is_some())
            .map(|node| file_from_node(&node)))
    }

    async fn post(&self, path: &str, body: &Value, auth: bool) -> Result<Value, String> {
        let mut refreshed = false;
        loop {
            let mut observed = if auth {
                self.current_tokens()?
            } else {
                Tokens::default()
            };
            if auth && observed.access.is_empty() {
                self.refresh_token(observed).await?;
                observed = self.current_tokens()?;
            }
            let url = format!("{}{}", self.api, path);
            let mut request = self
                .client
                .post(url)
                .headers(self.common_headers())
                .json(body);
            if auth {
                let token = &observed.access;
                request = request
                    .header("Authorization", format!("Bearer {token}"))
                    .header("accessToken", token.as_str())
                    .header("Did", &self.device_id)
                    .header("Dt", "4");
            }
            let response = request
                .send()
                .await
                .map_err(|err| format!("光鸭请求失败: {err}"))?;
            let status = response.status();
            if status == reqwest::StatusCode::UNAUTHORIZED && auth && !refreshed {
                self.refresh_token(observed).await?;
                refreshed = true;
                continue;
            }
            let bytes = response
                .bytes()
                .await
                .map_err(|err| format!("光鸭响应失败: {err}"))?;
            if !status.is_success() {
                let text = String::from_utf8_lossy(&bytes);
                return Err(format!("光鸭 HTTP {}: {}", status.as_u16(), text.trim()));
            }
            return serde_json::from_slice(&bytes)
                .map_err(|err| format!("光鸭响应不是 JSON: {err}"));
        }
    }

    async fn refresh_token(&self, observed: Tokens) -> Result<(), String> {
        let gate = self
            .store
            .refresh_key()
            .map(|key| self.library.guangya_gate(key))
            .transpose()?;
        let _held = match &gate {
            Some(gate) => gate.lock().await,
            None => self.refresh_gate.lock().await,
        };
        let current = self.current_tokens()?;
        let stored = match &self.store {
            TokenStore::Admin { seed } => {
                self.library
                    .check_source_scope(self.source_scope.as_deref())?;
                self.library
                    .drive_tokens("guangya", seed)?
                    .map(|(access, refresh)| Tokens { access, refresh })
                    .unwrap_or(current)
            }
            TokenStore::Personal {
                server,
                user_id,
                revision,
            } => {
                let owner = GuangyaOwner { server, user_id };
                self.library
                    .personal_guangya(owner)?
                    .filter(|account| account.revision == *revision)
                    .map(|account| Tokens {
                        access: account.access_token,
                        refresh: account.refresh_token,
                    })
                    .ok_or_else(binding_changed)?
            }
            TokenStore::Pending => current,
        };
        let previous_refresh = stored.refresh.clone();
        let mut stored = Tokens {
            access: clean_token(&stored.access),
            refresh: clean_token(&stored.refresh),
        };
        if stored != observed && !stored.access.is_empty() {
            return self.set_tokens(stored);
        }
        if stored.refresh.is_empty() {
            return Err("光鸭未配置 refresh_token，无法自动续期".into());
        }
        let started = Instant::now();
        let result = self.exchange_tokens(&stored.refresh).await;
        metrics::DRIVE_TOKEN_REFRESH.record(started.elapsed(), result.is_err());
        let Tokens { access, refresh } = result?;
        match &self.store {
            TokenStore::Admin { seed } => self.library.store_drive_tokens(
                "guangya",
                seed,
                &access,
                &refresh,
                self.source_scope.as_deref(),
            )?,
            TokenStore::Personal {
                server,
                user_id,
                revision,
            } => {
                let owner = GuangyaOwner { server, user_id };
                if !self.library.update_personal_guangya_tokens(
                    owner,
                    revision,
                    &previous_refresh,
                    (&access, &refresh),
                )? {
                    return Err(binding_changed());
                }
            }
            TokenStore::Pending => {}
        }
        stored.access = access;
        stored.refresh = refresh;
        self.set_tokens(stored)?;
        tracing::info!("refreshed the Guangya access token");
        Ok(())
    }

    async fn exchange_tokens(&self, previous_refresh: &str) -> Result<Tokens, String> {
        let body = json!({
            "grant_type": "refresh_token",
            "refresh_token": previous_refresh,
            "client_id": self.client_id,
        });
        let response = self
            .client
            .post(format!("{}/v1/auth/token", self.account_api))
            .headers(self.common_headers())
            .json(&body)
            .send()
            .await
            .map_err(|err| format!("光鸭刷新令牌失败: {}", err.without_url()))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|err| format!("光鸭刷新响应失败: {}", err.without_url()))?;
        if !status.is_success() {
            return Err(format!("光鸭刷新令牌 HTTP {}", status.as_u16()));
        }
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|err| format!("光鸭刷新响应不是 JSON: {err}"))?;
        let access = value["access_token"]
            .as_str()
            .map(clean_token)
            .filter(|token| !token.is_empty())
            .ok_or("光鸭刷新响应缺少访问令牌")?;
        let refresh = value["refresh_token"]
            .as_str()
            .map(clean_token)
            .filter(|token| !token.is_empty())
            .unwrap_or_else(|| previous_refresh.to_string());
        Ok(Tokens { access, refresh })
    }

    fn current_tokens(&self) -> Result<Tokens, String> {
        self.tokens
            .lock()
            .map(|tokens| tokens.clone())
            .map_err(|_| "光鸭令牌锁不可用".into())
    }

    fn set_tokens(&self, tokens: Tokens) -> Result<(), String> {
        *self.tokens.lock().map_err(|_| "光鸭令牌锁不可用")? = tokens;
        Ok(())
    }

    fn common_headers(&self) -> reqwest::header::HeaderMap {
        common_headers(&self.ua, &self.client_id, &self.device_id)
    }
}

fn binding_changed() -> String {
    "光鸭绑定已变更，请重试".into()
}

/// Ask Guangya for a device login code. The URL is meant to be shown as a QR
/// code; the same code is polled until the user confirms.
pub async fn start_device_login(config: &GuangyaConfig) -> Result<DeviceLogin, String> {
    let client = auth_client(config);
    let device_id = auth_device_id(config);
    let value = auth_post(
        &client,
        &format!(
            "{}/v1/auth/device/code",
            config.account_api.trim_end_matches('/')
        ),
        common_headers(
            config.user_agent.as_str(),
            config.client_id.as_str(),
            &device_id,
        ),
        &json!({"client_id": config.client_id, "scope": "user"}),
    )
    .await?;
    let device_code = text(&value, &["device_code"]).ok_or_else(|| api_error(&value))?;
    let verification_uri = text(
        &value,
        &[
            "verification_uri",
            "verification_url",
            "verification_uri_complete",
        ],
    )
    .ok_or_else(|| api_error(&value))?;
    let verification_uri_complete =
        text(&value, &["verification_uri_complete"]).unwrap_or_else(|| verification_uri.clone());
    Ok(DeviceLogin {
        device_code,
        user_code: text(&value, &["user_code"]).unwrap_or_default(),
        verification_uri,
        verification_uri_complete,
        expires_in: value["expires_in"].as_u64().unwrap_or(300).max(30),
        interval: value["interval"].as_u64().unwrap_or(5).max(1),
    })
}

pub async fn poll_device_login(
    config: &GuangyaConfig,
    device_code: &str,
) -> Result<DevicePoll, String> {
    let client = auth_client(config);
    let device_id = auth_device_id(config);
    let value = auth_post(
        &client,
        &format!("{}/v1/auth/token", config.account_api.trim_end_matches('/')),
        common_headers(
            config.user_agent.as_str(),
            config.client_id.as_str(),
            &device_id,
        ),
        &json!({
            "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
            "device_code": device_code,
            "client_id": config.client_id,
        }),
    )
    .await?;
    if let Some(error) = value["error"].as_str().map(str::trim) {
        return match error {
            "authorization_pending" | "slow_down" => Ok(DevicePoll::Pending),
            "access_denied" => Err("光鸭登录已被拒绝".into()),
            "expired_token" => Err("光鸭登录二维码已过期".into()),
            _ => Err(api_error(&value)),
        };
    }
    Ok(DevicePoll::Ready(login_tokens(&value)?))
}

/// Send an SMS code to a phone number. The returned id stays on the server and
/// is used once with the code the user types in.
pub async fn send_phone_code(
    config: &GuangyaConfig,
    phone: &str,
) -> Result<PhoneChallenge, String> {
    let client = auth_client(config);
    let headers = common_headers(
        config.user_agent.as_str(),
        config.client_id.as_str(),
        &auth_device_id(config),
    );
    let captcha = auth_post(
        &client,
        &format!(
            "{}/v1/shield/captcha/init",
            config.account_api.trim_end_matches('/')
        ),
        headers.clone(),
        &json!({
            "action": "POST:/v1/auth/verification",
            "client_id": config.client_id,
            "device_id": "0".repeat(32),
            "meta": {"phone_number": phone},
        }),
    )
    .await?;
    let captcha_token = text(&captcha, &["captcha_token"]).ok_or_else(|| api_error(&captcha))?;
    let sent = auth_post(
        &client,
        &format!(
            "{}/v1/auth/verification",
            config.account_api.trim_end_matches('/')
        ),
        headers,
        &json!({
            "captcha_token": captcha_token,
            "phone_number": phone,
            "client_id": config.client_id,
            "target": "ANY",
        }),
    )
    .await?;
    let verification_id = text(&sent, &["verification_id"]).ok_or_else(|| api_error(&sent))?;
    Ok(PhoneChallenge {
        verification_id,
        expires_in: sent["expires_in"].as_u64().unwrap_or(300).max(60),
    })
}

/// Normalise a phone number typed by an administrator or portal user. Spaces
/// and the usual separators are accepted, but the result must still look like
/// an international phone number.
pub fn normalize_phone(input: &str) -> Result<String, &'static str> {
    let phone: String = input
        .chars()
        .filter(|character| !character.is_whitespace() && !matches!(character, '-' | '(' | ')'))
        .collect();
    let digits = phone.strip_prefix('+').unwrap_or(&phone);
    if !(6..=20).contains(&digits.len()) || !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err("请填写正确的手机号");
    }
    Ok(phone)
}

/// Render a login URL as an SVG data URL for an `<img>` tag.
pub fn qr_data_url(url: &str) -> Result<String, &'static str> {
    let code = qrcode::QrCode::new(url.as_bytes()).map_err(|_| "无法生成光鸭登录二维码")?;
    let svg = code
        .render::<qrcode::render::svg::Color>()
        .dark_color(qrcode::render::svg::Color("#000000"))
        .light_color(qrcode::render::svg::Color("#ffffff"))
        .min_dimensions(220, 220)
        .build();
    Ok(format!(
        "data:image/svg+xml;base64,{}",
        STANDARD.encode(svg)
    ))
}

/// Verify an SMS code and exchange it for tokens.
pub async fn signin_phone(
    config: &GuangyaConfig,
    phone: &str,
    verification_id: &str,
    code: &str,
) -> Result<LoginTokens, String> {
    let client = auth_client(config);
    let headers = common_headers(
        config.user_agent.as_str(),
        config.client_id.as_str(),
        &auth_device_id(config),
    );
    let verified = auth_post(
        &client,
        &format!(
            "{}/v1/auth/verification/verify",
            config.account_api.trim_end_matches('/')
        ),
        headers.clone(),
        &json!({
            "verification_id": verification_id,
            "verification_code": code,
            "client_id": config.client_id,
        }),
    )
    .await?;
    let verification_token =
        text(&verified, &["verification_token"]).ok_or_else(|| api_error(&verified))?;
    let signed = auth_post(
        &client,
        &format!(
            "{}/v1/auth/signin",
            config.account_api.trim_end_matches('/')
        ),
        headers,
        &json!({
            "verification_code": code,
            "verification_token": verification_token,
            "username": phone,
            "client_id": config.client_id,
        }),
    )
    .await?;
    login_tokens(&signed)
}

fn login_tokens(value: &Value) -> Result<LoginTokens, String> {
    let access = text(value, &["access_token"])
        .map(|token| clean_token(&token))
        .filter(|token| !token.is_empty())
        .ok_or_else(|| api_error(value))?;
    let refresh = text(value, &["refresh_token"])
        .map(|token| clean_token(&token))
        .filter(|token| !token.is_empty())
        .ok_or_else(|| "光鸭没有返回 refresh_token，无法保存登录".to_string())?;
    Ok(LoginTokens { access, refresh })
}

fn request_timeout(seconds: f64) -> Duration {
    if seconds.is_nan() {
        return Duration::from_secs(1);
    }
    Duration::from_secs_f64(seconds.clamp(1.0, 120.0))
}

fn auth_client(config: &GuangyaConfig) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(request_timeout(config.timeout))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("valid Guangya login client configuration")
}

fn auth_device_id(config: &GuangyaConfig) -> String {
    format!(
        "{:x}",
        Sha1::digest(format!("{}\n{}", config.client_id, config.account_api).as_bytes())
    )
    .chars()
    .take(32)
    .collect()
}

async fn auth_post(
    client: &reqwest::Client,
    url: &str,
    headers: reqwest::header::HeaderMap,
    body: &Value,
) -> Result<Value, String> {
    let response = client
        .post(url)
        .headers(headers)
        .json(body)
        .send()
        .await
        .map_err(|err| format!("光鸭登录请求失败: {err}"))?;
    let status = response.status();
    let bytes = response
        .bytes()
        .await
        .map_err(|err| format!("光鸭登录响应失败: {err}"))?;
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(value) => Ok(value),
        Err(_) => {
            let text = String::from_utf8_lossy(&bytes);
            Err(format!(
                "光鸭登录 HTTP {}: {}",
                status.as_u16(),
                text.trim()
            ))
        }
    }
}

fn common_headers(ua: &str, client_id: &str, device_id: &str) -> reqwest::header::HeaderMap {
    use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue, USER_AGENT};

    let mut headers = HeaderMap::new();
    headers.insert(
        ACCEPT,
        HeaderValue::from_static("application/json, text/plain, */*"),
    );
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(
        USER_AGENT,
        HeaderValue::from_str(ua).unwrap_or(HeaderValue::from_static("Mozilla/5.0")),
    );
    for (name, value) in [
        ("Referer", "https://www.guangyupan.com/"),
        ("X-Client-Id", client_id),
        ("X-Client-Version", "0.0.1"),
        ("X-Device-Id", device_id),
        ("X-Device-Name", "PC-Chrome"),
        ("X-Os-Version", "Win32"),
        ("X-Platform-Version", "1"),
        ("X-Protocol-Version", "301"),
        ("X-Sdk-Version", "9.0.2"),
    ] {
        if let Ok(value) = HeaderValue::from_str(value) {
            headers.insert(name, value);
        }
    }
    headers
}

fn token_seed(access: &str, refresh: &str) -> String {
    format!(
        "{:x}",
        Sha1::digest(format!("{access}\n{refresh}").as_bytes())
    )
}

fn clean_token(value: &str) -> String {
    value
        .trim()
        .strip_prefix("Bearer ")
        .unwrap_or(value.trim())
        .trim()
        .to_string()
}

fn file_from_node(node: &Node) -> FileId {
    FileId {
        id: node.cid.clone().unwrap_or_default(),
        pickcode: node.pickcode.clone().unwrap_or_default(),
    }
}

fn entry_from_json(item: &Value) -> Option<Entry> {
    let id = text(item, &["fileId", "file_id", "id", "fid"])?;
    let name = text(item, &["fileName", "file_name", "name"])?;
    let res_type = number(&item["resType"]).unwrap_or(0);
    let is_dir = boolean(&item["isDir"]) || boolean(&item["is_dir"]) || res_type == 2;
    Some(Entry {
        id,
        name,
        is_dir,
        size: number(&item["fileSize"])
            .or_else(|| number(&item["size"]))
            .unwrap_or(0),
        token: text(item, &["gcid", "GCID"]).filter(|gcid| !gcid.is_empty()),
    })
}

fn number(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.trim().parse().ok())
}

fn boolean(value: &Value) -> bool {
    value.as_bool().unwrap_or_else(|| {
        value
            .as_str()
            .is_some_and(|text| matches!(text.trim(), "1" | "true" | "True"))
    })
}

fn text(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        value[*key]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    })
}

fn signed_url(value: &Value) -> Option<String> {
    text(
        &value["data"],
        &[
            "signedURL",
            "signedUrl",
            "downloadUrl",
            "download_url",
            "url",
        ],
    )
}

fn file_id_in(value: &Value) -> Option<String> {
    let data = &value["data"];
    text(data, &["fileId", "file_id"])
        .or_else(|| text(&data["fileInfo"], &["fileId", "file_id"]))
        .or_else(|| text(&data["info"], &["fileId", "file_id"]))
}

fn task_id_in(value: &Value) -> Option<String> {
    let data = &value["data"];
    text(data, &["taskId", "task_id"])
        .or_else(|| text(&data["task"], &["taskId", "task_id"]))
        .or_else(|| {
            data["task"]
                .as_str()
                .map(str::trim)
                .filter(|task| !task.is_empty())
                .map(str::to_string)
        })
}

fn same_name(candidate: &str, wanted: &str) -> bool {
    if candidate == wanted {
        return true;
    }
    let (stem, extension) = match wanted.rfind('.') {
        Some(index) if index > 0 => (&wanted[..index], &wanted[index..]),
        _ => (wanted, ""),
    };
    candidate
        .strip_prefix(stem)
        .is_some_and(|rest| rest.starts_with(" (") && candidate.ends_with(extension))
}

fn ensure_ok(value: &Value) -> Result<(), String> {
    if let Some(error) = value["error"]
        .as_str()
        .map(str::trim)
        .filter(|error| !error.is_empty())
    {
        return Err(format!("光鸭: {error}"));
    }
    let code = value["code"].as_i64().unwrap_or(0);
    if code == 0 {
        if let Some(message) = value["msg"].as_str()
            && !message.is_empty()
            && message != "success"
        {
            return Err(format!("光鸭: {message}"));
        }
        return Ok(());
    }
    Err(api_error(value))
}

fn api_error(value: &Value) -> String {
    let message = text(
        value,
        &["msg", "message", "error", "error_description", "error_msg"],
    )
    .unwrap_or_else(|| value.to_string());
    match value["code"].as_i64() {
        Some(code) if code != 0 => format!("光鸭错误 {code}: {message}"),
        _ => format!("光鸭: {message}"),
    }
}

/// The administrator's source index plus each portal user's own transfer
/// account. Playback requires a personal binding; the source account is only
/// used to read the index and the file hashes a transfer needs.
pub struct GuangyaShared {
    source: Arc<Guangya>,
    config: GuangyaConfig,
    library: Arc<Library>,
    server: String,
    users: Mutex<HashMap<(String, String), CachedUser>>,
    source_scope: String,
    service_scope: String,
    reuse_secs: u64,
    share_limit: usize,
    guard: u64,
}

struct CachedUser {
    account: PersonalGuangya,
    drive: Arc<Guangya>,
}

impl GuangyaShared {
    pub fn new(
        config: &GuangyaConfig,
        source: Arc<Guangya>,
        library: Arc<Library>,
        server: &str,
        reuse_secs: u64,
        share_limit: usize,
        guard: u64,
    ) -> Self {
        Self {
            source,
            config: config.clone(),
            library,
            server: server.to_string(),
            users: Mutex::new(HashMap::new()),
            source_scope: config.source_index_scope(),
            service_scope: config.service_scope(),
            reuse_secs,
            share_limit,
            guard,
        }
    }

    fn user_client(
        &self,
        owner: GuangyaOwner<'_>,
    ) -> Result<Option<(Arc<Guangya>, PersonalGuangya)>, String> {
        let key = (owner.server.to_string(), owner.user_id.to_string());
        let account = self
            .library
            .personal_guangya(owner)?
            .filter(|account| account.service_scope == self.service_scope && account.has_folder());
        let mut users = self
            .users
            .lock()
            .map_err(|_| "光鸭用户缓存不可用".to_string())?;
        let Some(account) = account else {
            users.remove(&key);
            return Ok(None);
        };
        if let Some(cached) = users.get(&key)
            && cached.account.revision == account.revision
        {
            return Ok(Some((cached.drive.clone(), account)));
        }
        let drive = Arc::new(Guangya::personal(
            &self.config,
            self.library.clone(),
            PersonalScope {
                owner,
                account: &account,
            },
            self.reuse_secs,
            self.share_limit,
            self.guard,
        )?);
        if users.len() >= 256 {
            users.clear();
        }
        users.insert(
            key,
            CachedUser {
                account: account.clone(),
                drive: drive.clone(),
            },
        );
        Ok(Some((drive, account)))
    }

    fn check_binding(&self, copy: GuangyaCopy<'_>) -> Result<(), String> {
        self.source
            .library
            .check_source_scope(self.source.source_scope.as_deref())?;
        if self
            .library
            .personal_guangya(copy.owner)?
            .is_some_and(|account| {
                account.revision == copy.revision && account.service_scope == self.service_scope
            })
        {
            Ok(())
        } else {
            Err(binding_changed())
        }
    }

    async fn source_file(&self, target: &Target) -> Result<SourceFile, String> {
        let file = match target.kind {
            Kind::Path => self.source.lookup(&target.value).await?,
            Kind::Pickcode => FileId {
                id: target.value.clone(),
                pickcode: String::new(),
            },
            _ => return Err("此路径不使用光鸭".into()),
        };
        self.source.file_detail(&file.id).await
    }
}

#[async_trait]
impl Resolver for GuangyaShared {
    async fn resolve_for_user(
        &self,
        target: &Target,
        user_agent: &str,
        fresh: bool,
        viewer: Viewer<'_>,
    ) -> Result<Option<String>, String> {
        if target.kind == Kind::Http {
            return Ok(Some(target.value.clone()));
        }
        let owner = GuangyaOwner {
            server: &self.server,
            user_id: viewer.id,
        };
        let Some((drive, account)) = self.user_client(owner)? else {
            return Ok(None);
        };
        self.source
            .library
            .check_source_scope(self.source.source_scope.as_deref())?;
        let source = self.source_file(target).await?;
        let gcid = source.gcid.clone();
        // One copy per device: a player's probe/range/reconnect requests share
        // a session, while another viewer gets a separate timestamped file.
        let copy_key = if viewer.session.is_empty() {
            source.id.clone()
        } else {
            format!("{}@{}", source.id, viewer.session)
        };
        let copy_scope = GuangyaCopy {
            owner,
            revision: &account.revision,
            source_scope: &self.source_scope,
            source_id: &copy_key,
        };
        let mint_key =
            |target_id: &str| json!([&self.source_scope, &copy_key, target_id]).to_string();
        let issue = async |target_id: &str| {
            let url = drive
                .mint_id(&mint_key(target_id), target_id, &gcid, user_agent, fresh)
                .await?;
            self.check_binding(copy_scope)?;
            Ok::<_, String>(url)
        };
        if let Some(target_id) = self.library.guangya_copy(copy_scope)? {
            match issue(&target_id).await {
                Ok(url) => return Ok(Some(url)),
                Err(err) => {
                    self.check_binding(copy_scope)?;
                    tracing::warn!(user_id = viewer.id, %err, "could not mint a Guangya copy link");
                    self.library.remove_guangya_copy(copy_scope, &target_id)?;
                }
            }
        }
        let gate = self.library.guangya_gate(
            json!([
                "copy",
                owner.server,
                owner.user_id,
                copy_scope.revision,
                copy_scope.source_scope,
                copy_scope.source_id,
            ])
            .to_string(),
        )?;
        let _held = gate.lock().await;
        self.check_binding(copy_scope)?;
        if let Some(target_id) = self.library.guangya_copy(copy_scope)? {
            return issue(&target_id).await.map(Some);
        }
        // Flash needs the object's MD5. The ETag hint has to come from the
        // account that holds the file; a personal client cannot read a
        // source file id.
        let md5 = if source.md5.is_empty() {
            self.source.md5_hint(&source.id).await.unwrap_or_default()
        } else {
            source.md5.clone()
        };
        let mut copy = source.clone();
        copy.name = crate::flash::timestamped_name(&source.name);
        let target_id = drive
            .flash(&copy, &account.folder_id, &md5)
            .await
            .map_err(|err| {
                tracing::warn!(user_id = viewer.id, %err, "flash transfer failed for a bound user");
                format!("秒传到你的光鸭账号失败：{err}，请稍后重试")
            })?;
        tracing::info!(user_id = viewer.id, name = %copy.name, %target_id, "guangya flash transfer completed");
        self.check_binding(copy_scope)?;
        if !self.library.save_guangya_copy(copy_scope, &target_id)? {
            return Err(binding_changed());
        }
        issue(&target_id).await.map(Some)
    }

    fn clear(&self) {
        self.source.clear();
        if let Ok(users) = self.users.lock() {
            for user in users.values() {
                user.drive.clear();
            }
        }
    }

    fn clear_url(&self, url: &str) {
        self.source.urls.drop_url(url);
        if let Ok(users) = self.users.lock() {
            for user in users.values() {
                user.drive.urls.drop_url(url);
            }
        }
    }

    fn clear_index(&self) {
        self.source.clear_index();
    }

    async fn refresh_tokens(&self) -> Result<(), String> {
        if let Err(err) = self.source.refresh_now().await {
            tracing::warn!(%err, "could not refresh the Guangya source token");
        }
        for (server, user_id) in self.library.personal_guangya_owners(&self.service_scope)? {
            let owner = GuangyaOwner {
                server: &server,
                user_id: &user_id,
            };
            if let Some((drive, _)) = self.user_client(owner)?
                && let Err(err) = drive.refresh_now().await
            {
                tracing::warn!(%user_id, %err, "could not refresh a Guangya user token");
            }
        }
        Ok(())
    }

    fn stats(&self) -> Stats {
        self.source.library().stats()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::response::IntoResponse;
    use axum::routing::{any, post};
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{address}")
    }

    fn config(api: String) -> GuangyaConfig {
        GuangyaConfig {
            access_token: "access-fixture".into(),
            refresh_token: "refresh-fixture".into(),
            api: api.clone(),
            account_api: api,
            ..GuangyaConfig::default()
        }
    }

    #[tokio::test]
    async fn lists_folders_and_mints_a_signed_url() {
        let app = Router::new()
            .route(
                "/userres/v1/file/get_file_list",
                post(|request: axum::extract::Request| async move {
                    assert_eq!(
                        request.headers()["authorization"],
                        "Bearer access-fixture"
                    );
                    let body = axum::body::to_bytes(request.into_body(), 64 * 1024)
                        .await
                        .unwrap();
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    if body["parentId"] == "" {
                        axum::Json(json!({"code": 0, "data": {"total": 1, "list": [
                            {"fileId": "dir-1", "fileName": "电影", "resType": 2, "fileSize": 0}
                        ]}}))
                    } else {
                        axum::Json(json!({"code": 0, "data": {"total": 1, "list": [
                            {"fileId": "file-1", "fileName": "片.mkv", "resType": 1, "fileSize": 7, "gcid": "gcid-1"}
                        ]}}))
                    }
                }),
            )
            .route(
                "/userres/v1/get_res_download_url",
                post(|request: axum::extract::Request| async move {
                    let body = axum::body::to_bytes(request.into_body(), 64 * 1024)
                        .await
                        .unwrap();
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(body["fileId"], "file-1");
                    axum::Json(json!({"code": 0, "data": {"signedURL": "https://cdn.example/file-1"}}))
                }),
            );
        let api = serve(app).await;
        let library = Arc::new(Library::memory(0).unwrap());
        let drive = Guangya::new(&config(api), library, 60, 2, 0);
        let target = Target {
            kind: Kind::Path,
            value: "/电影/片.mkv".into(),
            source: "/电影/片.mkv".into(),
        };
        let url = drive.resolve(&target, "player-ua", false).await.unwrap();
        assert_eq!(url, "https://cdn.example/file-1");
    }

    #[tokio::test]
    async fn refreshes_an_expired_access_token() {
        let calls = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route(
                "/v1/auth/token",
                post(|_request: axum::extract::Request| async move {
                    axum::Json(json!({
                        "access_token": "fresh-access",
                        "refresh_token": "fresh-refresh"
                    }))
                }),
            )
            .route(
                "/userres/v1/file/get_file_list",
                post({
                    let calls = calls.clone();
                    move |request: axum::extract::Request| {
                        let calls = calls.clone();
                        async move {
                            calls.fetch_add(1, Ordering::SeqCst);
                            if request.headers()["authorization"] == "Bearer access-fixture" {
                                return (
                                    axum::http::StatusCode::UNAUTHORIZED,
                                    axum::Json(json!({"error": "expired"})),
                                )
                                    .into_response();
                            }
                            axum::Json(json!({"code": 0, "data": {"total": 0, "list": []}}))
                                .into_response()
                        }
                    }
                }),
            );
        let api = serve(app).await;
        let library = Arc::new(Library::memory(0).unwrap());
        let drive = Guangya::new(&config(api), library, 60, 2, 0);
        let result = drive.test().await;
        assert_eq!(result["ok"], true);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn flash_transfer_checks_the_resource_center_and_polls_the_task() {
        let app = Router::new()
            .route(
                "/userres/v1/get_res_center_token",
                post(|request: axum::extract::Request| async move {
                    let body = axum::body::to_bytes(request.into_body(), 64 * 1024)
                        .await
                        .unwrap();
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(body["name"], "片.mkv");
                    assert_eq!(body["res"]["fileSize"], 7);
                    assert_eq!(body["res"]["md5"], "0123456789abcdef0123456789abcdef");
                    assert_eq!(body["res"]["gcid"], "gcid-1");
                    assert_eq!(body["parentId"], "folder-1");
                    axum::Json(json!({"code": 0, "msg": "success", "data": {
                        "taskId": "task-1", "gcid": "gcid-1"
                    }}))
                }),
            )
            .route(
                "/userres/v1/check_can_flash_upload",
                post(|request: axum::extract::Request| async move {
                    let body = axum::body::to_bytes(request.into_body(), 64 * 1024)
                        .await
                        .unwrap();
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(body["taskId"], "task-1");
                    assert_eq!(body["gcid"], "gcid-1");
                    axum::Json(json!({"code": 0, "data": {"canFlashUpload": true}}))
                }),
            )
            .route(
                "/userres/v1/file/get_info_by_task_id",
                post(|_request: axum::extract::Request| async move {
                    axum::Json(
                        json!({"code": 0, "msg": "success", "data": {"fileId": "user-file-1"}}),
                    )
                }),
            );
        let api = serve(app).await;
        let library = Arc::new(Library::memory(0).unwrap());
        let drive = Guangya::new(&config(api), library, 60, 2, 0);
        let source = SourceFile {
            id: "source-1".into(),
            name: "片.mkv".into(),
            size: 7,
            md5: "0123456789abcdef0123456789abcdef".into(),
            gcid: "gcid-1".into(),
        };
        let id = drive.flash(&source, "folder-1", &source.md5).await.unwrap();
        assert_eq!(id, "user-file-1");
    }

    #[tokio::test]
    async fn flash_transfer_polls_the_task_when_the_resource_center_reports_reuse() {
        let app = Router::new()
            .route(
                "/userres/v1/get_res_center_token",
                post(|_request: axum::extract::Request| async move {
                    axum::Json(json!({
                        "code": 156,
                        "msg": "上传已完成",
                        "data": {"taskId": "task-1"}
                    }))
                }),
            )
            .route(
                "/userres/v1/file/get_info_by_task_id",
                post(|request: axum::extract::Request| async move {
                    let body = axum::body::to_bytes(request.into_body(), 64 * 1024)
                        .await
                        .unwrap();
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(body["taskId"], "task-1");
                    axum::Json(
                        json!({"code": 0, "msg": "success", "data": {"fileId": "user-file-2"}}),
                    )
                }),
            );
        let api = serve(app).await;
        let library = Arc::new(Library::memory(0).unwrap());
        let drive = Guangya::new(&config(api), library, 60, 2, 0);
        let source = SourceFile {
            id: "source-1".into(),
            name: "片.mkv".into(),
            size: 7,
            md5: "0123456789abcdef0123456789abcdef".into(),
            gcid: "gcid-1".into(),
        };
        let id = drive.flash(&source, "folder-1", &source.md5).await.unwrap();
        assert_eq!(id, "user-file-2");
    }

    #[tokio::test]
    async fn device_login_returns_a_qr_url_and_polls_until_ready() {
        let app = Router::new()
            .route(
                "/v1/auth/device/code",
                post(|_request: axum::extract::Request| async move {
                    axum::Json(json!({
                        "device_code": "device-1",
                        "user_code": "ABCD-EFGH",
                        "verification_uri": "https://guangya.example/device",
                        "verification_uri_complete": "https://guangya.example/device?code=ABCD-EFGH",
                        "expires_in": 180,
                        "interval": 2
                    }))
                }),
            )
            .route(
                "/v1/auth/token",
                post(|request: axum::extract::Request| async move {
                    let body = axum::body::to_bytes(request.into_body(), 64 * 1024)
                        .await
                        .unwrap();
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    if body["device_code"] == "device-1" {
                        axum::Json(json!({"error": "authorization_pending"}))
                    } else {
                        axum::Json(json!({
                            "access_token": "user-access",
                            "refresh_token": "user-refresh"
                        }))
                    }
                }),
            );
        let api = serve(app).await;
        let config = config(api);
        let login = start_device_login(&config).await.unwrap();
        assert_eq!(login.user_code, "ABCD-EFGH");
        assert!(login.verification_uri_complete.contains("ABCD-EFGH"));
        assert!(matches!(
            poll_device_login(&config, "device-1").await.unwrap(),
            DevicePoll::Pending
        ));
        match poll_device_login(&config, "device-2").await.unwrap() {
            DevicePoll::Ready(tokens) => {
                assert_eq!(tokens.access, "user-access");
                assert_eq!(tokens.refresh, "user-refresh");
            }
            DevicePoll::Pending => panic!("the token endpoint answered with a token"),
        }
    }

    #[tokio::test]
    async fn phone_login_sends_a_code_then_exchanges_the_verification_token() {
        let app = Router::new()
            .route(
                "/v1/shield/captcha/init",
                post(|request: axum::extract::Request| async move {
                    let body = axum::body::to_bytes(request.into_body(), 64 * 1024)
                        .await
                        .unwrap();
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(body["action"], "POST:/v1/auth/verification");
                    assert_eq!(body["meta"]["phone_number"], "+8613800000000");
                    axum::Json(json!({"captcha_token": "captcha-fixture"}))
                }),
            )
            .route(
                "/v1/auth/verification",
                post(|request: axum::extract::Request| async move {
                    let body = axum::body::to_bytes(request.into_body(), 64 * 1024)
                        .await
                        .unwrap();
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(body["captcha_token"], "captcha-fixture");
                    assert_eq!(body["phone_number"], "+8613800000000");
                    assert_eq!(body["target"], "ANY");
                    axum::Json(json!({"verification_id": "verify-1", "expires_in": 300}))
                }),
            )
            .route(
                "/v1/auth/verification/verify",
                post(|request: axum::extract::Request| async move {
                    let body = axum::body::to_bytes(request.into_body(), 64 * 1024)
                        .await
                        .unwrap();
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(body["verification_id"], "verify-1");
                    assert_eq!(body["verification_code"], "123456");
                    axum::Json(json!({"verification_token": "verification-fixture"}))
                }),
            )
            .route(
                "/v1/auth/signin",
                post(|request: axum::extract::Request| async move {
                    let body = axum::body::to_bytes(request.into_body(), 64 * 1024)
                        .await
                        .unwrap();
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(body["verification_token"], "verification-fixture");
                    assert_eq!(body["username"], "+8613800000000");
                    axum::Json(json!({
                        "access_token": "phone-access",
                        "refresh_token": "phone-refresh"
                    }))
                }),
            );
        let api = serve(app).await;
        let config = config(api);
        let challenge = send_phone_code(&config, "+8613800000000").await.unwrap();
        assert_eq!(challenge.verification_id, "verify-1");
        let tokens = signin_phone(&config, "+8613800000000", "verify-1", "123456")
            .await
            .unwrap();
        assert_eq!(tokens.access, "phone-access");
        assert_eq!(tokens.refresh, "phone-refresh");
    }

    #[tokio::test]
    async fn periodic_refresh_updates_the_source_and_every_bound_user() {
        let calls = Arc::new(AtomicUsize::new(0));
        let app = Router::new().route(
            "/v1/auth/token",
            post({
                let calls = calls.clone();
                move |_request: axum::extract::Request| {
                    let calls = calls.clone();
                    async move {
                        let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        axum::Json(json!({
                            "access_token": format!("access-{call}"),
                            "refresh_token": format!("refresh-{call}")
                        }))
                    }
                }
            }),
        );
        let api = serve(app).await;
        let library = Arc::new(Library::memory(0).unwrap());
        let config = config(api);
        let owner = GuangyaOwner {
            server: "media",
            user_id: "old-id",
        };
        assert!(
            library
                .save_personal_guangya(
                    owner,
                    "alice",
                    None,
                    &PersonalGuangya {
                        access_token: "user-access".into(),
                        refresh_token: "user-refresh".into(),
                        folder_id: "folder-1".into(),
                        folder_name: "我的光鸭 / 电影".into(),
                        updated_at: 1,
                        revision: PersonalGuangya::new_revision().unwrap(),
                        service_scope: config.service_scope(),
                    },
                )
                .unwrap()
        );
        let source = Arc::new(Guangya::new(&config, library.clone(), 60, 2, 0));
        // One scheduler refreshes bindings across all configured upstreams.
        let shared = GuangyaShared::new(&config, source, library.clone(), "new-server", 60, 2, 0);
        shared.refresh_tokens().await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            library
                .personal_guangya(owner)
                .unwrap()
                .unwrap()
                .access_token,
            "access-2"
        );
    }

    #[tokio::test]
    async fn a_bound_user_gets_a_flash_copy_while_an_unbound_user_is_refused() {
        let app = Router::new().fallback(any(|request: axum::extract::Request| async move {
            let path = request.uri().path().to_string();
            let authorization = request.headers()["authorization"]
                .to_str()
                .unwrap_or_default()
                .to_string();
            let body = axum::body::to_bytes(request.into_body(), 64 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            if path == "/userres/v1/file/get_file_list" {
                if authorization == "Bearer access-fixture" {
                    if body["parentId"] == "" {
                        return axum::Json(json!({"code": 0, "data": {"total": 1, "list": [
                            {"fileId": "dir-1", "fileName": "电影", "resType": 2, "fileSize": 0}
                        ]}}))
                        .into_response();
                    }
                    return axum::Json(json!({"code": 0, "data": {"total": 1, "list": [
                        {"fileId": "source-1", "fileName": "片.mkv", "resType": 1, "fileSize": 7, "gcid": "gcid-1"}
                    ]}}))
                    .into_response();
                }
                return axum::Json(json!({"code": 0, "data": {"total": 0, "list": []}}))
                    .into_response();
            }
            if path == "/userres/v1/file/get_file_detail" {
                return axum::Json(json!({"code": 0, "data": {"fileInfo": {
                    "fileId": "source-1", "fileName": "片.mkv", "fileSize": 7,
                    "md5": "0123456789abcdef0123456789abcdef", "gcid": "gcid-1"
                }}}))
                .into_response();
            }
            if path == "/userres/v1/get_res_center_token" {
                assert_eq!(authorization, "Bearer user-access");
                assert_eq!(body["parentId"], "folder-1");
                assert!(body["name"].as_str().is_some_and(|name| name.ends_with(".mkv") && name.len() > "片.mkv".len()));
                return axum::Json(json!({"code": 0, "msg": "success", "data": {
                    "taskId": "task-1", "gcid": "gcid-1"
                }}))
                .into_response();
            }
            if path == "/userres/v1/check_can_flash_upload" {
                return axum::Json(json!({"code": 0, "data": {"canFlashUpload": true}}))
                    .into_response();
            }
            if path == "/userres/v1/file/get_info_by_task_id" {
                return axum::Json(
                    json!({"code": 0, "msg": "success", "data": {"fileId": "user-file-1"}}),
                )
                .into_response();
            }
            if path == "/userres/v1/get_res_download_url" {
                let url = if authorization == "Bearer user-access" {
                    "https://cdn.example/user-file-1"
                } else {
                    "https://cdn.example/source-1"
                };
                return axum::Json(json!({"code": 0, "data": {"signedURL": url}})).into_response();
            }
            (axum::http::StatusCode::NOT_FOUND, path).into_response()
        }));
        let api = serve(app).await;
        let library = Arc::new(Library::memory(0).unwrap());
        let config = config(api);
        let owner = GuangyaOwner {
            server: "media",
            user_id: "alice-id",
        };
        assert!(
            library
                .save_personal_guangya(
                    owner,
                    "alice",
                    None,
                    &PersonalGuangya {
                        access_token: "user-access".into(),
                        refresh_token: "user-refresh".into(),
                        folder_id: "folder-1".into(),
                        folder_name: "我的光鸭 / 电影".into(),
                        updated_at: 1,
                        revision: PersonalGuangya::new_revision().unwrap(),
                        service_scope: config.service_scope(),
                    },
                )
                .unwrap()
        );
        let source = Arc::new(Guangya::new(&config, library.clone(), 60, 2, 0));
        let shared = GuangyaShared::new(&config, source, library.clone(), "media", 60, 2, 0);
        let target = Target {
            kind: Kind::Path,
            value: "/电影/片.mkv".into(),
            source: "/电影/片.mkv".into(),
        };
        let url = shared
            .resolve_for_user(
                &target,
                "player-ua",
                false,
                Viewer {
                    id: "alice-id",
                    name: Some("renamed-alice"),
                    session: "device-1",
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(url, "https://cdn.example/user-file-1");
        let unbound = shared
            .resolve_for_user(
                &target,
                "player-ua",
                true,
                Viewer {
                    id: "bob-id",
                    name: Some("bob"),
                    session: "device-2",
                },
            )
            .await
            .unwrap();
        assert!(unbound.is_none());
    }

    #[test]
    fn flash_name_matching_accepts_the_duplicate_suffix() {
        assert!(same_name("片.mkv", "片.mkv"));
        assert!(same_name("片 (1).mkv", "片.mkv"));
        assert!(same_name("片 (12).mkv", "片.mkv"));
        assert!(!same_name("片.srt", "片.mkv"));
        assert!(!same_name("另一部片.mkv", "片.mkv"));
    }

    #[test]
    fn network_timeout_stays_within_the_supported_range() {
        assert_eq!(request_timeout(f64::NAN), Duration::from_secs(1));
        assert_eq!(request_timeout(12.5), Duration::from_millis(12_500));
        assert_eq!(request_timeout(f64::MAX), Duration::from_secs(120));
    }

    #[test]
    fn phone_numbers_are_normalized_and_qr_codes_render() {
        assert_eq!(
            normalize_phone("+86 (138) 0000-0000").unwrap(),
            "+8613800000000"
        );
        assert_eq!(normalize_phone("13800000000").unwrap(), "13800000000");
        assert!(normalize_phone("not-a-phone").is_err());
        assert!(normalize_phone("123").is_err());

        let image = qr_data_url("https://www.guangyupan.com/device").unwrap();
        assert!(image.starts_with("data:image/svg+xml;base64,"));
        assert!(image.len() > 200);
    }
}
