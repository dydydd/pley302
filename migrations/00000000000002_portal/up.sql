CREATE TABLE personal_115 (
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    cookie TEXT NOT NULL,
    cid TEXT NOT NULL,
    PRIMARY KEY (server, user_id)
);

CREATE TABLE viewings (
    key TEXT PRIMARY KEY NOT NULL,
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    username TEXT NOT NULL,
    item_id TEXT NOT NULL,
    title TEXT NOT NULL,
    series TEXT NOT NULL,
    kind TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    last_at INTEGER NOT NULL,
    watched INTEGER NOT NULL,
    position_ticks INTEGER NOT NULL,
    paused INTEGER NOT NULL,
    stopped INTEGER NOT NULL
);
CREATE INDEX viewings_owner_recent ON viewings(server, user_id, last_at DESC);
CREATE INDEX viewings_recent ON viewings(last_at DESC);
