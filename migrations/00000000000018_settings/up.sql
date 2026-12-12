CREATE TABLE settings (
    id INTEGER NOT NULL PRIMARY KEY CHECK (id = 1),
    config TEXT NOT NULL,
    configured BOOLEAN NOT NULL
);
