-- M45: local metadata for remote access tokens.
--
-- Mounts store the encrypted token itself. This table keeps the stable token
-- identity plus display metadata returned by the peer, so several mounts
-- created from one token can be grouped together.

CREATE TABLE federation_mount_tokens (
  mount_id     INTEGER PRIMARY KEY REFERENCES federation_mounts(id) ON DELETE CASCADE,
  token_key    TEXT NOT NULL,
  token_name   TEXT NOT NULL DEFAULT '',
  token_prefix TEXT NOT NULL DEFAULT '',
  expires_at   INTEGER,
  updated_at   INTEGER NOT NULL
);

CREATE INDEX federation_mount_tokens_key ON federation_mount_tokens(token_key);
