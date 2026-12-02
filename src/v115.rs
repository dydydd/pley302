//! The 115 side, over `driver115`: a path to a file, and a file to the edge's
//! URL. The tree of what the account holds lives in [`crate::library`], so a
//! lookup is a few indexed reads and a folder is listed once.

use driver115::{Client, driver};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;

use tokio::sync::Mutex as AsyncMutex;

use crate::cache::Redirects;
use crate::config::P115;
use crate::library::{FileId, Library, Node, ROOT};
use crate::mapping::{Kind, Target};
use crate::metrics;
use crate::portal_store::Personal115;
use crate::rapid115::Rapid115;

pub struct V115 {
    client: Client,
    ua: String,
    library: Arc<Library>,
    urls: Redirects,
    rapid: Option<Arc<Rapid115>>,
    rapid_users: Option<HashMap<String, Arc<Rapid115>>>,
    assigned: Mutex<HashMap<String, Arc<Rapid115>>>,
    personal_server: String,
    personal: Mutex<HashMap<String, (Personal115, Arc<Rapid115>)>>,
    /// One gate per folder, so concurrent misses list it once.
    gates: Mutex<std::collections::HashMap<i64, Arc<AsyncMutex<()>>>>,
    /// How long a folder that came back without the file is left alone.
    guard: u64,
}

impl V115 {
    pub fn new(
        cookie: &str,
        ua: &str,
        library: Arc<Library>,
        reuse_secs: u64,
        share_limit: usize,
        guard: u64,
    ) -> Self {
        Self {
            client: Client::new(cookie),
            ua: ua.to_string(),
            library,
            urls: Redirects::new(reuse_secs, share_limit, 4096),
            rapid: None,
            rapid_users: None,
            assigned: Mutex::new(HashMap::new()),
            personal_server: String::new(),
            personal: Mutex::new(HashMap::new()),
            gates: Mutex::new(std::collections::HashMap::new()),
            guard,
        }
    }

    pub(crate) fn with_rapid_accounts(
        mut self,
        rapid: Option<Arc<Rapid115>>,
        users: Option<HashMap<String, Arc<Rapid115>>>,
    ) -> Self {
        self.rapid = rapid;
        self.rapid_users = users;
        self
    }

    pub(crate) fn with_personal_accounts(mut self, server: &str) -> Self {
        self.personal_server = server.to_string();
        self
    }

    pub(crate) fn has_user_account(&self, user_id: &str) -> bool {
        if let Some(id) = user_id.strip_prefix("personal:") {
            return self
                .library
                .personal_account(&self.personal_server, id)
                .ok()
                .flatten()
                .is_some();
        }
        self.rapid_users
            .as_ref()
            .is_some_and(|users| users.contains_key(user_id))
    }

    fn personal_resolver(&self, id: &str) -> Result<(Arc<Rapid115>, String), String> {
        use sha1::{Digest, Sha1};
        let profile = self
            .library
            .personal_account(&self.personal_server, id)?
            .ok_or("115 账号绑定已取消，请重新播放")?;
        let p115 = P115 {
            cookie: driver::cookie(&self.client)?,
            ..P115::default()
        };
        let scope = p115.copy_scope(&profile.cookie, &profile.cid)?;
        let key = format!("personal:{id}:{scope}:{:x}", Sha1::digest(&profile.cookie));
        let mut cache = self.personal.lock().map_err(|_| "115 用户账号缓存不可用")?;
        if let Some((cached, rapid)) = cache.get(id)
            && cached == &profile
        {
            return Ok((rapid.clone(), key));
        }
        let rapid = Arc::new(Rapid115::new(&profile.cookie, &profile.cid, scope));
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(id.into(), (profile, rapid.clone()));
        Ok((rapid, key))
    }

    fn assigned_resolver(
        &self,
        key: &str,
        cid: &str,
        default: &Rapid115,
    ) -> Result<Arc<Rapid115>, String> {
        let mut cache = self.assigned.lock().map_err(|_| "115 用户目录缓存不可用")?;
        if let Some(rapid) = cache.get(key) {
            return Ok(rapid.clone());
        }
        let rapid = Arc::new(default.in_directory(cid)?);
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(key.to_string(), rapid.clone());
        Ok(rapid)
    }

    pub fn library(&self) -> &Arc<Library> {
        &self.library
    }

    /// The links only: asking again is cheap, the index cost seconds.
    pub fn clear(&self) {
        self.urls.clear();
    }

    /// The rows too, for when a folder changed under us.
    pub fn clear_index(&self) {
        self.library.clear();
    }

