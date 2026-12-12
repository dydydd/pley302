ALTER TABLE guangya_accounts RENAME TO guangya_legacy_accounts;
ALTER TABLE guangya_copies RENAME TO guangya_legacy_copies;

CREATE TABLE guangya_accounts (
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    username TEXT NOT NULL,
    access_token TEXT NOT NULL,
    refresh_token TEXT NOT NULL,
    folder_id TEXT NOT NULL,
    folder_name TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    revision TEXT NOT NULL,
    service_scope TEXT NOT NULL,
    PRIMARY KEY (server, user_id)
);

-- The former username key could have accumulated two bindings from the same
-- owner after a rename. Keep both for recovery and require a fresh comparison
-- with the user's cloud account before assigning either one.
INSERT INTO guangya_accounts
    (server, user_id, username, access_token, refresh_token, folder_id, folder_name, updated_at,
     revision, service_scope)
SELECT a.server, a.user_id, a.username, a.access_token, a.refresh_token, a.folder_id, a.folder_name,
       a.updated_at, lower(hex(randomblob(16))),
       '["https://api.guangyapan.com","https://account.guangyapan.com","aMe-8VSlkrbQXpUR"]'
FROM guangya_legacy_accounts AS a
JOIN (
    SELECT server, user_id
    FROM guangya_legacy_accounts
    GROUP BY server, user_id
    HAVING COUNT(*) = 1
) AS owner ON owner.server = a.server AND owner.user_id = a.user_id;

DELETE FROM guangya_legacy_accounts
WHERE EXISTS (
    SELECT 1 FROM guangya_accounts AS a
    WHERE a.server = guangya_legacy_accounts.server AND a.user_id = guangya_legacy_accounts.user_id
);

-- The old copy records lack the source account and destination binding
-- revisions. Keep them for migration rollback, while new requests rebuild
-- the destination mapping in its verified scope.
CREATE TABLE guangya_copies (
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    revision TEXT NOT NULL,
    source_scope TEXT NOT NULL,
    source_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (server, user_id, revision, source_scope, source_id)
);
