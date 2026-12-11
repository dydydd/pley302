//! Guangya (光鸭网盘) over its HTTP API.
//!
//! The shape is close to 115: list a folder once, keep the tree in SQLite, and
//! exchange a file id for a signed URL when a player asks. Token refresh is
//! persisted beside the index so a rotated refresh token survives a restart.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tokio::sync::Mutex as AsyncMutex;

use crate::cache::Redirects;
use crate::config::Guangya as GuangyaConfig;
use crate::library::{Entry, FileId, Library, Node, ROOT};
use crate::mapping::{Kind, Target};
use crate::metrics;

const PAGE_SIZE: usize = 1000;

#[derive(Debug, Default)]
struct Tokens {
    access: String,
    refresh: String,
}

pub struct Guangya {
    client: reqwest::Client,
    api: String,
    account_api: String,
    client_id: String,
    ua: String,
    device_id: String,
    seed: String,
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
        let access = config.access_token.trim().to_string();
        let refresh = config.refresh_token.trim().to_string();
        let seed = token_seed(&access, &refresh);
        let stored = if access.is_empty() && refresh.is_empty() {
            None
        } else {
            library.drive_tokens("guangya", &seed).ok().flatten()
        };
        let tokens = stored
            .map(|(access, refresh)| Tokens { access, refresh })
            .unwrap_or(Tokens { access, refresh });
        let device_id = format!("{:x}", Sha1::digest(seed.as_bytes()))
            .chars()
            .take(32)
            .collect();
        let timeout = Duration::from_secs_f64(config.timeout.max(1.0));
        Self {
            client: reqwest::Client::builder()
                .timeout(timeout)
                .build()
                .unwrap_or_default(),
            api: config.api.trim_end_matches('/').to_string(),
            account_api: config.account_api.trim_end_matches('/').to_string(),
            client_id: config.client_id.trim().to_string(),
            ua: config.user_agent.clone(),
            device_id,
            seed,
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
        self.library.clear();
    }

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
            self.library.mark_absent(parent);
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
        let cid = if parent == ROOT {
            String::new()
        } else {
            self.library.listing_id(parent)
        };
        metrics::add(&metrics::LISTINGS);
        let items = self.list_dir(&cid).await?;
        self.library.store_entries(parent, &cid, &items)
    }

    async fn list_dir(&self, parent: &str) -> Result<Vec<Entry>, String> {
        let mut entries = Vec::new();
        let mut page = 0u64;
        loop {
            let body = json!({
                "parentId": parent,
                "page": page,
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
        if code == 143 {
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
            if auth && self.access_token().is_empty() {
                self.refresh_token().await?;
            }
            let url = format!("{}{}", self.api, path);
            let mut request = self
                .client
                .post(url)
                .headers(self.common_headers())
                .json(body);
            if auth {
                let token = self.access_token();
                request = request
                    .header("Authorization", format!("Bearer {token}"))
                    .header("accessToken", token)
                    .header("Did", &self.device_id)
                    .header("Dt", "4");
            }
            let response = request
                .send()
                .await
                .map_err(|err| format!("光鸭请求失败: {err}"))?;
            let status = response.status();
            if status == reqwest::StatusCode::UNAUTHORIZED && auth && !refreshed {
                self.refresh_token().await?;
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

    async fn refresh_token(&self) -> Result<(), String> {
        let _gate = self.refresh_gate.lock().await;
        let refresh = {
            self.tokens
                .lock()
                .map_err(|_| "光鸭令牌锁不可用".to_string())?
                .refresh
                .clone()
        };
        if refresh.is_empty() {
            return Err("光鸭未配置 refresh_token，无法自动续期".into());
        }
        let body = json!({
            "grant_type": "refresh_token",
            "refresh_token": refresh,
            "client_id": self.client_id,
        });
        let response = self
            .client
            .post(format!("{}/v1/auth/token", self.account_api))
            .headers(self.common_headers())
            .json(&body)
            .send()
            .await
            .map_err(|err| format!("光鸭刷新令牌失败: {err}"))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|err| format!("光鸭刷新响应失败: {err}"))?;
        if !status.is_success() {
            let text = String::from_utf8_lossy(&bytes);
            return Err(format!(
                "光鸭刷新令牌 HTTP {}: {}",
                status.as_u16(),
                text.trim()
            ));
        }
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|err| format!("光鸭刷新响应不是 JSON: {err}"))?;
        let access = value["access_token"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string();
        if access.is_empty() {
            return Err(api_error(&value));
        }
        let refresh = value["refresh_token"]
            .as_str()
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .unwrap_or(&refresh)
            .to_string();
        {
            let mut tokens = self
                .tokens
                .lock()
                .map_err(|_| "光鸭令牌锁不可用".to_string())?;
            tokens.access = access.clone();
            tokens.refresh = refresh.clone();
        }
        if let Err(err) = self
            .library
            .store_drive_tokens("guangya", &self.seed, &access, &refresh)
        {
            tracing::warn!("could not persist the Guangya refresh token: {err}");
        }
        tracing::info!("refreshed the Guangya access token");
        Ok(())
    }

    fn access_token(&self) -> String {
        self.tokens
            .lock()
            .map(|tokens| tokens.access.clone())
            .unwrap_or_default()
    }

    fn common_headers(&self) -> reqwest::header::HeaderMap {
        use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue, USER_AGENT};

        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/plain, */*"),
        );
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            USER_AGENT,
            HeaderValue::from_str(&self.ua).unwrap_or(HeaderValue::from_static("Mozilla/5.0")),
        );
        for (name, value) in [
            ("Referer", "https://www.guangyupan.com/"),
            ("X-Client-Id", self.client_id.as_str()),
            ("X-Client-Version", "0.0.1"),
            ("X-Device-Id", self.device_id.as_str()),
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
}

fn token_seed(access: &str, refresh: &str) -> String {
    format!(
        "{:x}",
        Sha1::digest(format!("{access}\n{refresh}").as_bytes())
    )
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::routing::post;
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

    use axum::response::IntoResponse;
}