    /// Ask 115 who this cookie is: the root listing is the cheapest check.
    pub async fn test(&self) -> Value {
        match driver::list_files(&self.client, "0").await {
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

    /// A URL for the target, minted (or reused, when `fresh` is false).
    pub async fn resolve(
        &self,
        target: &Target,
        user_agent: &str,
        fresh: bool,
    ) -> Result<String, String> {
        self.resolve_for_user(target, user_agent, fresh, None, None)
            .await
    }

    pub(crate) async fn resolve_for_user(
        &self,
        target: &Target,
        user_agent: &str,
        fresh: bool,
        user_id: Option<&str>,
        directory: Option<&str>,
    ) -> Result<String, String> {
        let mut account = user_id.unwrap_or_default().to_string();
        let rapid = if let Some(id) = user_id
            .and_then(|key| key.strip_prefix("personal:"))
            .filter(|_| target.needs_115())
        {
            let (rapid, versioned) = self.personal_resolver(id)?;
            account = versioned;
            Some(rapid)
        } else if let Some(users) = self.rapid_users.as_ref().filter(|_| target.needs_115()) {
            let key = user_id.ok_or("此用户没有配置自己的 115 Cookie")?;
            let default = users.get(key).ok_or("此用户没有配置自己的 115 Cookie")?;
            if let Some(cid) = directory {
                account = format!("{key}:{cid}");
                Some(self.assigned_resolver(&account, cid, default)?)
            } else {
                Some(default.clone())
            }
        } else {
            self.rapid.clone().filter(|_| target.needs_115())
        };
        if let Some(rapid) = rapid {
            let ua = if user_agent.is_empty() {
                &self.ua
            } else {
                user_agent
            };
            let key = &target.value;
            if !fresh && let Some(url) = self.urls.reuse(key, ua, &account) {
                return Ok(url);
            }
            let file = if target.kind == Kind::Path {
                self.lookup(key).await?
            } else {
                FileId {
                    id: String::new(),
                    pickcode: key.clone(),
                }
            };
            let url = rapid.link(&self.client, &self.library, &file, ua).await?;
            self.urls.put(key, ua, &account, &url);
            return Ok(url);
        }
        match target.kind {
            Kind::Http => Ok(target.value.clone()),
            Kind::Local => Err("local paths are served by the proxy".into()),
            Kind::Pickcode => {
                self.link(&target.value, &target.value, user_agent, fresh)
                    .await
            }
            Kind::Path => {
                let file = self.lookup(&target.value).await?;
                self.link(&target.value, &file.pickcode, user_agent, fresh)
                    .await
            }
        }
    }

    async fn link(
        &self,
        key: &str,
        pickcode: &str,
        ua: &str,
        fresh: bool,
    ) -> Result<String, String> {
        let ua = if ua.is_empty() { self.ua.as_str() } else { ua };
        if !fresh {
            // A link minted a moment ago for the same player is handed out
            // again; a burst is capped, because 115 limits concurrent opens.
            if let Some(url) = self.urls.reuse(key, ua, "") {
                return Ok(url);
            }
        }
        match self.mint_now(key, pickcode, ua).await {
            Ok(url) => Ok(url),
            Err(err) => {
                // The link failed: the file may have moved. Refresh the folder
                // once and try the pickcode that is there now.
                if let Some(fresher) = self.refresh_path(key).await?
                    && fresher != pickcode
                {
                    metrics::add(&metrics::REFRESHES);
                    return self.mint_now(key, &fresher, ua).await;
                }
                Err(err)
            }
        }
    }

    /// A file's id and pickcode.
    ///
    /// The index is the truth: a path it already knows costs a few indexed
    /// reads and no request at all. A folder it has never listed is listed
    /// once; a folder that says the file is not there is refreshed once, and
    /// what that returns corrects the tree.
    pub async fn lookup(&self, path: &str) -> Result<FileId, String> {
        if let Some(node) = self.library.find(path)?
            && !node.is_dir
            && node.pickcode.is_some()
        {
            metrics::add(&metrics::INDEX_HITS);
            return Ok(FileId {
                id: node.cid.unwrap_or_default(),
                pickcode: node.pickcode.unwrap_or_default(),
            });
        }
        if let Some((id, pickcode)) = self.library.legacy(path)
            && !pickcode.is_empty()
        {
            return Ok(FileId { id, pickcode });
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
                None => return Err(format!("115 里没有 {segment:?}")),
            };
            if last && !node.is_dir && node.pickcode.is_none() {
                // A row without a pickcode is half-known: ask the folder again.
                node = self
                    .refresh_child(parent, segment)
                    .await?
                    .ok_or_else(|| format!("115 没有给出 {path:?} 的 pickcode"))?;
            }
            if last {
                if node.is_dir {
                    return Err(format!("{path:?} 是目录，不是文件"));
                }
                let Some(pickcode) = node.pickcode else {
                    return Err(format!("115 没有给出 {path:?} 的 pickcode"));
                };
                return Ok(FileId {
                    id: node.cid.unwrap_or_default(),
                    pickcode,
                });
            }
            parent = node.row;
        }
        Err(format!("{path:?} 解析不到文件"))
    }

    /// The child if the folder knows it; lists the folder when it never has.
    async fn child_or_list(&self, parent: i64, name: &str) -> Result<Option<Node>, String> {
        if let Some(node) = self.library.child(parent, name)? {
            return Ok(Some(node));
        }
        if self.library.listed(parent) {
            // Known folder, and the entry is not in it: refresh once. What 115
            // answers then is the new truth, and it also adds what is new.
            return self.refresh_child(parent, name).await;
        }
        self.list_once(parent).await?;
        self.library.child(parent, name)
    }

    /// List a folder again and return the child, unless that was just tried.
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

    /// List a folder the first time it is needed.
    async fn list_once(&self, parent: i64) -> Result<(), String> {
        if self.library.listed(parent) {
            metrics::add(&metrics::LISTING_HITS);
            return Ok(());
        }
        self.list_force(parent).await
    }

    /// One listing per folder at a time: a player probing a cold folder opens
    /// several requests at once and they all want the same answer.
    async fn list_force(&self, parent: i64) -> Result<(), String> {
        let gate = {
            let mut gates = self.gates.lock().map_err(|_| "门闩被锁死".to_string())?;
            gates
                .entry(parent)
                .or_insert_with(|| Arc::new(AsyncMutex::new(())))
                .clone()
        };
        let _held = gate.lock().await;
        let cid = self.library.listing_id(parent);
        metrics::add(&metrics::LISTINGS);
        let items = driver::list_files(&self.client, &cid).await?;
        self.library.store(parent, &cid, &items)
    }

    async fn mint_now(&self, key: &str, pickcode: &str, ua: &str) -> Result<String, String> {
        metrics::add(&metrics::MINTS);
        let url = driver::download_url(&self.client, pickcode, Some(ua)).await?;
        if !url.starts_with("http") {
            return Err(format!("115 没有给出直链: {url}"));
        }
        self.urls.put(key, ua, "", &url);
        Ok(url)
    }

    /// The path changed under us (the pickcode no longer works): refresh the
    /// folder it lives in and return the pickcode that is there now.
    async fn refresh_path(&self, path: &str) -> Result<Option<String>, String> {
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
        let refreshed = self.refresh_child(parent, name).await?;
        Ok(refreshed
            .filter(|node| !node.is_dir)
            .and_then(|node| node.pickcode))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use driver115::driver::Item115;

    fn library() -> Arc<Library> {
        Arc::new(Library::memory(3600).unwrap())
    }

    #[test]
    fn an_http_target_needs_no_account() {
        let client = V115::new("", "", library(), 60, 2, 0);
        let target = Target {
            kind: Kind::Http,
            value: "https://ol.example.com/x.mkv".into(),
            source: "/x".into(),
        };
        let url = futures_lite_block_on(client.resolve(&target, "ua", false));
        assert_eq!(url.unwrap(), "https://ol.example.com/x.mkv");
    }

    #[tokio::test]
    async fn a_path_answers_from_the_rows() {
        let library = library();
        library
            .store(
                ROOT,
                "0",
                &[Item115 {
                    id: "c1".into(),
                    name: "媒体库".into(),
                    is_dir: true,
                    size: 0,
                    pickcode: None,
                }],
            )
            .unwrap();
        let media = library.child(ROOT, "媒体库").unwrap().unwrap();
        library
            .store(
                media.row,
                "c1",
                &[Item115 {
                    id: "f1".into(),
                    name: "片.mkv".into(),
                    is_dir: false,
                    size: 7,
                    pickcode: Some("pc1".into()),
                }],
            )
            .unwrap();

        // No account: every level is in the index, so nothing goes to 115.
        let client = V115::new("", "", library, 60, 2, 0);
        let found = client.lookup("/媒体库/片.mkv").await.unwrap();
        assert_eq!(found.pickcode, "pc1");
        assert_eq!(found.id, "f1");
    }

    fn futures_lite_block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }
}
