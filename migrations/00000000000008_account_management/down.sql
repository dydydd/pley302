DROP INDEX viewings_playback_presence;
ALTER TABLE viewings DROP COLUMN playback_device;
ALTER TABLE viewings DROP COLUMN user_agent;
DROP TABLE account_templates;
DROP TABLE media_account_expirations;
DROP TABLE media_administration;
