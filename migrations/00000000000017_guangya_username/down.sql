CREATE TABLE guangya_accounts_old (
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    access_token TEXT NOT NULL,
    refresh_token TEXT NOT NULL,
    folder_id TEXT NOT NULL DEFAULT '',
    folder_name TEXT NOT NULL DEFAULT '',
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (server, user_id)
);

INSERT OR REPLACE INTO guangya_accounts_old
    (server, user_id, access_token, refresh_token, folder_id, folder_name, updated_at)
SELECT
    server, user_id, access_token, refresh_token, folder_id, folder_name, updated_at
FROM guangya_accounts;

CREATE TABLE guangya_copies_old (
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (server, user_id, source_id)
);

INSERT OR REPLACE INTO guangya_copies_old
    (server, user_id, source_id, target_id, updated_at)
SELECT server, user_id, source_id, target_id, updated_at
FROM guangya_copies;

DROP TABLE guangya_copies;
DROP TABLE guangya_accounts;
ALTER TABLE guangya_accounts_old RENAME TO guangya_accounts;
ALTER TABLE guangya_copies_old RENAME TO guangya_copies;
