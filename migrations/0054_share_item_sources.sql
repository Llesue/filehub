-- Bind local collection share items to their original root + relative path so
-- public downloads can re-run the normal path resolver instead of trusting
-- stored absolute paths.
ALTER TABLE share_items ADD COLUMN root_id INTEGER REFERENCES user_roots(id);
ALTER TABLE share_items ADD COLUMN relative_path TEXT NOT NULL DEFAULT '';
