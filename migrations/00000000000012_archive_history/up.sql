CREATE TABLE media_archive_history (
  id TEXT PRIMARY KEY NOT NULL,
  batch TEXT NOT NULL,
  action TEXT NOT NULL CHECK (action IN ('archive', 'sync')),
  status TEXT NOT NULL CHECK (status IN ('running', 'success', 'failed', 'skipped')),
  title TEXT NOT NULL,
  kind TEXT,
  tmdb_id BIGINT,
  source TEXT NOT NULL,
  mount TEXT NOT NULL,
  target TEXT NOT NULL,
  strm TEXT,
  strm_status TEXT,
  moved BOOLEAN NOT NULL DEFAULT 0,
  error TEXT,
  started_at BIGINT NOT NULL,
  finished_at BIGINT
);
CREATE INDEX media_archive_history_newest ON media_archive_history(started_at DESC, id DESC);
CREATE INDEX media_archive_history_batch_status ON media_archive_history(batch, status);
