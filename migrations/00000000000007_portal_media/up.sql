CREATE TABLE portal_favorites (
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    media_key TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('movie', 'tv')),
    media TEXT NOT NULL,
    rating REAL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (server, user_id, media_key)
);
CREATE INDEX portal_favorites_order ON portal_favorites(server, user_id, created_at DESC);

CREATE TABLE request_support (
    request_id INTEGER NOT NULL REFERENCES media_requests(id) ON DELETE CASCADE,
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    PRIMARY KEY (request_id, server, user_id)
);
CREATE INDEX request_support_owner ON request_support(server, user_id, request_id);
CREATE INDEX media_requests_active ON media_requests(kind, tmdb_id, status, id);

CREATE TABLE portal_notices (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    request_id INTEGER REFERENCES media_requests(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL
);
CREATE INDEX portal_notices_recipient ON portal_notices(server, user_id, id DESC);

CREATE TABLE portal_notice_reads (
    notice_id INTEGER NOT NULL REFERENCES portal_notices(id) ON DELETE CASCADE,
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    PRIMARY KEY (notice_id, server, user_id)
);
