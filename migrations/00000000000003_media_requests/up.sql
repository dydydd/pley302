CREATE TABLE media_requests (
    id INTEGER PRIMARY KEY,
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    username TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('movie', 'tv')),
    tmdb_id INTEGER NOT NULL,
    title TEXT NOT NULL,
    poster TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'rejected', 'fulfilled')),
    note TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (server, user_id, kind, tmdb_id)
);
CREATE INDEX media_requests_status ON media_requests(status, created_at DESC);
CREATE INDEX media_requests_owner ON media_requests(server, user_id, created_at DESC);
