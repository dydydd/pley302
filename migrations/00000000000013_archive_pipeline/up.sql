CREATE TABLE media_archive_queue (
  id TEXT PRIMARY KEY NOT NULL,
  scope TEXT NOT NULL,
  path TEXT NOT NULL,
  fingerprint TEXT NOT NULL,
  phase TEXT NOT NULL,
  reason TEXT NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0,
  due_at BIGINT NOT NULL,
  updated_at BIGINT NOT NULL,
  checkpoint TEXT
);
CREATE INDEX media_archive_queue_due ON media_archive_queue(scope, phase, due_at);
CREATE INDEX media_archive_queue_updated ON media_archive_queue(scope, updated_at DESC);
