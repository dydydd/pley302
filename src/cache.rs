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
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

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

/// The stable identity of one playback lease.
///
/// The client IP is deliberately absent. It is only telemetry: a player that
/// changes between Wi-Fi and cellular must keep the URL minted for the current
/// playback.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct PlaybackLeaseKey {
    pub server: String,
    pub user_id: String,
    pub token_hash: String,
    pub purpose: String,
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
    /// The verified media user has not bound a cloud-drive playback account.
    Unbound,
    /// The cloud-drive resolver rejected or failed the request.
    Resolver(String),
    /// The in-process lease store could not be read or written.
    Storage(String),
}

impl fmt::Display for PlaybackLeaseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unbound => formatter.write_str("尚未绑定网盘播放账号"),
            Self::Resolver(err) | Self::Storage(err) => formatter.write_str(err),
        }
    }
}

#[derive(Debug)]
struct LeaseEntry {
    lease: PlaybackLease,
    last_seen: Instant,
}

/// Playback leases are intentionally more persistent than ordinary redirect
/// caches. Their normal lifetime ends at `Sessions/Playing/Stopped`, not when a
/// short cache TTL elapses.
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

/// Releases the per-lease gate even when a waiting client disconnects and the
/// request future is dropped before resolution finishes.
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
    ) -> Result<(), String> {
        let now = Instant::now();
        inner
            .entries
            .retain(|_, entry| now.duration_since(entry.last_seen) <= stale_after);
        if inner.entries.len() >= max_entries && !inner.entries.contains_key(&key) {
            return Err("播放租约缓存已满".into());
        }
        inner.entries.insert(
            key,
            LeaseEntry {
                lease,
                last_seen: now,
            },
        );
        Ok(())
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

    /// Return the pointer for this playback. When it does not exist yet, only
    /// one concurrent request may call the resolver.
    pub async fn get_or_resolve<F, Fut>(
        &self,
        key: PlaybackLeaseKey,
        user_agent: &str,
        resolve: F,
    ) -> Result<PlaybackLease, PlaybackLeaseError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Option<String>, String>>,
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
            Ok(Some(url)) => {
                let lease = PlaybackLease {
                    url,
                    user_agent: user_agent.to_owned(),
                };
                let mut inner = self
                    .inner
                    .lock()
                    .map_err(|_| PlaybackLeaseError::Storage("播放租约缓存不可用".into()))?;
                // A Stopped event while the resolver was in flight must not
                // resurrect the old playback. The current response can still
                // use the URL, but the next request starts a new lease.
                if inner.stopped.remove(&key) {
                    Ok(lease)
                } else {
                    Self::put(
                        &mut inner,
                        self.max_entries,
                        self.stale_after,
                        key.clone(),
                        lease.clone(),
                    )
                    .map_err(PlaybackLeaseError::Storage)
                    .map(|()| lease)
                }
            }
            Ok(None) => Err(PlaybackLeaseError::Unbound),
            Err(err) => Err(err),
        }
    }

    fn matches_stop(
        key: &PlaybackLeaseKey,
        server: &str,
        token_hash: &str,
        item_id: &str,
        play_session_id: &str,
    ) -> bool {
        if key.server != server || key.token_hash != token_hash || key.item_id != item_id {
            return false;
        }
        play_session_id.is_empty()
            || key.play_session_id.is_empty()
            || key.play_session_id == play_session_id
    }

    /// Release leases belonging to one stopped playback.
    ///
    /// Token hash, server and item scope the removal. When both sides carry a
    /// PlaySessionId, it must match so another playback window stays pinned.
    /// Older clients that omit it fall back to the token/login scope.
    pub fn stop(
        &self,
        server: &str,
        token_hash: &str,
        item_id: &str,
        play_session_id: &str,
    ) -> usize {
        let Ok(mut inner) = self.inner.lock() else {
            return 0;
        };
        let stopped: Vec<PlaybackLeaseKey> = inner
            .entries
            .keys()
            .chain(inner.inflight.iter())
            .filter(|key| Self::matches_stop(key, server, token_hash, item_id, play_session_id))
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

    /// Drop every active lease and make in-flight resolutions finish without
    /// repopulating the cache.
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

    fn lease_key(play_session_id: &str) -> PlaybackLeaseKey {
        PlaybackLeaseKey {
            server: "server".into(),
            user_id: "user".into(),
            token_hash: "token".into(),
            purpose: "stream".into(),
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
                        Ok(Some("https://cdn/one".into()))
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
                        std::future::pending::<Result<Option<String>, String>>().await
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
                    Ok(Some("https://cdn/fresh".into()))
                })
                .await
                .unwrap()
                .url,
            "https://cdn/fresh"
        );
    }

    #[tokio::test]
    async fn stopping_one_play_session_does_not_clear_another_window() {
        let cache = PlaybackLeases::new(64);
        for session in ["play-1", "play-2"] {
            cache
                .get_or_resolve(lease_key(session), "UA", || async {
                    Ok(Some(format!("https://cdn/{session}")))
                })
                .await
                .unwrap();
        }

        assert_eq!(cache.stop("server", "token", "item", "play-1"), 1);
        assert!(cache.get(&lease_key("play-1")).is_none());
        assert_eq!(
            cache.get(&lease_key("play-2")).unwrap().url,
            "https://cdn/play-2"
        );
    }

    #[tokio::test]
    async fn stopping_an_inflight_resolution_does_not_invalidate_another_playback() {
        use tokio::sync::Notify;

        let cache = Arc::new(PlaybackLeases::new(64));
        let started_first = Arc::new(Notify::new());
        let release_first = Arc::new(Notify::new());
        let started_second = Arc::new(Notify::new());
        let release_second = Arc::new(Notify::new());

        let first = {
            let cache = cache.clone();
            let started = started_first.clone();
            let release = release_first.clone();
            tokio::spawn(async move {
                cache
                    .get_or_resolve(lease_key("play-1"), "UA", || async move {
                        started.notify_one();
                        release.notified().await;
                        Ok(Some("https://cdn/first".into()))
                    })
                    .await
            })
        };
        let second = {
            let cache = cache.clone();
            let started = started_second.clone();
            let release = release_second.clone();
            tokio::spawn(async move {
                cache
                    .get_or_resolve(lease_key("play-2"), "UA", || async move {
                        started.notify_one();
                        release.notified().await;
                        Ok(Some("https://cdn/second".into()))
                    })
                    .await
            })
        };

        started_first.notified().await;
        started_second.notified().await;
        assert_eq!(cache.stop("server", "token", "item", "play-1"), 1);
        release_first.notify_one();
        release_second.notify_one();
        assert_eq!(first.await.unwrap().unwrap().url, "https://cdn/first");
        assert_eq!(second.await.unwrap().unwrap().url, "https://cdn/second");

        assert!(cache.get(&lease_key("play-1")).is_none());
        assert_eq!(
            cache.get(&lease_key("play-2")).unwrap().url,
            "https://cdn/second"
        );
        assert_eq!(
            cache
                .get_or_resolve(lease_key("play-1"), "UA", || async {
                    Ok(Some("https://cdn/fresh".into()))
                })
                .await
                .unwrap()
                .url,
            "https://cdn/fresh"
        );
    }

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
