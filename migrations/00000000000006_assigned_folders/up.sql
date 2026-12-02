CREATE TABLE assigned_115_folders (
    server TEXT NOT NULL,
    user_id TEXT NOT NULL,
    scope TEXT NOT NULL,
    cid TEXT NOT NULL,
    name TEXT NOT NULL,
    PRIMARY KEY (server, user_id, scope)
);
