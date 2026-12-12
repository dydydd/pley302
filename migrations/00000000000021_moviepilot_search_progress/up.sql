ALTER TABLE moviepilot_submissions ADD COLUMN searched_at BIGINT NOT NULL DEFAULT 0;
UPDATE moviepilot_submissions SET searched_at = submitted_at;
