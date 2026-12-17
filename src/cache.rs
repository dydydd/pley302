//! Caches: the redirect handed to a player and the PlaybackInfo answer.
//!
//! Both are memory only; what the account holds lives in [`crate::library`].
//!
//! 115 binds a download link to the User-Agent that asked for it, so redirects
//! are keyed by it, and refuses extra concurrent opens of one file, so a minted
//! link is only shared a couple of times in a burst.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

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

#[derive(Debug)]
struct PinnedLink {
    source_id: String,
    user_agent: String,
    url: String,
    last_seen: Instant,
}

/// Links pinned to one media and player.
///
/// A player can pause, seek, stop and resume, or change networks. Once a link
/// has been issued, it stays attached to the same media, device and User-Agent
/// until the entry is cleared or evicted. This deliberately leaves link expiry
/// to the storage provider instead of replacing a working URL mid-playback.
#[derive(Debug)]
pub struct PinnedLinks {
    max_entries: usize,
    map: Mutex<HashMap<(String, String), PinnedLink>>,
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

    pub fn has_prefix(&self, prefix: &str) -> bool {
        let Ok(map) = self.map.lock() else {
            return false;
        };
        map.iter().any(|((original, _, _), entry)| {
            original.starts_with(prefix) && entry.created.elapsed() <= self.ttl
        })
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

impl PinnedLinks {
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(16),
            map: Mutex::new(HashMap::new()),
        }
    }

    fn key(item: &str, device: &str) -> (String, String) {
        (item.to_string(), device.to_string())
    }

    /// Preserve the URL for this media, device and source.
    pub fn remember(&self, item: &str, device: &str, source_id: &str, user_agent: &str, url: &str) {
        let Ok(mut map) = self.map.lock() else {
            return;
        };
        let key = Self::key(item, device);
        if !map.contains_key(&key)
            && map.len() >= self.max_entries
            && let Some(oldest) = map
                .iter()
                .min_by_key(|(_, entry)| entry.last_seen)
                .map(|(key, _)| key.clone())
        {
            map.remove(&oldest);
        }
        let entry = map.entry(key).or_insert_with(|| PinnedLink {
            source_id: source_id.to_string(),
            user_agent: user_agent.to_string(),
            url: url.to_string(),
            last_seen: Instant::now(),
        });
        if !source_id.is_empty() {
            entry.source_id = source_id.to_string();
        }
        entry.user_agent = user_agent.to_string();
        entry.url = url.to_string();
        entry.last_seen = Instant::now();
    }

    /// The pinned URL for this media and player.
    pub fn reuse(
        &self,
        item: &str,
        device: &str,
        source_id: &str,
        user_agent: &str,
    ) -> Option<String> {
        let mut map = self.map.lock().ok()?;
        let entry = map.get_mut(&Self::key(item, device))?;
        if entry.user_agent != user_agent
            || (!source_id.is_empty()
                && !entry.source_id.is_empty()
                && entry.source_id != source_id)
        {
            return None;
        }
        entry.last_seen = Instant::now();
        Some(entry.url.clone())
    }

    /// Forget every pinned URL, for an explicit cache reset.
    pub fn clear(&self) {
        if let Ok(mut map) = self.map.lock() {
            map.clear();
        }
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
    fn a_pinned_link_survives_stop_and_resume() {
        let pins = PinnedLinks::new(64);
        pins.remember("item", "device", "source", "UA", "https://cdn/old");
        assert_eq!(
            pins.reuse("item", "device", "source", "UA").as_deref(),
            Some("https://cdn/old")
        );
        assert_eq!(
            pins.reuse("item", "device", "source", "UA").as_deref(),
            Some("https://cdn/old")
        );
        assert_eq!(pins.reuse("item", "device", "source", "other"), None);
        pins.clear();
        assert_eq!(pins.reuse("item", "device", "source", "UA"), None);
    }
}
