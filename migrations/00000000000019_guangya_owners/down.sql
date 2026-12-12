CREATE TABLE guangya_accounts_previous (
    username TEXT NOT NULL,
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    access_token TEXT NOT NULL,
    refresh_token TEXT NOT NULL,
    folder_id TEXT NOT NULL DEFAULT '',
    folder_name TEXT NOT NULL DEFAULT '',
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (username, server, user_id)
);

INSERT INTO guangya_accounts_previous
    (username, server, user_id, access_token, refresh_token, folder_id, folder_name, updated_at)
SELECT username, server, user_id, access_token, refresh_token, folder_id, folder_name, updated_at
FROM guangya_legacy_accounts;

INSERT INTO guangya_accounts_previous
    (username, server, user_id, access_token, refresh_token, folder_id, folder_name, updated_at)
SELECT username, server, user_id, access_token, refresh_token, folder_id, folder_name, updated_at
FROM guangya_accounts
WHERE true
ON CONFLICT (username, server, user_id) DO NOTHING;

CREATE TABLE guangya_copies_previous (
    username TEXT NOT NULL,
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (username, server, user_id, source_id)
);

INSERT INTO guangya_copies_previous (username, server, user_id, source_id, target_id, updated_at)
SELECT username, server, user_id, source_id, target_id, updated_at FROM guangya_legacy_copies;

DROP TABLE guangya_copies;
DROP TABLE guangya_accounts;
DROP TABLE guangya_legacy_accounts;
DROP TABLE guangya_legacy_copies;
ALTER TABLE guangya_accounts_previous RENAME TO guangya_accounts;
ALTER TABLE guangya_copies_previous RENAME TO guangya_copies;
