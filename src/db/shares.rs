//! Share and share-item queries.

use super::*;

impl Db {
    #[allow(clippy::too_many_arguments)]
    pub async fn insert_share(
        &self,
        token_hash: &str,
        creator_id: i64,
        real_path: &str,
        is_dir: bool,
        password_hash: Option<&str>,
        expires_at: Option<i64>,
        read_only: bool,
    ) -> anyhow::Result<i64> {
        let token_hash = token_hash.to_owned();
        let real_path = real_path.to_owned();
        let password_hash = password_hash.map(str::to_owned);
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO shares \
                 (token_hash, creator_id, real_path, is_dir, password_hash, expires_at, read_only, revoked, created_at, kind) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, 'single')",
                params![
                    token_hash,
                    creator_id,
                    real_path,
                    is_dir as i64,
                    password_hash,
                    expires_at,
                    read_only as i64,
                    unix_now()
                ],
            )?;
            Ok(connection.last_insert_rowid())
        })
        .await
    }

    pub async fn insert_collection_share(
        &self,
        token_hash: &str,
        creator_id: i64,
        items: &[(String, String, bool, Option<i64>, String)],
        password_hash: Option<&str>,
        expires_at: Option<i64>,
        read_only: bool,
    ) -> anyhow::Result<i64> {
        let token_hash = token_hash.to_owned();
        let password_hash = password_hash.map(str::to_owned);
        let items = items.to_vec();
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            transaction.execute(
                "INSERT INTO shares \
                 (token_hash, creator_id, real_path, is_dir, password_hash, expires_at, read_only, revoked, created_at, kind) \
                 VALUES (?1, ?2, '', 0, ?3, ?4, ?5, 0, ?6, 'collection')",
                params![token_hash, creator_id, password_hash, expires_at, read_only as i64, unix_now()],
            )?;
            let share_id = transaction.last_insert_rowid();
            for (index, (real_path, display_name, is_dir, root_id, relative_path)) in
                items.iter().enumerate()
            {
                transaction.execute(
                    "INSERT INTO share_items \
                     (share_id, real_path, display_name, is_dir, sort_order, root_id, relative_path) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        share_id,
                        real_path,
                        display_name,
                        *is_dir as i64,
                        index as i64,
                        root_id,
                        relative_path
                    ],
                )?;
            }
            transaction.commit()?;
            Ok(share_id)
        })
        .await
    }

    pub async fn share_items(&self, share_id: i64) -> anyhow::Result<Vec<ShareItem>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT id, share_id, real_path, display_name, is_dir, sort_order, root_id, relative_path \
                 FROM share_items WHERE share_id = ?1 ORDER BY sort_order, id",
            )?;
            let rows = statement.query_map(params![share_id], |row| {
                Ok(ShareItem {
                    id: row.get(0)?,
                    share_id: row.get(1)?,
                    real_path: row.get(2)?,
                    display_name: row.get(3)?,
                    is_dir: row.get::<_, i64>(4)? != 0,
                    sort_order: row.get(5)?,
                    root_id: row.get(6)?,
                    relative_path: row.get(7)?,
                })
            })?;
            rows.collect()
        })
        .await
    }

    pub async fn share_item(
        &self,
        share_id: i64,
        item_id: i64,
    ) -> anyhow::Result<Option<ShareItem>> {
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT id, share_id, real_path, display_name, is_dir, sort_order, root_id, relative_path \
                     FROM share_items WHERE share_id = ?1 AND id = ?2",
                    params![share_id, item_id],
                    |row| {
                        Ok(ShareItem {
                            id: row.get(0)?,
                            share_id: row.get(1)?,
                            real_path: row.get(2)?,
                            display_name: row.get(3)?,
                            is_dir: row.get::<_, i64>(4)? != 0,
                            sort_order: row.get(5)?,
                            root_id: row.get(6)?,
                            relative_path: row.get(7)?,
                        })
                    },
                )
                .optional()
        })
        .await
    }

    pub async fn count_share_items(&self, share_id: i64) -> anyhow::Result<i64> {
        self.call(move |connection| {
            connection.query_row(
                "SELECT COUNT(*) FROM share_items WHERE share_id = ?1",
                params![share_id],
                |row| row.get(0),
            )
        })
        .await
    }

    pub async fn list_shares(
        &self,
        creator_id: i64,
        offset: i64,
        limit: i64,
    ) -> anyhow::Result<Vec<Share>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT id, token_hash, creator_id, real_path, is_dir, password_hash, \
                 expires_at, read_only, revoked, created_at, visit_count, kind, \
                 (SELECT COUNT(*) FROM share_items i WHERE i.share_id = shares.id) AS item_count, \
                 token_nonce \
                 FROM shares WHERE creator_id = ?1 ORDER BY created_at DESC LIMIT ?2 OFFSET ?3",
            )?;
            let rows = statement.query_map(params![creator_id, limit, offset], share_from_row)?;
            rows.collect()
        })
        .await
    }

    pub async fn update_share_read_only(
        &self,
        id: i64,
        creator_id: i64,
        read_only: bool,
    ) -> anyhow::Result<bool> {
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE shares SET read_only = ?1 WHERE id = ?2 AND creator_id = ?3",
                params![read_only as i64, id, creator_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn update_share_expiry(
        &self,
        id: i64,
        creator_id: i64,
        expires_at: Option<i64>,
    ) -> anyhow::Result<bool> {
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE shares SET expires_at = ?1 WHERE id = ?2 AND creator_id = ?3",
                params![expires_at, id, creator_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn update_share_password(
        &self,
        id: i64,
        creator_id: i64,
        password_hash: Option<&str>,
    ) -> anyhow::Result<bool> {
        let password_hash = password_hash.map(str::to_owned);
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE shares SET password_hash = ?1 WHERE id = ?2 AND creator_id = ?3",
                params![password_hash, id, creator_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn update_share_revoked(
        &self,
        id: i64,
        creator_id: i64,
        revoked: bool,
    ) -> anyhow::Result<bool> {
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE shares SET revoked = ?1 WHERE id = ?2 AND creator_id = ?3",
                params![revoked as i64, id, creator_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// Flip every expired, still-active share to revoked and return the rows
    /// that changed. Expiry is authoritative: once `expires_at` passes the
    /// share must look and behave exactly like a manually stopped share.
    pub async fn revoke_expired_shares(
        &self,
        now: i64,
        limit: i64,
    ) -> anyhow::Result<Vec<(i64, i64)>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "UPDATE shares SET revoked = 1 \
                 WHERE id IN (SELECT id FROM shares \
                              WHERE revoked = 0 AND expires_at IS NOT NULL AND expires_at <= ?1 \
                              ORDER BY expires_at LIMIT ?2) \
                 RETURNING id, creator_id",
            )?;
            let rows = statement.query_map(params![now, limit], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
            })?;
            rows.collect()
        })
        .await
    }

    pub async fn rotate_share_token(
        &self,
        id: i64,
        creator_id: i64,
        token_hash: &str,
    ) -> anyhow::Result<bool> {
        let token_hash = token_hash.to_owned();
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE shares SET token_hash = ?1 WHERE id = ?2 AND creator_id = ?3 AND revoked = 0",
                params![token_hash, id, creator_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn find_share_by_id(&self, id: i64) -> anyhow::Result<Option<Share>> {
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT id, token_hash, creator_id, real_path, is_dir, password_hash, \
                     expires_at, read_only, revoked, created_at, visit_count, kind, \
                     (SELECT COUNT(*) FROM share_items i WHERE i.share_id = shares.id) AS item_count, \
                     token_nonce \
                     FROM shares WHERE id = ?1",
                    params![id],
                    share_from_row,
                )
                .optional()
        })
        .await
    }

    pub async fn share_token_secret(&self) -> anyhow::Result<String> {
        self.call(move |connection| {
            let existing: Option<String> = connection
                .query_row(
                    "SELECT value FROM server_secrets WHERE name = 'share.token_secret'",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(value) = existing {
                return Ok(value);
            }
            let value = format!(
                "{}{}",
                crate::auth::random_token(24),
                crate::auth::random_token(24)
            );
            connection.execute(
                "INSERT OR IGNORE INTO server_secrets (name, value) \
                 VALUES ('share.token_secret', ?1)",
                params![value],
            )?;
            connection.query_row(
                "SELECT value FROM server_secrets WHERE name = 'share.token_secret'",
                [],
                |row| row.get(0),
            )
        })
        .await
    }

    pub async fn bump_share_nonce(&self, id: i64, creator_id: i64) -> anyhow::Result<Option<i64>> {
        self.call(move |connection| {
            connection
                .query_row(
                    "UPDATE shares SET token_nonce = token_nonce + 1 \
                     WHERE id = ?1 AND creator_id = ?2 RETURNING token_nonce",
                    params![id, creator_id],
                    |row| row.get(0),
                )
                .optional()
        })
        .await
    }

    pub async fn update_share_token_hash(
        &self,
        id: i64,
        creator_id: i64,
        token_hash: &str,
    ) -> anyhow::Result<bool> {
        let token_hash = token_hash.to_owned();
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE shares SET token_hash = ?1 WHERE id = ?2 AND creator_id = ?3",
                params![token_hash, id, creator_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn purge_share(&self, id: i64, creator_id: i64) -> anyhow::Result<bool> {
        self.call(move |connection| {
            let changed = connection.execute(
                "DELETE FROM shares WHERE id = ?1 AND creator_id = ?2",
                params![id, creator_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn increment_share_visit(&self, id: i64) -> anyhow::Result<()> {
        self.call(move |connection| {
            connection.execute(
                "UPDATE shares SET visit_count = visit_count + 1 WHERE id = ?1",
                params![id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn find_share_by_hash(&self, token_hash: &str) -> anyhow::Result<Option<Share>> {
        let token_hash = token_hash.to_owned();
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT id, token_hash, creator_id, real_path, is_dir, password_hash, \
                     expires_at, read_only, revoked, created_at, visit_count, kind, 0 AS item_count, \
                     token_nonce \
                     FROM shares WHERE token_hash = ?1",
                    params![token_hash],
                    share_from_row,
                )
                .optional()
        })
        .await
    }

    pub async fn revoke_share(&self, id: i64, creator_id: i64) -> anyhow::Result<bool> {
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE shares SET revoked = 1 WHERE id = ?1 AND creator_id = ?2",
                params![id, creator_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn share_remote_source(&self, id: i64) -> anyhow::Result<Option<(i64, String)>> {
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT root_id, relative_path FROM shares \
                     WHERE id = ?1 AND root_id IS NOT NULL",
                    params![id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
        })
        .await
    }

    pub async fn set_share_remote_source(
        &self,
        id: i64,
        root_id: i64,
        relative_path: &str,
    ) -> anyhow::Result<()> {
        let relative_path = relative_path.to_owned();
        self.call(move |connection| {
            connection.execute(
                "UPDATE shares SET root_id = ?1, relative_path = ?2 WHERE id = ?3",
                params![root_id, relative_path, id],
            )?;
            Ok(())
        })
        .await
    }
}
