//! The library index: what 115 holds, as a tree in SQLite.
//!
//! One row per directory entry, keyed by `(parent, name)`, so a path lookup is
//! a few indexed reads instead of a folder walk, and a folder is listed once
//! however many of its files are played. A library of a hundred thousand files
//! is a few megabytes, and the whole thing is one file on disk.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Instant;

use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use diesel::upsert::excluded;
use diesel_migrations::{EmbeddedMigrations, MigrationHarness, embed_migrations};
use libsqlite3_sys as _;
use sha1::{Digest, Sha1};
use tokio::sync::Mutex as AsyncMutex;

use crate::config::Config;
use crate::geoip::GeoIp;
use crate::metrics;
use crate::playback::LivePlayback;
use crate::schema::{
    absent, drive_tokens, flat, index_meta, listings, nodes, playback_logins, rapid_copies,
};
use crate::upstream::PlaybackLogins;

const MIGRATIONS: EmbeddedMigrations = embed_migrations!("migrations");

pub const ROOT: i64 = 0;

/// What a path resolved to: 115's file id and the pickcode a link is minted from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileId {
    pub id: String,
    pub pickcode: String,
}

/// A folder entry in the neutral shape both drives can produce.
#[derive(Debug, Clone)]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub is_dir: bool,
    pub size: i64,
    /// The 115 pickcode, or the Guangya gcid used for the VOD fallback.
    pub token: Option<String>,
}

#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = nodes)]
pub struct Node {
    pub row: i64,
    pub parent: i64,
    pub name: String,
    pub is_dir: bool,
    /// 115's id: a directory's cid, or a file's fid.
    pub cid: Option<String>,
    pub pickcode: Option<String>,
    pub seen_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub directories: i64,
    pub files: i64,
    pub listings: i64,
    pub legacy: i64,
}

/// The SQLite index and playback data shared by the proxy listeners.
pub struct Library {
    conn: Mutex<SqliteConnection>,
    pub(crate) live_playback: LivePlayback,
    guangya_refresh: Mutex<HashMap<String, Weak<AsyncMutex<()>>>>,
    geoip: RwLock<Option<Arc<GeoIp>>>,
    path: Option<PathBuf>,
    ttl: AtomicU64,
}

