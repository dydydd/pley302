//! The 115 side, over `driver115`: a path to a file, and a file to the edge's
//! URL. The tree of what the account holds lives in [`crate::library`], so a
//! lookup is a few indexed reads and a folder is listed once.

use driver115::{Client, driver};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::cache::Redirects;
use crate::library::{FileId, Library, ROOT};
use crate::mapping::{Kind, Target};

pub struct V115 {
    client: Client,
    ua: String,
    library: Arc<Library>,
    urls: Redirects,
}

impl V115 {
    pub fn new(
        cookie: &str,
        ua: &str,
        library: Arc<Library>,
        reuse_secs: u64,
        share_limit: usize,
    ) -> Self {
        Self {
            client: Client::new(cookie),
            ua: ua.to_string(),
            library,
            urls: Redirects::new(reuse_secs, share_limit, 4096),
        }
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
        let url = driver::download_url(&self.client, pickcode, Some(ua)).await?;
        if !url.starts_with("http") {
            return Err(format!("115 没有给出直链: {url}"));
        }
        self.urls.put(key, ua, "", &url);
        Ok(url)
    }

    /// A file's id and pickcode: rows first, one folder listing if a level is
    /// missing or has aged out.
    pub async fn lookup(&self, path: &str) -> Result<FileId, String> {
        if let Some(node) = self.library.find(path)? {
            if node.is_dir {
                return Err(format!("{path:?} 是目录，不是文件"));
            }
            if let Some(pickcode) = node.pickcode {
                return Ok(FileId {
                    id: node.cid.unwrap_or_default(),
                    pickcode,
                });
            }
        }
        // What an earlier run wrote down, before the tree existed.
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
            let mut node = self.library.child(parent, segment)?;
            let stale = match &node {
                Some(node) => !self.library.fresh(node),
                None => true,
            };
            if stale {
                let cid = self.library.listing_id(parent);
                let items = driver::list_files(&self.client, &cid).await?;
                self.library.store(parent, &items)?;
                node = self.library.child(parent, segment)?;
            }
            let node = node.ok_or_else(|| format!("115 里没有 {segment:?}"))?;
            if last {
                if node.is_dir {
                    return Err(format!("{path:?} 是目录，不是文件"));
                }
                let pickcode = node
                    .pickcode
                    .ok_or_else(|| format!("115 没有给出 {path:?} 的 pickcode"))?;
                return Ok(FileId {
                    id: node.cid.unwrap_or_default(),
                    pickcode,
                });
            }
            parent = node.row;
        }
        Err(format!("{path:?} 解析不到文件"))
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
        let client = V115::new("", "", library(), 60, 2);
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
        let client = V115::new("", "", library, 60, 2);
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
