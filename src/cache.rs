//! Caches: the redirect handed to a player and the PlaybackInfo answer.
//!
//! Both are memory only; what the account holds lives in [`crate::library`].
//!
//! 115 binds a download link to the User-Agent that asked for it, so redirects
//! are keyed by it, and refuses extra concurrent opens of one file, so a minted
//! link is only shared a couple of times in a burst.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static NEXT_REDIRECT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct RedirectEntry {
    id: u64,
    pub url: String,
    pub created: Instant,
    pub last: Instant,
    pub handed: usize,
    pub original_url: String,
    pub user_agent: String,
    pub device_id: String,
}

impl RedirectEntry {
    pub(crate) fn key(&self) -> String {
        format!("redirect:{}", self.id)
    }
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
        let key = Self::key(original, ua, device);
        if map.len() >= self.max_entries && !map.contains_key(&key) {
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
        let id = map.get(&key).filter(|entry| entry.url == url).map_or_else(
            || NEXT_REDIRECT_ID.fetch_add(1, Ordering::Relaxed),
            |entry| entry.id,
        );
        map.insert(
            key,
            RedirectEntry {
                id,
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

    pub(crate) fn has_prefix(&self, prefix: &str) -> bool {
        let Ok(map) = self.map.lock() else {
            return false;
        };
        map.iter().any(|((original, _, _), entry)| {
            original.starts_with(prefix) && entry.created.elapsed() <= self.ttl
        })
    }

    pub(crate) fn active_count(&self) -> usize {
        self.map
            .lock()
            .map(|map| {
                map.values()
                    .filter(|entry| entry.created.elapsed() <= self.ttl)
                    .count()
            })
            .unwrap_or_default()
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
        !self.remove_entries(printable).is_empty()
    }

    pub(crate) fn remove_entries(&self, printable: &str) -> Vec<RedirectEntry> {
        let Ok(mut map) = self.map.lock() else {
            return Vec::new();
        };
        if let Some(id) = printable
            .strip_prefix("redirect:")
            .and_then(|id| id.parse::<u64>().ok())
        {
            return map
                .extract_if(|_, entry| entry.id == id)
                .map(|(_, entry)| entry)
                .collect();
        }
        map.extract_if(|(original, ua, device), _| {
            original == printable || format!("{device}:{original}:{ua}") == printable
        })
        .map(|(_, entry)| entry)
        .collect()
    }

    pub(crate) fn drop_url(&self, url: &str) {
        if let Ok(mut map) = self.map.lock() {
            map.retain(|_, entry| entry.url != url);
        }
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
    capacity: usize,
    map: Mutex<HashMap<String, (V, Instant)>>,
}

impl<V: Clone> Ttl<V> {
    pub fn new(ttl_secs: u64) -> Self {
        Self::with_capacity(ttl_secs, 4096)
    }

    pub fn with_capacity(ttl_secs: u64, capacity: usize) -> Self {
        Self {
            ttl: Duration::from_secs(ttl_secs.max(1)),
            capacity: capacity.max(1),
            map: Mutex::new(HashMap::new()),
        }
    }

    pub fn get(&self, key: &str) -> Option<V> {
        let mut map = self.map.lock().ok()?;
        let (value, stored) = map.get(key)?;
        if stored.elapsed() < self.ttl {
            return Some(value.clone());
        }
        map.remove(key);
        None
    }

    pub fn put(&self, key: &str, value: V) {
        let Ok(mut map) = self.map.lock() else { return };
        let now = Instant::now();
        if map.len() >= self.capacity && !map.contains_key(key) {
            map.retain(|_, (_, stored)| now.duration_since(*stored) < self.ttl);
            if map.len() >= self.capacity
                && let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, (_, stored))| *stored)
                    .map(|(key, _)| key.clone())
            {
                map.remove(&oldest);
            }
        }
        map.insert(key.to_string(), (value, now));
    }

    pub fn clear(&self) {
        if let Ok(mut map) = self.map.lock() {
            map.clear();
        }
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
    fn a_session_prefix_can_detect_a_changed_network_entry() {
        let cache = Redirects::new(60, 2, 64);
        cache.put("session:198.51.100.10", "UA", "device", "https://cdn/first");
        assert!(cache.has_prefix("session:"));
        assert!(!cache.has_prefix("other:"));
    }

    #[test]
    fn playback_cache_bounds_entries_and_discards_expired_values() {
        let cache = Ttl::with_capacity(60, 2);
        cache.put("old", 1);
        cache.put("new", 2);
        cache.map.lock().unwrap().get_mut("old").unwrap().1 =
            Instant::now() - Duration::from_secs(60);
        cache.put("other", 3);
        assert_eq!(cache.get("old"), None);
        assert_eq!(cache.get("new"), Some(2));
        assert_eq!(cache.get("other"), Some(3));
        cache.put("latest", 4);
        assert_eq!(cache.map.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_redirect_entry_id_tracks_one_signed_url() {
        let cache = Redirects::new(60, 2, 64);
        cache.put("/v", "UA", "device", "https://cdn/first");
        let first = cache.snapshot()[0].key();
        cache.put("/v", "UA", "device", "https://cdn/first");
        assert_eq!(cache.snapshot()[0].key(), first);

        cache.put("/v", "UA", "device", "https://cdn/next");
        assert!(cache.remove_entries(&first).is_empty());
        let second = cache.snapshot()[0].key();
        assert_ne!(second, first);
        assert_eq!(cache.remove_entries(&second)[0].url, "https://cdn/next");

        cache.put("/v", "UA", "device", "https://cdn/removed");
        cache.put("/v", "UA", "other", "https://cdn/keep");
        cache.drop_url("https://cdn/removed");
        assert_eq!(cache.snapshot()[0].url, "https://cdn/keep");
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
}
