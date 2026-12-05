-- Split the legacy allow_chain_share flag into two independent permissions:
-- public share links for the remote directory, and further grants/remote
-- sharing. Backfill both from the legacy value so existing behaviour is kept.
ALTER TABLE federation_grants ADD COLUMN allow_public_share INTEGER NOT NULL DEFAULT 0;
ALTER TABLE federation_grants ADD COLUMN allow_chain_grant INTEGER NOT NULL DEFAULT 0;
UPDATE federation_grants
SET allow_public_share = allow_chain_share,
    allow_chain_grant = allow_chain_share;

ALTER TABLE federation_mounts ADD COLUMN allow_public_share INTEGER NOT NULL DEFAULT 0;
ALTER TABLE federation_mounts ADD COLUMN allow_chain_grant INTEGER NOT NULL DEFAULT 0;
UPDATE federation_mounts
SET allow_public_share = allow_chain_share,
    allow_chain_grant = allow_chain_share;
