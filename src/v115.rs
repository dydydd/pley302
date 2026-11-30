//! The 115 side, over `driver115`: a path to a file, and a file to the edge's
//! URL. Listing, path lookup and the sealed `downurl` call all live in the
//! crate; what stays here is caching and the per-player rules.

use std::sync::Mutex;

use driver115::{Client, driver};
use serde_json::{Value, json};

use crate::cache::{FileId, IdCache, Redirects};
use crate::mapping::{Kind, Target};

pub struct V115 {
    client: Client,
    ua: String,
    ids: IdCache,
    urls: Redirects,
    dirs: Mutex<Vec<(String, std::time::Instant)>>,
}

fn now_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl V115 {
    pub fn new(cookie: &str, ua: &str, ids: IdCache, reuse_secs: u64, share_limit: usize) -> Self {
        Self {
            client: Client::new(cookie),
            ua: ua.to_string(),
            ids,
            urls: Redirects::new(reuse_secs, share_limit, 4096),
            dirs: Mutex::new(Vec::new()),
        }
    }

    pub fn clear(&self) {
        self.ids.clear();
        self.urls.clear();
        if let Ok(mut dirs) = self.dirs.lock() {
            dirs.clear();
        }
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

    /// A file's id and pickcode, kept for an hour so a folder is walked once.
    pub async fn lookup(&self, path: &str) -> Result<FileId, String> {
        if let Some(found) = self.ids.get(path) {
            return Ok(found);
        }
        let item = driver::resolve_path(&self.client, path).await?;
        if item.is_dir {
            return Err(format!("{path:?} 是目录，不是文件"));
        }
        let pickcode = item
            .pickcode
            .ok_or_else(|| format!("115 没有给出 {path:?} 的 pickcode"))?;
        let entry = FileId {
            id: item.id,
            pickcode,
            saved_at: now_epoch(),
        };
        self.ids.put(path, entry.clone());
        Ok(entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_http_target_needs_no_account() {
        let client = V115::new("", "", IdCache::load(60, None), 60, 2);
        let target = Target {
            kind: Kind::Http,
            value: "https://ol.example.com/x.mkv".into(),
            source: "/x".into(),
        };
        let url = futures_lite_block_on(client.resolve(&target, "ua", false));
        assert_eq!(url.unwrap(), "https://ol.example.com/x.mkv");
    }

    fn futures_lite_block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }
}
