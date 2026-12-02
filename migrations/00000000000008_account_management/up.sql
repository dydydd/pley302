CREATE TABLE media_administration (
    server TEXT PRIMARY KEY NOT NULL,
    token TEXT NOT NULL DEFAULT '',
    allowed_agents TEXT NOT NULL DEFAULT '',
    blocked_agents TEXT NOT NULL DEFAULT ''
);

CREATE TABLE media_account_expirations (
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    expires_at BIGINT NOT NULL,
    PRIMARY KEY (server, user_id)
);
CREATE INDEX media_expirations_due ON media_account_expirations(server, expires_at);

CREATE TABLE account_templates (
    id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
    server TEXT NOT NULL,
    name TEXT NOT NULL,
    valid_days INTEGER,
    all_libraries BOOLEAN NOT NULL,
    library_ids TEXT NOT NULL,
    UNIQUE (server, name)
);

ALTER TABLE viewings ADD COLUMN user_agent TEXT NOT NULL DEFAULT '';
ALTER TABLE viewings ADD COLUMN playback_device TEXT NOT NULL DEFAULT '';
CREATE INDEX viewings_playback_presence ON viewings(server, last_at);
