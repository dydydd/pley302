CREATE TABLE IF NOT EXISTS guangya_accounts (
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    access_token TEXT NOT NULL,
    refresh_token TEXT NOT NULL,
    folder_id TEXT NOT NULL DEFAULT '',
    folder_name TEXT NOT NULL DEFAULT '',
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (server, user_id)
);

CREATE TABLE IF NOT EXISTS guangya_copies (
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (server, user_id, source_id)
);
