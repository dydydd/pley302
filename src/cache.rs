//! Caches: the redirect handed to a player and the PlaybackInfo answer.
//!
//! Both are memory only; what the account holds lives in [`crate::library`].
//!
//! 115 binds a download link to the User-Agent that asked for it, so redirects
//! are keyed by it, and refuses extra concurrent opens of one file, so a minted
//! link is only shared a couple of times in a burst.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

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

/// The stable identity of one playback lease.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct PlaybackLeaseKey {
    pub token_hash: String,
    pub item_id: String,
    pub source_id: String,
    pub play_session_id: String,
}

/// A playback URL pinned until the matching playback report says it stopped.
#[derive(Clone, Debug)]
pub struct PlaybackLease {
    pub url: String,
    pub user_agent: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlaybackLeaseError {
    Resolver(String),
    Storage(String),
}

impl fmt::Display for PlaybackLeaseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Resolver(err) | Self::Storage(err) => formatter.write_str(err),
        }
    }
}

#[derive(Debug)]
struct LeaseEntry {
    lease: PlaybackLease,
    last_seen: Instant,
}

/// Playback URLs live until `Sessions/Playing/Stopped` rather than until the
/// short redirect-cache TTL elapses.
#[derive(Debug)]
pub struct PlaybackLeases {
    inner: Mutex<LeaseInner>,
    gates: Mutex<HashMap<PlaybackLeaseKey, Arc<AsyncMutex<()>>>>,
    max_entries: usize,
    stale_after: Duration,
}

#[derive(Debug, Default)]
struct LeaseInner {
    entries: HashMap<PlaybackLeaseKey, LeaseEntry>,
    inflight: HashSet<PlaybackLeaseKey>,
    stopped: HashSet<PlaybackLeaseKey>,
}

/// Releases the per-lease gate when a request future is cancelled while a
/// resolver is still running.
struct PlaybackAttempt<'a> {
    leases: &'a PlaybackLeases,
    key: PlaybackLeaseKey,
    gate: Option<Arc<AsyncMutex<()>>>,
    guard: Option<OwnedMutexGuard<()>>,
    inflight: bool,
}

impl Drop for PlaybackAttempt<'_> {
    fn drop(&mut self) {
        if self.inflight
            && let Ok(mut inner) = self.leases.inner.lock()
        {
            inner.inflight.remove(&self.key);
            inner.stopped.remove(&self.key);
        }
        let guard = self.guard.take();
        drop(guard);
        let gate = self.gate.take();
        drop(gate);
        self.leases.remove_unused_gate(&self.key);
    }
}

impl PlaybackLeases {
    pub fn new(max_entries: usize) -> Self {
        Self {
            inner: Mutex::new(LeaseInner::default()),
            gates: Mutex::new(HashMap::new()),
            max_entries: max_entries.max(16),
            stale_after: Duration::from_secs(24 * 60 * 60),
        }
    }

    pub fn get(&self, key: &PlaybackLeaseKey) -> Option<PlaybackLease> {
        let mut inner = self.inner.lock().ok()?;
        let now = Instant::now();
        let lease = inner.entries.get_mut(key)?;
        if now.duration_since(lease.last_seen) > self.stale_after {
            inner.entries.remove(key);
            return None;
        }
        lease.last_seen = now;
        Some(lease.lease.clone())
    }

