//! Caches: the redirect handed to a player, the PlaybackInfo answer, and the
//! 115 path -> file id walk.
//!
//! 115 binds a download link to the User-Agent that asked for it, so redirects
//! are keyed by it, and refuses extra concurrent opens of one file, so a minted
//! link is only shared a couple of times in a burst.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct RedirectEntry {
    pub url: String,
    pub created: Instant,
    pub last: Instant,
    pub handed: usize,
    pub original_url: String,
    pub user_agent: String,
    pub device_id: String,
}

#[derive(Debug)]
pub struct Redirects {
    ttl: Duration,
    share_limit: usize,
    max_entries: usize,
    map: Mutex<HashMap<(String, String, String), RedirectEntry>>,
}

impl Redirects {
    pub fn new(ttl_secs: u64, share_limit: usize, max_entries: usize) -> Self {
        Self {
            ttl: Duration::from_secs(ttl_secs.max(1)),
            share_limit: share_limit.max(1),
            max_entries: max_entries.max(16),
            map: Mutex::new(HashMap::new()),
        }
    }

    fn key(original: &str, ua: &str, device: &str) -> (String, String, String) {
        (original.to_string(), ua.to_string(), device.to_string())
    }

    /// A link minted moments ago, for sequential use; a burst within two
    /// seconds is capped by the share limit.
    pub fn reuse(&self, original: &str, ua: &str, device: &str) -> Option<String> {
        let mut map = self.map.lock().ok()?;
        let entry = map.get_mut(&Self::key(original, ua, device))?;
        if entry.created.elapsed() > self.ttl {
            map.remove(&Self::key(original, ua, device));
            return None;
        }
        let spaced = entry.last.elapsed() > Duration::from_secs(2);
        if spaced || entry.handed < self.share_limit {
            entry.handed = if spaced { 1 } else { entry.handed + 1 };
            entry.last = Instant::now();
            return Some(entry.url.clone());
        }
        None
    }

    pub fn put(&self, original: &str, ua: &str, device: &str, url: &str) {
        let Ok(mut map) = self.map.lock() else { return };
        if map.len() >= self.max_entries {
            let now = Instant::now();
            map.retain(|_, entry| now.duration_since(entry.created) < self.ttl);
            if map.len() >= self.max_entries
                && let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, entry)| entry.created)
                    .map(|(key, _)| key.clone())
            {
                map.remove(&oldest);
            }
        }
        map.insert(
            Self::key(original, ua, device),
            RedirectEntry {
                url: url.to_string(),
                created: Instant::now(),
                last: Instant::now(),
                handed: 1,
                original_url: original.to_string(),
                user_agent: ua.to_string(),
                device_id: device.to_string(),
            },
        );
    }

    pub fn get(&self, original: &str, ua: &str, device: &str) -> Option<String> {
        let map = self.map.lock().ok()?;
        map.get(&Self::key(original, ua, device))
            .filter(|entry| entry.created.elapsed() <= self.ttl)
            .map(|entry| entry.url.clone())
    }

    pub fn snapshot(&self) -> Vec<RedirectEntry> {
        let Ok(map) = self.map.lock() else {
            return Vec::new();
        };
        map.values()
            .filter(|entry| entry.created.elapsed() <= self.ttl)
            .cloned()
            .collect()
    }

    pub fn drop_key(&self, printable: &str) -> bool {
        let Ok(mut map) = self.map.lock() else {
            return false;
        };
        let before = map.len();
        map.retain(|(original, ua, device), _| {
            let joined = format!("{device}:{original}:{ua}");
            joined != printable && original != printable
        });
        before != map.len()
    }

    pub fn clear(&self) {
        if let Ok(mut map) = self.map.lock() {
            map.clear();
        }
    }

    pub fn ttl_secs(&self) -> u64 {
        self.ttl.as_secs()
    }
}

/// A small TTL map, for PlaybackInfo answers.
#[derive(Debug)]
pub struct Ttl<V> {
    ttl: Duration,
    map: Mutex<HashMap<String, (V, Instant)>>,
}

impl<V: Clone> Ttl<V> {
    pub fn new(ttl_secs: u64) -> Self {
        Self {
            ttl: Duration::from_secs(ttl_secs.max(1)),
            map: Mutex::new(HashMap::new()),
        }
    }

    pub fn get(&self, key: &str) -> Option<V> {
        let map = self.map.lock().ok()?;
        map.get(key)
            .filter(|(_, at)| at.elapsed() <= self.ttl)
            .map(|(value, _)| value.clone())
    }

