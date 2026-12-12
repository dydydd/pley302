//! The 115 side, over `driver115`: a path to a file, and a file to the edge's
//! URL. The tree of what the account holds lives in [`crate::library`], so a
//! lookup is a few indexed reads and a folder is listed once.

use async_trait::async_trait;
use driver115::{Client, driver};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;

use tokio::sync::Mutex as AsyncMutex;

use crate::cache::Redirects;
use crate::config::P115;
use crate::library::{FileId, Library, Node, ROOT, Stats};
use crate::mapping::{Kind, Target};
use crate::metrics;
use crate::portal_store::Personal115;
use crate::rapid115::Rapid115;
use crate::resolver::{Resolver, Viewer};

/// Indexes the source account and resolves playback against personal bindings.
pub struct V115 {
    client: Client,
    ua: String,
    library: Arc<Library>,
    urls: Redirects,
    personal_server: String,
    source_scope: Option<String>,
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
            personal_server: String::new(),
            source_scope: None,
            personal: Mutex::new(HashMap::new()),
            gates: Mutex::new(std::collections::HashMap::new()),
            guard,
        }
    }

    pub(crate) fn with_source_scope(mut self, scope: &str) -> Self {
        self.source_scope = Some(scope.to_string());
        self
    }

    pub(crate) fn with_personal_accounts(mut self, server: &str) -> Self {
        self.personal_server = server.to_string();
        self
    }

    fn personal_resolver(&self, id: &str) -> Result<Option<(Arc<Rapid115>, String)>, String> {
        use sha1::{Digest, Sha1};
        let Some(profile) = self.library.personal_account(&self.personal_server, id)? else {
            return Ok(None);
        };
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
            return Ok(Some((rapid.clone(), key)));
        }
        let rapid = Arc::new(Rapid115::new(&profile.cookie, &profile.cid, scope));
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(id.into(), (profile, rapid.clone()));
        Ok(Some((rapid, key)))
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
        let _ = self
            .library
            .clear_source_index(self.source_scope.as_deref());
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

    /// A file's id and pickcode.
    ///
    /// The index is the truth: a path it already knows costs a few indexed
    /// reads and no request at all. A folder it has never listed is listed
    /// once; a folder that says the file is not there is refreshed once, and
    /// what that returns corrects the tree.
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
        metrics::add(&metrics::REFRESHES);
        let found = self.library.child(parent, name)?;
        if found.is_none() {
            self.library
                .mark_source_absent(self.source_scope.as_deref(), parent)?;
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
        self.library
            .check_source_scope(self.source_scope.as_deref())?;
        let cid = self.library.listing_id(parent);
        metrics::add(&metrics::LISTINGS);
        let items = driver::list_files(&self.client, &cid).await?;
        self.library
            .store_source_115(self.source_scope.as_deref(), parent, &cid, &items)
    }
}

#[async_trait]
impl Resolver for V115 {
    async fn resolve_for_user(
        &self,
        target: &Target,
        user_agent: &str,
        fresh: bool,
        viewer: Viewer<'_>,
    ) -> Result<Option<String>, String> {
        self.library
            .check_source_scope(self.source_scope.as_deref())?;
        let Some((destination, account)) = self.personal_resolver(viewer.id)? else {
            return Ok(None);
        };
        let ua = if user_agent.is_empty() {
            &self.ua
        } else {
            user_agent
        };
        let key = &target.value;
        let session_key = format!("{account}:{}", viewer.session);
        let cache_key = format!("{:?}:{key}", target.kind);
        if !fresh && let Some(url) = self.urls.reuse(&cache_key, ua, &session_key) {
            return Ok(Some(url));
        }
        let file = match target.kind {
            Kind::Path => self.lookup(key).await?,
            Kind::Pickcode => FileId {
                id: String::new(),
                pickcode: key.clone(),
            },
            _ => return Err("此路径不使用 115".into()),
        };
        let url = destination
            .link(&self.client, &self.library, &file, ua, viewer.session)
            .await?;
        self.library
            .check_source_scope(self.source_scope.as_deref())?;
        self.urls.put(&cache_key, ua, &session_key, &url);
        Ok(Some(url))
    }

    fn clear(&self) {
        Self::clear(self);
    }

    fn clear_url(&self, url: &str) {
        self.urls.drop_url(url);
    }

    fn clear_index(&self) {
        Self::clear_index(self);
    }

    fn stats(&self) -> Stats {
        self.library.stats()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use driver115::driver::Item115;

    fn library() -> Arc<Library> {
        Arc::new(Library::memory(3600).unwrap())
    }

    #[tokio::test]
    async fn an_unbound_user_never_borrows_the_source_account() {
        let library = library();
        let client = V115::new("UID=1_A1_test", "ua", library.clone(), 60, 2, 0)
            .with_personal_accounts("emby");
        let binding = Personal115 {
            cookie: "UID=2_A1_test".into(),
            cid: "0".into(),
            folder: "根目录".into(),
        };
        library
            .save_personal_account("emby", "alice", &binding, None)
            .unwrap();
        let target = Target {
            kind: Kind::Pickcode,
            value: "test".into(),
            source: "/x".into(),
        };
        assert_eq!(
            client
                .resolve_for_user(
                    &target,
                    "ua",
                    false,
                    Viewer {
                        id: "bob",
                        name: Some("bob"),
                        session: "device-1",
                    },
                )
                .await
                .unwrap(),
            None
        );
        library.remove_personal_account("emby", "alice").unwrap();
        assert_eq!(
            client
                .resolve_for_user(
                    &target,
                    "ua",
                    false,
                    Viewer {
                        id: "alice",
                        name: Some("alice"),
                        session: "device-1",
                    },
                )
                .await
                .unwrap(),
            None
        );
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
}
