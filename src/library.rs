//! The library index: what 115 holds, as a tree in SQLite.
//!
//! One row per directory entry, keyed by `(parent, name)`, so a path lookup is
//! a few indexed reads instead of a folder walk, and a folder is listed once
//! however many of its files are played. A library of a hundred thousand files
//! is a few megabytes, and the whole thing is one file on disk.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension, params};

pub const ROOT: i64 = 0;

/// What a path resolved to: 115's file id and the pickcode a link is minted from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileId {
    pub id: String,
    pub pickcode: String,
}

#[derive(Debug, Clone)]
pub struct Node {
    pub row: i64,
    pub parent: i64,
    pub name: String,
    pub is_dir: bool,
    /// 115's id: a directory's cid, or a file's fid.
    pub cid: Option<String>,
    pub pickcode: Option<String>,
    pub seen_at: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub directories: i64,
    pub files: i64,
    pub listings: i64,
    pub legacy: i64,
}

pub struct Library {
    conn: Mutex<Connection>,
    path: Option<PathBuf>,
    ttl: u64,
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
        let conn = Connection::open(path).map_err(|err| format!("{}: {err}", path.display()))?;
        let library = Self {
            conn: Mutex::new(conn),
            path: Some(path.to_path_buf()),
            ttl: ttl.max(60),
        };
        library.prepare()?;
        library.import_legacy_json()?;
        Ok(library)
    }

    /// A throwaway index, for checks that never touch the account.
    pub fn memory(ttl: u64) -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|err| err.to_string())?;
        let library = Self {
            conn: Mutex::new(conn),
            path: None,
            ttl: ttl.max(60),
        };
        library.prepare()?;
        Ok(library)
    }

    fn prepare(&self) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS nodes (
                 row INTEGER PRIMARY KEY,
                 parent INTEGER NOT NULL,
                 name TEXT NOT NULL,
                 is_dir INTEGER NOT NULL,
                 cid TEXT,
                 pickcode TEXT,
                 size INTEGER,
                 seen_at INTEGER NOT NULL
             );
             CREATE UNIQUE INDEX IF NOT EXISTS nodes_key ON nodes(parent, name);
             CREATE INDEX IF NOT EXISTS nodes_cid ON nodes(cid);
             CREATE TABLE IF NOT EXISTS listings (
                 row INTEGER PRIMARY KEY,
                 cid TEXT NOT NULL,
                 listed_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS absent (
                 row INTEGER PRIMARY KEY,
                 seen_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS flat (
                 path TEXT PRIMARY KEY,
                 cid TEXT,
                 pickcode TEXT,
                 saved_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS rapid_copies (
                 scope TEXT NOT NULL,
                 source_pickcode TEXT NOT NULL,
                 destination_pickcode TEXT NOT NULL,
                 PRIMARY KEY (scope, source_pickcode)
             );
             CREATE TABLE IF NOT EXISTS pley_usernames (
                 server TEXT NOT NULL,
                 user_id TEXT NOT NULL,
                 username TEXT NOT NULL,
                 PRIMARY KEY (server, user_id)
             );",
        )
        .map_err(|err| format!("建表失败: {err}"))?;
        conn.execute(
            "INSERT OR IGNORE INTO nodes (row, parent, name, is_dir, cid, seen_at)
             VALUES (0, 0, '', 1, '0', 0)",
            [],
        )
        .map_err(|err| format!("根节点: {err}"))?;
        Ok(())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.conn.lock().map_err(|_| "索引库被锁死".to_string())
    }

    /// The old `file_ids.json` next to the database, imported once.
    fn import_legacy_json(&self) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let legacy = path.with_extension("json");
        if !legacy.is_file() {
            return Ok(());
        }
        let Ok(text) = std::fs::read_to_string(&legacy) else {
            return Ok(());
        };
        let Ok(map) =
            serde_json::from_str::<std::collections::HashMap<String, serde_json::Value>>(&text)
        else {
            return Ok(());
        };
        let conn = self.lock()?;
        for (path, entry) in map {
            let cid = entry.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let pickcode = entry.get("pickcode").and_then(|v| v.as_str()).unwrap_or("");
            let saved_at = entry.get("saved_at").and_then(|v| v.as_u64()).unwrap_or(0) as i64;
            let _ = conn.execute(
                "INSERT OR REPLACE INTO flat (path, cid, pickcode, saved_at) VALUES (?, ?, ?, ?)",
                params![path, cid, pickcode, saved_at],
            );
        }
        Ok(())
    }

    pub fn ttl(&self) -> u64 {
        self.ttl
    }

    /// Has this folder ever been listed? The index is trusted from then on; a
    /// path that turns out wrong is refreshed by asking again, not by a clock.
    pub fn listed(&self, row: i64) -> bool {
        let Ok(conn) = self.lock() else { return false };
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM listings WHERE row = ?",
                params![row],
                |r| r.get(0),
            )
            .unwrap_or(0);
        count > 0
    }

    /// A folder we just refreshed and still did not find the file in: keep the
    /// next attempt from listing it again for `guard` seconds.
    pub fn absent_recently(&self, row: i64, guard: u64) -> bool {
        if guard == 0 {
            return false;
        }
        let Ok(conn) = self.lock() else { return false };
        let seen_at: i64 = conn
            .query_row(
                "SELECT seen_at FROM absent WHERE row = ?",
                params![row],
                |r| r.get(0),
            )
            .unwrap_or(0);
        seen_at > 0 && now_epoch().saturating_sub(seen_at as u64) < guard
    }

    pub fn mark_absent(&self, row: i64) {
        if let Ok(conn) = self.lock() {
            let _ = conn.execute(
                "INSERT OR REPLACE INTO absent (row, seen_at) VALUES (?, ?)",
                params![row, now_epoch() as i64],
            );
        }
    }

    pub fn mark_present(&self, row: i64) {
        if let Ok(conn) = self.lock() {
            let _ = conn.execute("DELETE FROM absent WHERE row = ?", params![row]);
        }
    }

    /// Forget what is known about a path, so the next attempt lists its folder.
    pub fn forget(&self, path: &str) {
        // Resolved first: `child` takes the same lock.
        let mut parent = ROOT;
        let mut segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        let Some(name) = segments.pop() else { return };
        for segment in segments {
            match self.child(parent, segment) {
                Ok(Some(node)) => parent = node.row,
                _ => return,
            }
        }
        let row = self.child(parent, name).ok().flatten().map(|node| node.row);
        let Ok(conn) = self.lock() else { return };
        let _ = conn.execute("DELETE FROM flat WHERE path = ?", params![path]);
        if let Some(row) = row {
            let _ = conn.execute("DELETE FROM nodes WHERE row = ?", params![row]);
            let _ = conn.execute("DELETE FROM listings WHERE row = ?", params![row]);
            let _ = conn.execute("DELETE FROM absent WHERE row = ?", params![row]);
        }
        let _ = conn.execute("DELETE FROM listings WHERE row = ?", params![parent]);
    }

    pub fn child(&self, parent: i64, name: &str) -> Result<Option<Node>, String> {
        let conn = self.lock()?;
        let mut statement = conn
            .prepare_cached(
                "SELECT row, name, is_dir, cid, pickcode, seen_at FROM nodes
                 WHERE parent = ? AND name = ?",
            )
            .map_err(|err| err.to_string())?;
        let mut rows = statement
            .query(params![parent, name])
            .map_err(|err| err.to_string())?;
        if let Some(row) = rows.next().map_err(|err| err.to_string())? {
            return Ok(Some(Node {
                row: row.get(0).map_err(|e| e.to_string())?,
                parent,
                name: row.get(1).map_err(|e| e.to_string())?,
                is_dir: row.get::<_, i64>(2).map_err(|e| e.to_string())? != 0,
                cid: row.get(3).ok(),
                pickcode: row.get(4).ok(),
                seen_at: row.get::<_, i64>(5).map_err(|e| e.to_string())? as u64,
            }));
        }
        Ok(None)
    }

    /// The 115 id to list for this row (`"0"` at the root).
    pub fn listing_id(&self, row: i64) -> String {
        let Ok(conn) = self.lock() else {
            return "0".into();
        };
        let cid = conn
            .prepare_cached("SELECT cid FROM nodes WHERE row = ?")
            .ok()
            .and_then(|mut statement| {
                statement
                    .query_row(params![row], |r| r.get::<_, String>(0))
                    .ok()
            })
            .unwrap_or_default();
        if cid.is_empty() { "0".into() } else { cid }
    }

    /// Replace a folder's children with what 115 just answered.
    pub fn store(
        &self,
        parent: i64,
        cid: &str,
        items: &[driver115::driver::Item115],
    ) -> Result<(), String> {
        let conn = self.lock()?;
        let seen = now_epoch() as i64;
        let transaction = conn
            .unchecked_transaction()
            .map_err(|err| err.to_string())?;
        for item in items {
            transaction
                .execute(
                    "INSERT INTO nodes (parent, name, is_dir, cid, pickcode, size, seen_at)
                     VALUES (?, ?, ?, ?, ?, ?, ?)
                     ON CONFLICT(parent, name) DO UPDATE SET
                       is_dir = excluded.is_dir,
                       cid = excluded.cid,
                       pickcode = excluded.pickcode,
                       size = excluded.size,
                       seen_at = excluded.seen_at",
                    params![
                        parent,
                        item.name,
                        i64::from(item.is_dir),
                        item.id,
                        item.pickcode,
                        item.size as i64,
                        seen
                    ],
                )
                .map_err(|err| format!("写入 {}: {err}", item.name))?;
        }
        // Whatever 115 no longer lists is gone from the tree as well, so a
        // refresh corrects the index instead of only adding to it.
        transaction
            .execute(
                "CREATE TEMP TABLE IF NOT EXISTS seen (name TEXT PRIMARY KEY)",
                [],
            )
            .ok();
        transaction.execute("DELETE FROM seen", []).ok();
        for item in items {
            let _ = transaction.execute(
                "INSERT OR IGNORE INTO seen (name) VALUES (?)",
                params![item.name],
            );
        }
        transaction
            .execute(
                "DELETE FROM nodes WHERE parent = ? AND name NOT IN (SELECT name FROM seen)",
                params![parent],
            )
            .map_err(|err| format!("清掉 {parent} 下已不存在的条目: {err}"))?;
        transaction
            .execute(
                "INSERT OR REPLACE INTO listings (row, cid, listed_at) VALUES (?, ?, ?)",
                params![parent, cid, seen],
            )
            .map_err(|err| format!("记下列目录 {cid}: {err}"))?;
        transaction
            .execute("DELETE FROM absent WHERE row = ?", params![parent])
            .ok();
        transaction.commit().map_err(|err| err.to_string())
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
        let conn = self.lock().ok()?;
        let mut statement = conn
            .prepare_cached("SELECT cid, pickcode, saved_at FROM flat WHERE path = ?")
            .ok()?;
        let (cid, pickcode, saved_at) = statement
            .query_row(params![path], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .ok()?;
        if self.ttl > 0 && now_epoch().saturating_sub(saved_at.max(0) as u64) >= self.ttl {
            return None;
        }
        Some((cid, pickcode))
    }

    pub(crate) fn rapid_copy(&self, scope: &str, source: &str) -> Result<Option<String>, String> {
        self.lock()?
            .prepare_cached(
                "SELECT destination_pickcode FROM rapid_copies WHERE scope = ? AND source_pickcode = ?",
            )
            .and_then(|mut statement| statement.query_row(params![scope, source], |row| row.get(0)).optional())
            .map_err(|err| format!("读取秒传记录失败: {err}"))
    }

    pub(crate) fn pley_username(&self, server: &str, id: &str) -> Result<Option<String>, String> {
        self.lock()?
            .query_row(
                "SELECT username FROM pley_usernames WHERE server = ? AND user_id = ?",
                params![server, id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| format!("读取 Pley 登录用户名失败: {err}"))
    }

    pub(crate) fn store_pley_username(
        &self,
        server: &str,
        id: &str,
        name: &str,
    ) -> Result<(), String> {
        self.lock()?
            .execute(
                "INSERT INTO pley_usernames (server, user_id, username) VALUES (?, ?, ?)
                 ON CONFLICT(server, user_id) DO UPDATE SET username = excluded.username",
                params![server, id, name],
            )
            .map(|_| ())
            .map_err(|err| format!("保存 Pley 登录用户名失败: {err}"))
    }

    pub(crate) fn store_rapid_copy(
        &self,
        scope: &str,
        source: &str,
        destination: &str,
    ) -> Result<(), String> {
        self.lock()?
            .execute(
                "INSERT INTO rapid_copies (scope, source_pickcode, destination_pickcode) VALUES (?, ?, ?)
                 ON CONFLICT(scope, source_pickcode) DO UPDATE SET destination_pickcode = excluded.destination_pickcode",
                params![scope, source, destination],
            )
            .map(|_| ())
            .map_err(|err| format!("保存秒传记录失败: {err}"))
    }

    pub fn clear(&self) {
        if let Ok(conn) = self.lock() {
            let _ = conn.execute("DELETE FROM nodes WHERE row <> 0", []);
            let _ = conn.execute("DELETE FROM flat", []);
        }
    }

    pub fn stats(&self) -> Stats {
        let Ok(conn) = self.lock() else {
            return Stats::default();
        };
        let directories: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM nodes WHERE is_dir = 1 AND row <> 0",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let files: i64 = conn
            .query_row("SELECT COUNT(*) FROM nodes WHERE is_dir = 0", [], |r| {
                r.get(0)
            })
            .unwrap_or(0);
        let listings: i64 = conn
            .query_row("SELECT COUNT(*) FROM listings", [], |r| r.get(0))
            .unwrap_or(0);
        let legacy: i64 = conn
            .query_row("SELECT COUNT(*) FROM flat", [], |r| r.get(0))
            .unwrap_or(0);
        Stats {
            directories,
            files,
            listings,
            legacy,
        }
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
            let conn = library.lock().unwrap();
            conn.execute("UPDATE nodes SET seen_at = 1 WHERE name = '片.mkv'", [])
                .unwrap();
            conn.execute("UPDATE listings SET listed_at = 1", [])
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
