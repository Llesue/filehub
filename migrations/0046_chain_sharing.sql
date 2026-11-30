ALTER TABLE federation_grants ADD COLUMN allow_chain_share INTEGER NOT NULL DEFAULT 0;
ALTER TABLE federation_grants ADD COLUMN chain_depth INTEGER NOT NULL DEFAULT 0;
ALTER TABLE federation_grants ADD COLUMN chain_path TEXT NOT NULL DEFAULT '[]';

ALTER TABLE federation_mounts ADD COLUMN allow_chain_share INTEGER NOT NULL DEFAULT 0;
ALTER TABLE federation_mounts ADD COLUMN chain_depth INTEGER NOT NULL DEFAULT 0;
ALTER TABLE federation_mounts ADD COLUMN chain_path TEXT NOT NULL DEFAULT '[]';
