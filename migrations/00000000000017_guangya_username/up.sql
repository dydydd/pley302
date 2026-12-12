-- Preserve the original owners when backfilling the username. Migration 19
-- also accepts databases that already ran the former username-keyed version.
CREATE TABLE guangya_accounts_new (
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

INSERT INTO guangya_accounts_new
    (username, server, user_id, access_token, refresh_token, folder_id, folder_name, updated_at)
SELECT
    COALESCE(NULLIF(LOWER(TRIM(names.username)), ''), accounts.user_id),
    accounts.server,
    accounts.user_id,
    accounts.access_token,
    accounts.refresh_token,
    accounts.folder_id,
    accounts.folder_name,
    accounts.updated_at
FROM guangya_accounts AS accounts
LEFT JOIN pley_usernames AS names
    ON names.server = accounts.server AND names.user_id = accounts.user_id;

CREATE TABLE guangya_copies_new (
    username TEXT NOT NULL,
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (username, server, user_id, source_id)
);

INSERT INTO guangya_copies_new
    (username, server, user_id, source_id, target_id, updated_at)
SELECT
    COALESCE(NULLIF(LOWER(TRIM(names.username)), ''), copies.user_id),
    copies.server,
    copies.user_id,
    copies.source_id,
    copies.target_id,
    copies.updated_at
FROM guangya_copies AS copies
LEFT JOIN pley_usernames AS names
    ON names.server = copies.server AND names.user_id = copies.user_id;

DROP TABLE guangya_copies;
DROP TABLE guangya_accounts;
ALTER TABLE guangya_accounts_new RENAME TO guangya_accounts;
ALTER TABLE guangya_copies_new RENAME TO guangya_copies;
