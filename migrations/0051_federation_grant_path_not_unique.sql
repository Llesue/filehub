DROP INDEX IF EXISTS idx_federation_grants_active;
CREATE INDEX idx_federation_grants_active
  ON federation_grants(user_id, real_path) WHERE revoked = 0;
