CREATE TABLE viewing_regions (
    viewing_key TEXT PRIMARY KEY NOT NULL REFERENCES viewings(key) ON UPDATE CASCADE ON DELETE CASCADE,
    country_code TEXT NOT NULL,
    region TEXT NOT NULL
);

CREATE INDEX viewings_started ON viewings(started_at);
CREATE INDEX viewings_owner_started ON viewings(server, user_id, started_at);
