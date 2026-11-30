//! The library index: what 115 holds, as a tree in SQLite.
//!
//! One row per directory entry, keyed by `(parent, name)`, so a path lookup is
//! a few indexed reads instead of a folder walk, and a folder is listed once
//! however many of its files are played. A library of a hundred thousand files
//! is a few megabytes, and the whole thing is one file on disk.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{Connection, params};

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
             CREATE TABLE IF NOT EXISTS flat (
                 path TEXT PRIMARY KEY,
                 cid TEXT,
                 pickcode TEXT,
                 saved_at INTEGER NOT NULL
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

    pub fn fresh(&self, node: &Node) -> bool {
        node.seen_at > 0 && now_epoch().saturating_sub(node.seen_at) < self.ttl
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
    pub fn store(&self, parent: i64, items: &[driver115::driver::Item115]) -> Result<(), String> {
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
        transaction.commit().map_err(|err| err.to_string())
    }

    /// Walk the rows; every level must be present and fresh.
    pub fn find(&self, path: &str) -> Result<Option<Node>, String> {
        let mut parent = ROOT;
        let mut found: Option<Node> = None;
        for segment in path.split('/').filter(|part| !part.is_empty()) {
            match self.child(parent, segment)? {
                Some(node) if self.fresh(&node) => {
                    parent = node.row;
                    found = Some(node);
                }
                _ => return Ok(None),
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
        if now_epoch().saturating_sub(saved_at.max(0) as u64) >= self.ttl {
            return None;
        }
        Some((cid, pickcode))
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
        let legacy: i64 = conn
            .query_row("SELECT COUNT(*) FROM flat", [], |r| r.get(0))
            .unwrap_or(0);
        Stats {
            directories,
            files,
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
                &[
                    item("媒体库", "c1", true, None),
                    item("其它", "c9", true, None),
                ],
            )
            .unwrap();
        let media = library.child(ROOT, "媒体库").unwrap().unwrap();
        library
            .store(media.row, &[item("电影", "c2", true, None)])
            .unwrap();
        let films = library.child(media.row, "电影").unwrap().unwrap();
        library
            .store(films.row, &[item("片.mkv", "f1", false, Some("pc1"))])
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
            .store(ROOT, &[item("电影", "c2", true, None)])
            .unwrap();
        let films = library.child(ROOT, "电影").unwrap().unwrap();
        assert_eq!(library.listing_id(films.row), "c2");
        assert_eq!(library.listing_id(ROOT), "0");
    }

    #[test]
    fn storing_twice_updates_in_place() {
        let library = Library::memory(3600).unwrap();
        library
            .store(ROOT, &[item("片.mkv", "f1", false, Some("old"))])
            .unwrap();
        library
            .store(ROOT, &[item("片.mkv", "f1", false, Some("new"))])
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
    fn an_aged_row_is_not_trusted() {
        let library = Library::memory(60).unwrap();
        library
            .store(ROOT, &[item("片.mkv", "f1", false, Some("pc"))])
            .unwrap();
        {
            let conn = library.lock().unwrap();
            conn.execute("UPDATE nodes SET seen_at = 1 WHERE name = '片.mkv'", [])
                .unwrap();
        }
        assert!(library.find("/片.mkv").unwrap().is_none());
    }
}
