-- Read-only is sticky: once a mount is forced read-only (by the upstream grant
-- or by the user), it stays read-only until the user explicitly switches it
-- back to read-write. Upstream upgrades must not silently re-enable writes.
-- Backfill from the current effective mode so existing mounts keep their state.
ALTER TABLE federation_mounts ADD COLUMN read_only_locked INTEGER NOT NULL DEFAULT 0;
UPDATE federation_mounts SET read_only_locked = 1 WHERE mode != 'rw';