    pub fn put(&self, key: &str, value: V) {
        if let Ok(mut map) = self.map.lock() {
            map.insert(key.to_string(), (value, Instant::now()));
        }
    }

    pub fn clear(&self) {
        if let Ok(mut map) = self.map.lock() {
            map.clear();
        }
    }
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FileId {
    pub id: String,
    pub pickcode: String,
    pub saved_at: u64,
}

/// 115 path -> file id and pickcode, kept across restarts when a file is given.
#[derive(Debug)]
pub struct IdCache {
    ttl: Duration,
    file: Option<std::path::PathBuf>,
    map: Mutex<HashMap<String, FileId>>,
    dirty: Mutex<bool>,
}

impl IdCache {
    pub fn load(ttl_secs: u64, file: Option<std::path::PathBuf>) -> Self {
        let mut map = HashMap::new();
        if let Some(path) = &file
            && let Ok(text) = std::fs::read_to_string(path)
            && let Ok(parsed) = serde_json::from_str::<HashMap<String, FileId>>(&text)
        {
            let now = now_epoch();
            for (key, entry) in parsed {
                if now.saturating_sub(entry.saved_at) < ttl_secs {
                    map.insert(key, entry);
                }
            }
        }
        Self {
            ttl: Duration::from_secs(ttl_secs.max(60)),
            file,
            map: Mutex::new(map),
            dirty: Mutex::new(false),
        }
    }

    pub fn get(&self, path: &str) -> Option<FileId> {
        let map = self.map.lock().ok()?;
        map.get(path)
            .filter(|entry| now_epoch().saturating_sub(entry.saved_at) < self.ttl.as_secs())
            .cloned()
    }

    pub fn put(&self, path: &str, entry: FileId) {
        if let Ok(mut map) = self.map.lock() {
            map.insert(path.to_string(), entry);
        }
        if let Ok(mut dirty) = self.dirty.lock() {
            *dirty = true;
        }
        self.save(false);
    }

    pub fn save(&self, force: bool) {
        let Some(path) = &self.file else { return };
        let Ok(mut dirty) = self.dirty.lock() else {
            return;
        };
        if !*dirty && !force {
            return;
        }
        let Ok(map) = self.map.lock() else { return };
        let serialisable: HashMap<&String, &FileId> = map.iter().collect();
        if let Ok(text) = serde_json::to_string(&serialisable) {
            if let Some(directory) = path.parent() {
                let _ = std::fs::create_dir_all(directory);
            }
            if std::fs::write(path, text).is_ok() {
                *dirty = false;
            }
        }
    }

    pub fn clear(&self) {
        if let Ok(mut map) = self.map.lock() {
            map.clear();
        }
    }

    pub fn len(&self) -> usize {
        self.map.lock().map(|map| map.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_is_shared_in_a_burst_then_minted_again() {
        let cache = Redirects::new(60, 2, 64);
        cache.put("/v", "UA", "d", "u1");
        assert_eq!(cache.reuse("/v", "UA", "d").as_deref(), Some("u1"));
        assert_eq!(cache.reuse("/v", "UA", "d"), None);
        cache.clear();
        assert_eq!(cache.reuse("/v", "UA", "d"), None);
    }

    #[test]
    fn keyed_by_device_and_agent() {
        let cache = Redirects::new(60, 2, 64);
        cache.put("/v", "UA", "d1", "u1");
        assert_eq!(cache.get("/v", "UA", "d2"), None);
        assert_eq!(cache.get("/v", "other", "d1"), None);
        assert_eq!(cache.get("/v", "UA", "d1").as_deref(), Some("u1"));
    }

    #[test]
    fn snapshot_lists_what_the_panel_shows() {
        let cache = Redirects::new(60, 2, 64);
        cache.put("/v", "UA", "dev", "https://cdn/x");
        let entries = cache.snapshot();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].url, "https://cdn/x");
        assert_eq!(entries[0].device_id, "dev");
        assert!(cache.drop_key("dev:/v:UA"));
        assert!(cache.snapshot().is_empty());
    }

    #[test]
    fn file_ids_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("pley302-ids-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ids.json");
        {
            let cache = IdCache::load(3600, Some(path.clone()));
            cache.put(
                "/a/b.mkv",
                FileId {
                    id: "1".into(),
                    pickcode: "pc".into(),
                    saved_at: now_epoch(),
                },
            );
            cache.save(true);
        }
        let reloaded = IdCache::load(3600, Some(path));
        assert_eq!(
            reloaded.get("/a/b.mkv").map(|entry| entry.pickcode),
            Some("pc".into())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
