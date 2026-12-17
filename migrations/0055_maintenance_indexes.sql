-- Query-shaped indexes for maintenance and list endpoints.
CREATE INDEX IF NOT EXISTS idx_shares_expiry
  ON shares(expires_at) WHERE revoked = 0 AND expires_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_sessions_expired ON sessions(expires_at);
CREATE INDEX IF NOT EXISTS idx_sessions_last_seen ON sessions(last_seen_at, expires_at);
CREATE INDEX IF NOT EXISTS idx_upload_sessions_expiry ON upload_sessions(expires_at);
CREATE INDEX IF NOT EXISTS idx_share_upload_sessions_expiry ON share_upload_sessions(expires_at);
CREATE INDEX IF NOT EXISTS idx_jobs_finished_at ON jobs(finished_at);
CREATE INDEX IF NOT EXISTS idx_indexed_dirs_checked_order
  ON indexed_dirs(COALESCE(last_checked_at, 0), real_path);
