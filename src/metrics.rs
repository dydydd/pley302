//! Counters for the two things the index and the link cache exist to avoid:
//! listings of 115 folders, and mints of download links. Read through
//! `/api/v1/health`.

use std::sync::atomic::{AtomicU64, Ordering};

pub static LISTINGS: AtomicU64 = AtomicU64::new(0);
pub static LISTING_HITS: AtomicU64 = AtomicU64::new(0);
pub static ABSENT_HITS: AtomicU64 = AtomicU64::new(0);
pub static INDEX_HITS: AtomicU64 = AtomicU64::new(0);
pub static MINTS: AtomicU64 = AtomicU64::new(0);
pub static URL_HITS: AtomicU64 = AtomicU64::new(0);
pub static REFRESHES: AtomicU64 = AtomicU64::new(0);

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
    })
}
