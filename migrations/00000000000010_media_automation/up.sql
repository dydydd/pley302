ALTER TABLE media_requests ADD COLUMN automation_status TEXT NOT NULL DEFAULT '';
ALTER TABLE media_requests ADD COLUMN automation_note TEXT NOT NULL DEFAULT '';
ALTER TABLE media_requests ADD COLUMN automation_target TEXT NOT NULL DEFAULT '';
ALTER TABLE media_requests ADD COLUMN automation_checked_at BIGINT NOT NULL DEFAULT 0;
CREATE INDEX media_requests_automation_queue ON media_requests (status, automation_checked_at, id);

CREATE TABLE tracked_episodes (
    server TEXT NOT NULL,
    tmdb_id BIGINT NOT NULL,
    season INTEGER NOT NULL,
    episode INTEGER NOT NULL,
    series_id TEXT NOT NULL,
    series_title TEXT NOT NULL,
    episode_title TEXT NOT NULL,
    air_date TEXT NOT NULL,
    available BOOLEAN NOT NULL,
    repair_state TEXT NOT NULL DEFAULT '',
    checked_at BIGINT NOT NULL,
    PRIMARY KEY (server, tmdb_id, season, episode)
);
CREATE INDEX tracked_episodes_calendar ON tracked_episodes (server, air_date);
CREATE INDEX tracked_episodes_repairs ON tracked_episodes (server, available, repair_state, air_date);

CREATE TABLE media_scan_progress (
    server TEXT PRIMARY KEY NOT NULL,
    next_offset INTEGER NOT NULL,
    next_at BIGINT NOT NULL,
    last_scan BIGINT NOT NULL,
    error TEXT NOT NULL DEFAULT ''
);

CREATE TABLE moviepilot_submissions (
    origin TEXT NOT NULL,
    kind TEXT NOT NULL,
    tmdb_id BIGINT NOT NULL,
    season INTEGER NOT NULL,
    remote_id BIGINT NOT NULL,
    submitted_at BIGINT NOT NULL,
    PRIMARY KEY (origin, kind, tmdb_id, season)
);
