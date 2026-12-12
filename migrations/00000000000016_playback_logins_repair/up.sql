-- Older databases can already have migration 5 recorded while the table is
-- missing after a schema merge. Recreate it without disturbing existing rows.
CREATE TABLE IF NOT EXISTS playback_logins (
    server TEXT NOT NULL,
    token_hash TEXT NOT NULL,
    user_id TEXT NOT NULL,
    PRIMARY KEY (server, token_hash)
);