fn now_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Library {
    pub fn open(path: &Path, ttl: u64) -> Result<Self, String> {
        if let Some(directory) = path.parent() {
            let _ = std::fs::create_dir_all(directory);
        }
        #[cfg(unix)]
        if path != Path::new(":memory:") {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(path)
                .map_err(|err| err.to_string())?;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|err| err.to_string())?;
        }
        let conn = SqliteConnection::establish(&path.to_string_lossy())
            .map_err(|err| format!("{}: {err}", path.display()))?;
        let library = Self {
            conn: Mutex::new(conn),
            live_playback: LivePlayback::default(),
            guangya_refresh: Mutex::new(HashMap::new()),
            geoip: RwLock::default(),
            path: Some(path.to_path_buf()),
            ttl: AtomicU64::new(ttl.max(60)),
        };
        library.prepare()?;
        library.import_legacy_json()?;
        Ok(library)
    }

    /// A throwaway index, for checks that never touch the account.
    pub fn memory(ttl: u64) -> Result<Self, String> {
        let conn = SqliteConnection::establish(":memory:").map_err(|err| err.to_string())?;
        let library = Self {
            conn: Mutex::new(conn),
            live_playback: LivePlayback::default(),
            guangya_refresh: Mutex::new(HashMap::new()),
            geoip: RwLock::default(),
            path: None,
            ttl: AtomicU64::new(ttl.max(60)),
        };
        library.prepare()?;
        Ok(library)
    }

    pub(crate) fn geoip(&self) -> Option<Arc<GeoIp>> {
        self.geoip.read().ok().and_then(|geoip| geoip.clone())
    }

    pub(crate) fn set_geoip(&self, database: Option<Arc<GeoIp>>) {
        *self.geoip.write().expect("GeoIP handle") = database;
    }

    fn prepare(&self) -> Result<(), String> {
        let mut conn = self.lock()?;
        conn.batch_execute(include_str!("../migrations/connection.sql"))
            .map_err(|err| err.to_string())?;
        conn.run_pending_migrations(MIGRATIONS)
            .map_err(|err| err.to_string())?;
        Ok(())
    }

    pub(crate) fn lock(&self) -> Result<std::sync::MutexGuard<'_, SqliteConnection>, String> {
        let started = Instant::now();
        let result = self.conn.lock().map_err(|_| "索引库被锁死".to_string());
        metrics::SQLITE_LOCK.record(started.elapsed(), result.is_err());
        result
    }

    /// The tree is keyed by provider so switching drives cannot hand a 115
    /// file id to Guangya (or the other way around).
    pub fn ensure_provider(&self, provider: &str) -> Result<bool, String> {
        self.lock()?
            .immediate_transaction(|conn| Self::set_provider(conn, provider))
            .map_err(|err| err.to_string())
    }

    pub(crate) fn set_provider(conn: &mut SqliteConnection, provider: &str) -> QueryResult<bool> {
        let current = index_meta::table
            .find("provider")
            .select(index_meta::value)
            .first::<String>(conn)
            .optional()?;
        if current.as_deref() == Some(provider) {
            return Ok(false);
        }
        let clear = !(current.is_none() && provider == "115");
        if clear {
            Self::clear_index_rows(conn)?;
        }
        diesel::replace_into(index_meta::table)
            .values((
                index_meta::key.eq("provider"),
                index_meta::value.eq(provider),
            ))
            .execute(conn)?;
        Ok(clear)
    }

    /// The active index contains file IDs from a single configured drive account.
    pub(crate) fn ensure_configured_source(&self, config: &Config) -> Result<bool, String> {
        self.lock()?
            .immediate_transaction(|conn| Self::set_configured_source(conn, config))
            .map_err(|err| err.to_string())
    }

    pub(crate) fn set_configured_source(
        conn: &mut SqliteConnection,
        config: &Config,
    ) -> QueryResult<bool> {
        let provider_changed = Self::set_provider(conn, config.provider().as_str())?;
        let current = Self::source_scope(conn)?;
        let scope = config.source_index_scope();
        if current.as_deref() == Some(scope.as_str()) {
            return Ok(provider_changed);
        }
        if !provider_changed {
            Self::clear_index_rows(conn)?;
        }
        diesel::replace_into(index_meta::table)
            .values((
                index_meta::key.eq("source_scope"),
                index_meta::value.eq(scope),
            ))
            .execute(conn)?;
        Ok(true)
    }

    fn source_scope(conn: &mut SqliteConnection) -> QueryResult<Option<String>> {
        index_meta::table
            .find("source_scope")
            .select(index_meta::value)
            .first(conn)
            .optional()
    }

    fn verify_source_scope(
        conn: &mut SqliteConnection,
        expected: Option<&str>,
    ) -> Result<(), String> {
        if let Some(expected) = expected
            && Self::source_scope(conn)
                .map_err(|err| err.to_string())?
                .as_deref()
                != Some(expected)
        {
            return Err("网盘主号已变更，请重试播放".into());
        }
        Ok(())
    }

    pub(crate) fn check_source_scope(&self, expected: Option<&str>) -> Result<(), String> {
        if expected.is_none() {
            return Ok(());
        }
        Self::verify_source_scope(&mut *self.lock()?, expected)
    }

    pub(crate) fn guangya_gate(&self, key: String) -> Result<Arc<AsyncMutex<()>>, String> {
        let mut gates = self.guangya_refresh.lock().map_err(|err| err.to_string())?;
        if let Some(gate) = gates.get(&key).and_then(Weak::upgrade) {
            return Ok(gate);
        }
        gates.retain(|_, gate| gate.strong_count() != 0);
        let gate = Arc::new(AsyncMutex::new(()));
        gates.insert(key, Arc::downgrade(&gate));
        Ok(gate)
    }

    fn import_legacy_json(&self) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let Ok(text) = std::fs::read_to_string(path.with_extension("json")) else {
            return Ok(());
        };
        let Ok(map) =
            serde_json::from_str::<std::collections::HashMap<String, serde_json::Value>>(&text)
        else {
            return Ok(());
        };
        let mut conn = self.lock()?;
        conn.transaction::<_, diesel::result::Error, _>(|conn| {
            if Self::source_scope(conn)?.is_some() {
                return Ok(());
            }
            for (path, entry) in map {
                diesel::replace_into(flat::table)
                    .values((
                        flat::path.eq(path),
                        flat::cid.eq(entry["id"].as_str().unwrap_or("")),
                        flat::pickcode.eq(entry["pickcode"].as_str().unwrap_or("")),
                        flat::saved_at.eq(entry["saved_at"].as_i64().unwrap_or(0)),
                    ))
                    .execute(conn)?;
            }
            Ok(())
        })
        .map_err(|err| err.to_string())
    }

    pub fn ttl(&self) -> u64 {
        self.ttl.load(Ordering::Relaxed)
    }

    pub(crate) fn set_ttl(&self, ttl: u64) {
        self.ttl.store(ttl.max(60), Ordering::Relaxed);
    }

    pub fn listed(&self, row: i64) -> bool {
        self.lock().ok().is_some_and(|mut conn| {
            listings::table
                .find(row)
                .select(listings::row)
                .first::<i64>(&mut *conn)
                .is_ok()
        })
    }

    pub fn absent_recently(&self, row: i64, guard: u64) -> bool {
        guard > 0
            && self.lock().ok().is_some_and(|mut conn| {
                absent::table
                    .find(row)
                    .select(absent::seen_at)
                    .first::<i64>(&mut *conn)
                    .is_ok_and(|seen| seen > 0 && now_epoch().saturating_sub(seen as u64) < guard)
            })
    }

    pub fn mark_absent(&self, row: i64) {
        let _ = self.mark_source_absent(None, row);
    }

    pub(crate) fn mark_source_absent(&self, scope: Option<&str>, row: i64) -> Result<(), String> {
        let mut conn = self.lock()?;
        Self::verify_source_scope(&mut conn, scope)?;
        diesel::replace_into(absent::table)
            .values((absent::row.eq(row), absent::seen_at.eq(now_epoch() as i64)))
            .execute(&mut *conn)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    pub fn mark_present(&self, row: i64) {
        if let Ok(mut conn) = self.lock() {
            let _ = diesel::delete(absent::table.find(row)).execute(&mut *conn);
        }
    }

    pub fn forget(&self, path: &str) {
        let (directory, name) = path.rsplit_once('/').unwrap_or(("", path));
        let parent = if directory.is_empty() {
            ROOT
        } else {
            let Ok(Some(parent)) = self.find(directory) else {
                return;
            };
            parent.row
        };
        let row = self.child(parent, name).ok().flatten().map(|node| node.row);
        let Ok(mut conn) = self.lock() else { return };
        let _ = conn.transaction::<_, diesel::result::Error, _>(|conn| {
            diesel::delete(flat::table.find(path)).execute(conn)?;
            if let Some(row) = row {
                Self::delete_children(conn, vec![row])?;
            }
            diesel::delete(listings::table.find(parent)).execute(conn)?;
            Ok(())
        });
    }

    pub fn child(&self, parent: i64, name: &str) -> Result<Option<Node>, String> {
        let mut conn = self.lock()?;
        nodes::table
            .filter(nodes::parent.eq(parent).and(nodes::name.eq(name)))
            .select(Node::as_select())
            .first(&mut *conn)
            .optional()
            .map_err(|err| err.to_string())
    }

    pub fn listing_id(&self, row: i64) -> String {
        self.lock()
            .ok()
            .and_then(|mut conn| {
                nodes::table
                    .find(row)
                    .select(nodes::cid)
                    .first::<Option<String>>(&mut *conn)
                    .ok()
                    .flatten()
                    .filter(|cid| !cid.is_empty())
            })
            .unwrap_or_else(|| "0".into())
    }

    /// Keep row identities for entries that still exist, and drop removed subtrees.
    pub fn store(
        &self,
        parent: i64,
        cid: &str,
        items: &[driver115::driver::Item115],
    ) -> Result<(), String> {
        self.store_source_115(None, parent, cid, items)
    }

    pub(crate) fn store_source_115(
        &self,
        scope: Option<&str>,
        parent: i64,
        cid: &str,
        items: &[driver115::driver::Item115],
    ) -> Result<(), String> {
        let entries: Vec<Entry> = items
            .iter()
            .map(|item| Entry {
                id: item.id.clone(),
                name: item.name.clone(),
                is_dir: item.is_dir,
                size: item.size as i64,
                token: item.pickcode.clone(),
            })
            .collect();
        self.store_source_entries(scope, parent, cid, &entries)
    }

    pub fn store_entries(&self, parent: i64, cid: &str, items: &[Entry]) -> Result<(), String> {
        self.store_source_entries(None, parent, cid, items)
    }

    pub(crate) fn store_source_entries(
        &self,
        scope: Option<&str>,
        parent: i64,
        cid: &str,
        items: &[Entry],
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        Self::verify_source_scope(&mut conn, scope)?;
        let seen = now_epoch() as i64;
        let incoming: HashSet<&str> = items.iter().map(|item| item.name.as_str()).collect();
        conn.transaction::<_, diesel::result::Error, _>(|conn| {
            let obsolete = nodes::table
                .filter(nodes::parent.eq(parent).and(nodes::row.ne(ROOT)))
                .select((nodes::row, nodes::name))
                .load::<(i64, String)>(conn)?
                .into_iter()
                .filter_map(|(row, name)| (!incoming.contains(name.as_str())).then_some(row))
                .collect();
            Self::delete_children(conn, obsolete)?;
            for item in items {
                diesel::insert_into(nodes::table)
                    .values((
                        nodes::parent.eq(parent),
                        nodes::name.eq(&item.name),
                        nodes::is_dir.eq(item.is_dir),
                        nodes::cid.eq(&item.id),
                        nodes::pickcode.eq(item.token.as_deref()),
                        nodes::size.eq(item.size),
                        nodes::seen_at.eq(seen),
                    ))
                    .on_conflict((nodes::parent, nodes::name))
                    .do_update()
                    .set((
                        nodes::is_dir.eq(excluded(nodes::is_dir)),
                        nodes::cid.eq(excluded(nodes::cid)),
                        nodes::pickcode.eq(excluded(nodes::pickcode)),
                        nodes::size.eq(excluded(nodes::size)),
                        nodes::seen_at.eq(excluded(nodes::seen_at)),
                    ))
                    .execute(conn)?;
            }
            diesel::replace_into(listings::table)
                .values((
                    listings::row.eq(parent),
                    listings::cid.eq(cid),
                    listings::listed_at.eq(seen),
                ))
                .execute(conn)?;
            diesel::delete(absent::table.find(parent)).execute(conn)?;
            Ok(())
        })
        .map_err(|err| err.to_string())
    }

    fn delete_children(conn: &mut SqliteConnection, mut level: Vec<i64>) -> QueryResult<()> {
        while !level.is_empty() {
            let mut next = Vec::new();
            for rows in level.chunks(500) {
                next.extend(
                    nodes::table
                        .filter(nodes::parent.eq_any(rows))
                        .select(nodes::row)
                        .load::<i64>(conn)?,
                );
                diesel::delete(nodes::table.filter(nodes::row.eq_any(rows))).execute(conn)?;
                diesel::delete(listings::table.filter(listings::row.eq_any(rows))).execute(conn)?;
                diesel::delete(absent::table.filter(absent::row.eq_any(rows))).execute(conn)?;
            }
            level = next;
        }
        Ok(())
    }

    /// Walk the rows. The index is trusted once written; a path that turns out
    /// wrong is refreshed by asking again, not by waiting for a clock.
    pub fn find(&self, path: &str) -> Result<Option<Node>, String> {
        let mut parent = ROOT;
        let mut found: Option<Node> = None;
        for segment in path.split('/').filter(|part| !part.is_empty()) {
            match self.child(parent, segment)? {
                Some(node) => {
                    parent = node.row;
                    found = Some(node);
                }
                None => return Ok(None),
            }
        }
        Ok(found)
    }

    /// What the JSON file said, while it is still fresh: the tree is filled in
    /// lazily, so a restart should not re-walk folders the old cache knew.
    pub fn legacy(&self, path: &str) -> Option<(String, String)> {
        let mut conn = self.lock().ok()?;
        let (cid, pickcode, saved_at) = flat::table
            .find(path)
            .select((flat::cid, flat::pickcode, flat::saved_at))
            .first::<(Option<String>, Option<String>, i64)>(&mut *conn)
            .ok()?;
        if now_epoch().saturating_sub(saved_at.max(0) as u64) >= self.ttl() {
            return None;
        }
        Some((cid?, pickcode?))
    }

    pub(crate) fn rapid_copy(&self, scope: &str, source: &str) -> Result<Option<String>, String> {
        let mut conn = self.lock()?;
        rapid_copies::table
            .find((scope, source))
            .select(rapid_copies::destination_pickcode)
            .first(&mut *conn)
            .optional()
            .map_err(|err| err.to_string())
    }

    pub(crate) fn store_rapid_copy(
        &self,
        scope: &str,
        source: &str,
        destination: &str,
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        diesel::replace_into(rapid_copies::table)
            .values((
                rapid_copies::scope.eq(scope),
                rapid_copies::source_pickcode.eq(source),
                rapid_copies::destination_pickcode.eq(destination),
            ))
            .execute(&mut *conn)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    pub(crate) fn drive_tokens(
        &self,
        provider: &str,
        seed: &str,
    ) -> Result<Option<(String, String)>, String> {
        let mut conn = self.lock()?;
        let (stored_seed, access, refresh) = drive_tokens::table
            .find(provider)
            .select((
                drive_tokens::seed,
                drive_tokens::access_token,
                drive_tokens::refresh_token,
            ))
            .first::<(String, String, String)>(&mut *conn)
            .optional()
            .map_err(|err| err.to_string())?
            .unwrap_or_default();
        if stored_seed != seed || (access.is_empty() && refresh.is_empty()) {
            return Ok(None);
        }
        Ok(Some((access, refresh)))
    }

    pub(crate) fn store_drive_tokens(
        &self,
        provider: &str,
        seed: &str,
        access: &str,
        refresh: &str,
        scope: Option<&str>,
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        Self::verify_source_scope(&mut conn, scope)?;
        diesel::replace_into(drive_tokens::table)
            .values((
                drive_tokens::provider.eq(provider),
                drive_tokens::seed.eq(seed),
                drive_tokens::access_token.eq(access),
                drive_tokens::refresh_token.eq(refresh),
                drive_tokens::updated_at.eq(now_epoch() as i64),
            ))
            .execute(&mut *conn)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    pub fn clear(&self) {
        let _ = self.clear_source_index(None);
    }

    pub(crate) fn clear_source_index(&self, scope: Option<&str>) -> Result<(), String> {
        let mut conn = self.lock()?;
        Self::verify_source_scope(&mut conn, scope)?;
        conn.immediate_transaction(Self::clear_index_rows)
            .map_err(|err| err.to_string())
    }

    fn clear_index_rows(conn: &mut SqliteConnection) -> QueryResult<()> {
        diesel::delete(nodes::table.filter(nodes::row.ne(ROOT))).execute(conn)?;
        diesel::delete(flat::table).execute(conn)?;
        diesel::delete(listings::table).execute(conn)?;
        diesel::delete(absent::table).execute(conn)?;
        Ok(())
    }

    pub fn stats(&self) -> Stats {
        let Ok(mut conn) = self.lock() else {
            return Stats::default();
        };
        Stats {
            directories: nodes::table
                .filter(nodes::is_dir.eq(true).and(nodes::row.ne(ROOT)))
                .count()
                .get_result(&mut *conn)
                .unwrap_or(0),
            files: nodes::table
                .filter(nodes::is_dir.eq(false))
                .count()
                .get_result(&mut *conn)
                .unwrap_or(0),
            listings: listings::table.count().get_result(&mut *conn).unwrap_or(0),
            legacy: flat::table.count().get_result(&mut *conn).unwrap_or(0),
        }
    }
}

impl PlaybackLogins for Library {
    fn playback_user_id(&self, server: &str, token: &str) -> Result<Option<String>, String> {
        let mut conn = self.lock()?;
        let hash = format!("{:x}", Sha1::digest(token));
        playback_logins::table
            .find((server, hash))
            .select(playback_logins::user_id)
            .first(&mut *conn)
            .optional()
            .map_err(|err| err.to_string())
    }

    fn store_playback_login(&self, server: &str, token: &str, id: &str) -> Result<(), String> {
        let mut conn = self.lock()?;
        let hash = format!("{:x}", Sha1::digest(token));
        diesel::replace_into(playback_logins::table)
            .values((
                playback_logins::server.eq(server),
                playback_logins::token_hash.eq(hash),
                playback_logins::user_id.eq(id),
            ))
            .execute(&mut *conn)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use driver115::driver::Item115;

    fn item(name: &str, id: &str, is_dir: bool, pickcode: Option<&str>) -> Item115 {
        Item115 {
            id: id.into(),
            name: name.into(),
            is_dir,
            size: 1024,
            pickcode: pickcode.map(str::to_string),
        }
    }

    #[test]
    fn switching_source_accounts_rejects_a_late_listing() {
        let library = Library::memory(0).unwrap();
        let mut config = Config::default();
        config.p115.cookie = "UID=100_A1_fixture".into();
        library.ensure_configured_source(&config).unwrap();
        let old_scope = config.source_index_scope();
        library
            .store_source_115(
                Some(&old_scope),
                ROOT,
                "0",
                &[item("movie", "old", false, Some("old"))],
            )
            .unwrap();
        config.p115.cookie = "UID=200_A1_fixture".into();
        library.ensure_configured_source(&config).unwrap();
        assert!(library.find("/movie").unwrap().is_none());
        assert!(
            library
                .store_source_115(
                    Some(&old_scope),
                    ROOT,
                    "0",
                    &[item("movie", "old", false, Some("old"))]
                )
                .is_err()
        );
        let scope = config.source_index_scope();
        library
            .store_source_115(
                Some(&scope),
                ROOT,
                "0",
                &[item("movie", "new", false, Some("new"))],
            )
            .unwrap();
        assert_eq!(
            library.find("/movie").unwrap().unwrap().cid.as_deref(),
            Some("new")
        );
    }

    #[test]
    fn a_path_is_walked_from_the_rows() {
        let library = Library::memory(3600).unwrap();
        library
            .store(
                ROOT,
                "0",
                &[
                    item("媒体库", "c1", true, None),
                    item("其它", "c9", true, None),
                ],
            )
            .unwrap();
        let media = library.child(ROOT, "媒体库").unwrap().unwrap();
        library
            .store(media.row, "c1", &[item("电影", "c2", true, None)])
            .unwrap();
        let films = library.child(media.row, "电影").unwrap().unwrap();
        library
            .store(films.row, "c2", &[item("片.mkv", "f1", false, Some("pc1"))])
            .unwrap();

        let found = library.find("/媒体库/电影/片.mkv").unwrap().unwrap();
        assert_eq!(found.pickcode.as_deref(), Some("pc1"));
        assert_eq!(found.cid.as_deref(), Some("f1"));
        assert!(library.find("/媒体库/电影/没有.mkv").unwrap().is_none());
        assert!(library.find("/不存在/片.mkv").unwrap().is_none());

        let stats = library.stats();
        assert_eq!(stats.directories, 3); // 媒体库, 其它, 电影
        assert_eq!(stats.files, 1);
    }

    #[test]
    fn listing_ids_come_from_the_row() {
        let library = Library::memory(3600).unwrap();
        library
            .store(ROOT, "0", &[item("电影", "c2", true, None)])
            .unwrap();
        let films = library.child(ROOT, "电影").unwrap().unwrap();
        assert_eq!(library.listing_id(films.row), "c2");
        assert_eq!(library.listing_id(ROOT), "0");
    }

    #[test]
    fn a_drive_switch_drops_the_old_file_ids() {
        let library = Library::memory(3600).unwrap();
        library
            .store(ROOT, "0", &[item("片.mkv", "f1", false, Some("pc1"))])
            .unwrap();
        assert!(!library.ensure_provider("115").unwrap());
        assert!(library.find("/片.mkv").unwrap().is_some());
        assert!(library.ensure_provider("guangya").unwrap());
        assert!(library.find("/片.mkv").unwrap().is_none());
        assert!(!library.ensure_provider("guangya").unwrap());
    }

    #[test]
    fn storing_twice_updates_in_place() {
        let library = Library::memory(3600).unwrap();
        library
            .store(ROOT, "0", &[item("片.mkv", "f1", false, Some("old"))])
            .unwrap();
        library
            .store(ROOT, "0", &[item("片.mkv", "f1", false, Some("new"))])
            .unwrap();
        let found = library.find("/片.mkv").unwrap().unwrap();
        assert_eq!(found.pickcode.as_deref(), Some("new"));
        assert_eq!(library.stats().files, 1);
    }

    #[test]
    fn the_old_json_is_imported_once() {
        let dir = std::env::temp_dir().join(format!("pley302-lib-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("library.sqlite3");
        std::fs::write(
            dir.join("library.json"),
            format!(
                r#"{{"/媒体库/电影/片.mkv":{{"id":"3567","pickcode":"abc","saved_at":{}}}}}"#,
                now_epoch()
            ),
        )
        .unwrap();

        {
            let library = Library::open(&db, 3600).unwrap();
            assert_eq!(library.legacy("/媒体库/电影/片.mkv").unwrap().1, "abc");
            assert_eq!(library.stats().legacy, 1);
        }
        // Opening again must not import twice.
        let library = Library::open(&db, 3600).unwrap();
        assert_eq!(library.stats().legacy, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rapid_copies_survive_reopening_and_are_scoped_to_both_accounts_and_the_folder() {
        let dir = std::env::temp_dir().join(format!("pley302-rapid-{}", std::process::id()));
        let db = dir.join("library.sqlite3");
        {
            let library = Library::open(&db, 0).unwrap();
            library
                .store_rapid_copy("1:2:0", "main-pc", "first")
                .unwrap();
            library
                .store_rapid_copy("1:2:0", "main-pc", "updated")
                .unwrap();
        }
        {
            let library = Library::open(&db, 0).unwrap();
            assert_eq!(
                library.rapid_copy("1:2:0", "main-pc").unwrap().as_deref(),
                Some("updated")
            );
            for other in ["3:2:0", "1:3:0", "1:2:3"] {
                assert_eq!(library.rapid_copy(other, "main-pc").unwrap(), None);
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_index_does_not_age() {
        let library = Library::memory(3600).unwrap();
        library
            .store(ROOT, "0", &[item("片.mkv", "f1", false, Some("pc"))])
            .unwrap();
        {
            let mut conn = library.lock().unwrap();
            diesel::update(nodes::table.filter(nodes::name.eq("片.mkv")))
                .set(nodes::seen_at.eq(1))
                .execute(&mut *conn)
                .unwrap();
            diesel::update(listings::table)
                .set(listings::listed_at.eq(1))
                .execute(&mut *conn)
                .unwrap();
        }
        // No clock decides anything: rows stay until a refresh replaces them.
        assert!(library.find("/片.mkv").unwrap().is_some());
    }

    #[test]
    fn a_refresh_drops_what_115_no_longer_lists() {
        let library = Library::memory(0).unwrap();
        library
            .store(
                ROOT,
                "0",
                &[
                    item("片.mkv", "f1", false, Some("pc1")),
                    item("旧.mkv", "f2", false, Some("pc2")),
                ],
            )
            .unwrap();
        assert!(library.child(ROOT, "旧.mkv").unwrap().is_some());
        library
            .store(ROOT, "0", &[item("片.mkv", "f1", false, Some("pc1"))])
            .unwrap();
        assert!(library.child(ROOT, "旧.mkv").unwrap().is_none());
    }

    #[test]
    fn a_folder_that_came_back_empty_is_left_alone_for_a_while() {
        let library = Library::memory(0).unwrap();
        assert!(!library.absent_recently(ROOT, 30));
        library.mark_absent(ROOT);
        assert!(library.absent_recently(ROOT, 30));
        assert!(!library.absent_recently(ROOT, 0), "0 表示不留缓冲");
        library.mark_present(ROOT);
        assert!(!library.absent_recently(ROOT, 30));
    }

    #[test]
    fn forgetting_drops_the_row() {
        let library = Library::memory(0).unwrap();
        library
            .store(ROOT, "0", &[item("电影", "c1", true, None)])
            .unwrap();
        let films = library.child(ROOT, "电影").unwrap().unwrap();
        library
            .store(films.row, "c1", &[item("片.mkv", "f1", false, Some("pc"))])
            .unwrap();
        assert!(library.child(films.row, "片.mkv").unwrap().is_some());
        library.forget("/电影/片.mkv");
        assert!(library.child(films.row, "片.mkv").unwrap().is_none());
        // The folder itself must be listed again, so the row comes back.
        assert!(!library.listed(films.row));
    }
}
