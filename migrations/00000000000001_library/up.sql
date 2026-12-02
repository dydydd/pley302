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
);
INSERT OR IGNORE INTO nodes (row, parent, name, is_dir, cid, seen_at)
VALUES (0, 0, '', 1, '0', 0);
