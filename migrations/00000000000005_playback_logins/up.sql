CREATE TABLE playback_logins (
    server TEXT NOT NULL,
    token_hash TEXT NOT NULL,
    user_id TEXT NOT NULL,
    PRIMARY KEY (server, token_hash)
);
