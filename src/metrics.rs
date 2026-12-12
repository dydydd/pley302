//! Process-local diagnostics exposed to authenticated administrators through the health API.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub static LISTINGS: AtomicU64 = AtomicU64::new(0);
pub static LISTING_HITS: AtomicU64 = AtomicU64::new(0);
pub static ABSENT_HITS: AtomicU64 = AtomicU64::new(0);
pub static INDEX_HITS: AtomicU64 = AtomicU64::new(0);
pub static MINTS: AtomicU64 = AtomicU64::new(0);
pub static URL_HITS: AtomicU64 = AtomicU64::new(0);
pub static REFRESHES: AtomicU64 = AtomicU64::new(0);

/// Timing and failure counts for an operation, without recording request data.
pub struct Observation {
    attempts: AtomicU64,
    failures: AtomicU64,
    total_micros: AtomicU64,
    max_micros: AtomicU64,
}

impl Observation {
    const fn new() -> Self {
        Self {
            attempts: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            total_micros: AtomicU64::new(0),
            max_micros: AtomicU64::new(0),
        }
    }

    pub fn record(&self, elapsed: Duration, failed: bool) {
        let elapsed = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        self.total_micros.fetch_add(elapsed, Ordering::Relaxed);
        self.max_micros.fetch_max(elapsed, Ordering::Relaxed);
        self.failures
            .fetch_add(u64::from(failed), Ordering::Relaxed);
        self.attempts.fetch_add(1, Ordering::Relaxed);
    }

    fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "attempts": self.attempts.load(Ordering::Relaxed),
            "failures": self.failures.load(Ordering::Relaxed),
            "total_micros": self.total_micros.load(Ordering::Relaxed),
            "max_micros": self.max_micros.load(Ordering::Relaxed),
        })
    }
}

pub static SETTINGS_APPLY: Observation = Observation::new();
pub static PLAYBACK_DECISION: Observation = Observation::new();
pub static SQLITE_LOCK: Observation = Observation::new();
pub static DRIVE_TOKEN_REFRESH: Observation = Observation::new();
pub static MOVIEPILOT_DISPATCH: Observation = Observation::new();

pub fn add(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

pub fn snapshot() -> serde_json::Value {
    serde_json::json!({
        "listings": LISTINGS.load(Ordering::Relaxed),
        "listing_hits": LISTING_HITS.load(Ordering::Relaxed),
        "absent_hits": ABSENT_HITS.load(Ordering::Relaxed),
        "index_hits": INDEX_HITS.load(Ordering::Relaxed),
        "mints": MINTS.load(Ordering::Relaxed),
        "url_hits": URL_HITS.load(Ordering::Relaxed),
        "refreshes": REFRESHES.load(Ordering::Relaxed),
        "settings_apply": SETTINGS_APPLY.snapshot(),
        "playback_decision": PLAYBACK_DECISION.snapshot(),
        "sqlite_lock": SQLITE_LOCK.snapshot(),
        "drive_token_refresh": DRIVE_TOKEN_REFRESH.snapshot(),
        "moviepilot_dispatch": MOVIEPILOT_DISPATCH.snapshot(),
    })
}