    fn put(
        inner: &mut LeaseInner,
        max_entries: usize,
        stale_after: Duration,
        key: PlaybackLeaseKey,
        lease: PlaybackLease,
    ) {
        let now = Instant::now();
        inner
            .entries
            .retain(|_, entry| now.duration_since(entry.last_seen) <= stale_after);
        if inner.entries.len() >= max_entries
            && !inner.entries.contains_key(&key)
            && let Some(oldest) = inner
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_seen)
                .map(|(key, _)| key.clone())
        {
            inner.entries.remove(&oldest);
        }
        inner.entries.insert(
            key,
            LeaseEntry {
                lease,
                last_seen: now,
            },
        );
    }

    fn gate(&self, key: &PlaybackLeaseKey) -> Result<Arc<AsyncMutex<()>>, PlaybackLeaseError> {
        let mut gates = self
            .gates
            .lock()
            .map_err(|_| PlaybackLeaseError::Storage("播放租约并发锁不可用".into()))?;
        Ok(gates
            .entry(key.clone())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone())
    }

    fn remove_unused_gate(&self, key: &PlaybackLeaseKey) {
        if let Ok(mut gates) = self.gates.lock()
            && gates
                .get(key)
                .is_some_and(|gate| Arc::strong_count(gate) == 1)
        {
            gates.remove(key);
        }
    }

    /// Resolve one playback URL. Concurrent first requests share one resolver
    /// call, and a stopped request cannot repopulate the lease.
    pub async fn get_or_resolve<F, Fut>(
        &self,
        key: PlaybackLeaseKey,
        user_agent: &str,
        resolve: F,
    ) -> Result<PlaybackLease, PlaybackLeaseError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<String, String>>,
    {
        if let Some(lease) = self.get(&key) {
            return Ok(lease);
        }
        let gate = self.gate(&key)?;
        let guard = gate.clone().lock_owned().await;
        let mut attempt = PlaybackAttempt {
            leases: self,
            key: key.clone(),
            gate: Some(gate),
            guard: Some(guard),
            inflight: false,
        };
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| PlaybackLeaseError::Storage("播放租约缓存不可用".into()))?;
            inner.stopped.remove(&key);
            inner.inflight.insert(key.clone());
        }
        attempt.inflight = true;
        if let Some(lease) = self.get(&key) {
            return Ok(lease);
        }

        let resolved = resolve().await.map_err(PlaybackLeaseError::Resolver);
        match resolved {
            Ok(url) => {
                let lease = PlaybackLease {
                    url,
                    user_agent: user_agent.to_owned(),
                };
                let mut inner = self
                    .inner
                    .lock()
                    .map_err(|_| PlaybackLeaseError::Storage("播放租约缓存不可用".into()))?;
                let stopped = inner.stopped.remove(&key);
                if !stopped {
                    Self::put(
                        &mut inner,
                        self.max_entries,
                        self.stale_after,
                        key.clone(),
                        lease.clone(),
                    );
                }
                drop(inner);
                Ok(lease)
            }
            Err(err) => {
                if let Ok(mut inner) = self.inner.lock() {
                    inner.stopped.remove(&key);
                }
                Err(err)
            }
        }
    }

    /// Release the matching playback. Explicit play sessions must agree so a
    /// second playback window is not cleared by the first.
    pub fn stop(&self, token_hash: &str, item_id: &str, play_session_id: &str) -> usize {
        let Ok(mut inner) = self.inner.lock() else {
            return 0;
        };
        let stopped: Vec<PlaybackLeaseKey> = inner
            .entries
            .keys()
            .chain(inner.inflight.iter())
            .filter(|key| {
                key.token_hash == token_hash
                    && key.item_id == item_id
                    && (play_session_id.is_empty()
                        || key.play_session_id.is_empty()
                        || key.play_session_id == play_session_id)
            })
            .cloned()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        for key in &stopped {
            inner.entries.remove(key);
            if inner.inflight.contains(key) {
                inner.stopped.insert(key.clone());
            }
        }
        stopped.len()
    }

    pub fn clear(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            let inflight: Vec<_> = inner.inflight.iter().cloned().collect();
            inner.entries.clear();
            inner.stopped.extend(inflight);
        }
    }

    pub fn active_count(&self) -> usize {
        let now = Instant::now();
        self.inner
            .lock()
            .map(|mut inner| {
                inner
                    .entries
                    .retain(|_, entry| now.duration_since(entry.last_seen) <= self.stale_after);
                inner.entries.len()
            })
            .unwrap_or_default()
    }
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

    fn lease_key(play_session_id: &str) -> PlaybackLeaseKey {
        PlaybackLeaseKey {
            token_hash: "token".into(),
            item_id: "item".into(),
            source_id: "source".into(),
            play_session_id: play_session_id.into(),
        }
    }

    #[tokio::test]
    async fn concurrent_requests_for_one_lease_resolve_only_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let cache = Arc::new(PlaybackLeases::new(64));
        let resolutions = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let cache = cache.clone();
            let resolutions = resolutions.clone();
            tasks.push(tokio::spawn(async move {
                cache
                    .get_or_resolve(lease_key("play-1"), "UA", || async move {
                        resolutions.fetch_add(1, Ordering::Relaxed);
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        Ok("https://cdn/one".into())
                    })
                    .await
            }));
        }
        for task in tasks {
            assert_eq!(task.await.unwrap().unwrap().url, "https://cdn/one");
        }
        assert_eq!(resolutions.load(Ordering::Relaxed), 1);
        assert_eq!(cache.active_count(), 1);
    }

    #[tokio::test]
    async fn stopping_one_play_session_does_not_clear_another_window() {
        let cache = PlaybackLeases::new(64);
        for session in ["play-1", "play-2"] {
            cache
                .get_or_resolve(lease_key(session), "UA", || async {
                    Ok(format!("https://cdn/{session}"))
                })
                .await
                .unwrap();
        }

        assert_eq!(cache.stop("token", "item", "play-1"), 1);
        assert!(cache.get(&lease_key("play-1")).is_none());
        assert_eq!(
            cache.get(&lease_key("play-2")).unwrap().url,
            "https://cdn/play-2"
        );
    }

    #[tokio::test]
    async fn a_cancelled_resolution_releases_its_gate_without_caching_a_link() {
        use tokio::sync::Notify;

        let cache = Arc::new(PlaybackLeases::new(64));
        let started = Arc::new(Notify::new());
        let task = {
            let cache = cache.clone();
            let started = started.clone();
            tokio::spawn(async move {
                cache
                    .get_or_resolve(lease_key("play-1"), "UA", || async move {
                        started.notify_one();
                        std::future::pending::<Result<String, String>>().await
                    })
                    .await
            })
        };
        started.notified().await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());

        {
            let inner = cache.inner.lock().unwrap();
            assert!(inner.inflight.is_empty());
            assert!(inner.entries.is_empty());
        }
        assert!(cache.gates.lock().unwrap().is_empty());
        assert_eq!(
            cache
                .get_or_resolve(lease_key("play-1"), "UA", || async {
                    Ok("https://cdn/fresh".into())
                })
                .await
                .unwrap()
                .url,
            "https://cdn/fresh"
        );
    }
}
