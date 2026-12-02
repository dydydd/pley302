DROP TABLE moviepilot_submissions;
DROP TABLE media_scan_progress;
DROP TABLE tracked_episodes;
DROP INDEX media_requests_automation_queue;
ALTER TABLE media_requests DROP COLUMN automation_checked_at;
ALTER TABLE media_requests DROP COLUMN automation_target;
ALTER TABLE media_requests DROP COLUMN automation_note;
ALTER TABLE media_requests DROP COLUMN automation_status;
