//! Roots, uploads, branding, trusted links and server-path queries.

use super::*;

impl Db {
    pub async fn list_roots(&self, user_id: i64) -> anyhow::Result<Vec<Root>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT id, user_id, real_path, alias, read_only, sort_order, kind, mount_id \
                 FROM user_roots WHERE user_id = ?1 ORDER BY sort_order, id",
            )?;
            let rows = statement.query_map(params![user_id], |row| {
                Ok(Root {
                    id: row.get(0)?,
                    user_id: row.get(1)?,
                    real_path: row.get(2)?,
                    alias: row.get(3)?,
                    read_only: row.get::<_, i64>(4)? != 0,
                    sort_order: row.get(5)?,
                    kind: row.get(6)?,
                    mount_id: row.get(7)?,
                })
            })?;
            rows.collect()
        })
        .await
    }

    pub async fn list_all_roots(&self) -> anyhow::Result<Vec<Root>> {
        self.call(|connection| {
            let mut statement = connection.prepare(
                "SELECT id, user_id, real_path, alias, read_only, sort_order, kind, mount_id \
                 FROM user_roots ORDER BY user_id, sort_order, id",
            )?;
            let rows = statement.query_map([], |row| {
                Ok(Root {
                    id: row.get(0)?,
                    user_id: row.get(1)?,
                    real_path: row.get(2)?,
                    alias: row.get(3)?,
                    read_only: row.get::<_, i64>(4)? != 0,
                    sort_order: row.get(5)?,
                    kind: row.get(6)?,
                    mount_id: row.get(7)?,
                })
            })?;
            rows.collect()
        })
        .await
    }

    pub async fn find_root(&self, id: i64, user_id: i64) -> anyhow::Result<Option<Root>> {
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT id, user_id, real_path, alias, read_only, sort_order, kind, mount_id \
                     FROM user_roots WHERE id = ?1 AND user_id = ?2",
                    params![id, user_id],
                    |row| {
                        Ok(Root {
                            id: row.get(0)?,
                            user_id: row.get(1)?,
                            real_path: row.get(2)?,
                            alias: row.get(3)?,
                            read_only: row.get::<_, i64>(4)? != 0,
                            sort_order: row.get(5)?,
                            kind: row.get(6)?,
                            mount_id: row.get(7)?,
                        })
                    },
                )
                .optional()
        })
        .await
    }

    pub async fn ensure_root(
        &self,
        user_id: i64,
        real_path: &str,
        alias: &str,
        read_only: bool,
    ) -> anyhow::Result<i64> {
        let real_path = real_path.to_owned();
        let alias = alias.to_owned();
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO user_roots \
                 (user_id, real_path, alias, read_only, sort_order, created_at) \
                 VALUES (?1, ?2, ?3, ?4, 0, ?5) \
                 ON CONFLICT(user_id, real_path) WHERE kind = 'local' DO NOTHING",
                params![user_id, real_path, alias, read_only as i64, unix_now()],
            )?;
            connection.query_row(
                "SELECT id FROM user_roots WHERE user_id = ?1 AND real_path = ?2",
                params![user_id, real_path],
                |row| row.get(0),
            )
        })
        .await
    }

    pub async fn insert_upload(&self, upload: &UploadSession) -> anyhow::Result<()> {
        let upload = upload.clone();
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO upload_sessions \
                 (id, user_id, root_id, dir_path, filename, total_size, chunk_size, received, \
                  chunk_bitmap, temp_path, sha256, expires_at, created_at, updated_at, remote_upload_id, \
                  if_match, if_none_match, token_id, mtime, verify, hash_status, hash_error, verified_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)",
                params![
                    upload.id,
                    upload.user_id,
                    upload.root_id,
                    upload.dir_path,
                    upload.filename,
                    upload.total_size,
                    upload.chunk_size,
                    upload.received,
                    upload.chunk_bitmap,
                    upload.temp_path,
                    upload.sha256,
                    upload.expires_at,
                    upload.created_at,
                    upload.remote_upload_id,
                    upload.if_match,
                    upload.if_none_match,
                    upload.token_id,
                    upload.mtime,
                    upload.verify,
                    upload.hash_status,
                    upload.hash_error,
                    upload.verified_at
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn find_upload(
        &self,
        id: &str,
        user_id: i64,
    ) -> anyhow::Result<Option<UploadSession>> {
        let id = id.to_owned();
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT id, user_id, root_id, dir_path, filename, total_size, chunk_size, \
                     received, chunk_bitmap, temp_path, expires_at, created_at, updated_at, \
                     remote_upload_id, if_match, if_none_match, token_id, mtime, \
                     sha256, verify, hash_status, hash_error, verified_at \
                     FROM upload_sessions WHERE id = ?1 AND user_id = ?2",
                    params![id, user_id],
                    |row| {
                        Ok(UploadSession {
                            id: row.get(0)?,
                            user_id: row.get(1)?,
                            root_id: row.get(2)?,
                            dir_path: row.get(3)?,
                            filename: row.get(4)?,
                            total_size: row.get(5)?,
                            chunk_size: row.get(6)?,
                            received: row.get(7)?,
                            chunk_bitmap: row.get(8)?,
                            temp_path: row.get(9)?,
                            expires_at: row.get(10)?,
                            created_at: row.get(11)?,
                            updated_at: row.get(12)?,
                            remote_upload_id: row.get(13)?,
                            if_match: row.get(14)?,
                            if_none_match: row.get(15)?,
                            token_id: row.get(16)?,
                            mtime: row.get(17)?,
                            sha256: row.get(18)?,
                            verify: row
                                .get::<_, Option<String>>(19)?
                                .unwrap_or_else(|| "auto".to_owned()),
                            hash_status: row.get(20)?,
                            hash_error: row.get(21)?,
                            verified_at: row.get(22)?,
                        })
                    },
                )
                .optional()
        })
        .await
    }

    pub async fn uploads_for_root(
        &self,
        user_id: i64,
        root_id: i64,
    ) -> anyhow::Result<Vec<UploadSession>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT id, user_id, root_id, dir_path, filename, total_size, chunk_size, \
                        received, chunk_bitmap, temp_path, expires_at, created_at, updated_at, \
                        remote_upload_id, if_match, if_none_match, token_id, mtime, \
                        sha256, verify, hash_status, hash_error, verified_at \
                 FROM upload_sessions WHERE user_id = ?1 AND root_id = ?2",
            )?;
            let rows = statement.query_map(params![user_id, root_id], |row| {
                Ok(UploadSession {
                    id: row.get(0)?,
                    user_id: row.get(1)?,
                    root_id: row.get(2)?,
                    dir_path: row.get(3)?,
                    filename: row.get(4)?,
                    total_size: row.get(5)?,
                    chunk_size: row.get(6)?,
                    received: row.get(7)?,
                    chunk_bitmap: row.get(8)?,
                    temp_path: row.get(9)?,
                    expires_at: row.get(10)?,
                    created_at: row.get(11)?,
                    updated_at: row.get(12)?,
                    remote_upload_id: row.get(13)?,
                    if_match: row.get(14)?,
                    if_none_match: row.get(15)?,
                    token_id: row.get(16)?,
                    mtime: row.get(17)?,
                    sha256: row.get(18)?,
                    verify: row
                        .get::<_, Option<String>>(19)?
                        .unwrap_or_else(|| "auto".to_owned()),
                    hash_status: row.get(20)?,
                    hash_error: row.get(21)?,
                    verified_at: row.get(22)?,
                })
            })?;
            rows.collect()
        })
        .await
    }

    pub async fn update_upload_progress(
        &self,
        id: &str,
        user_id: i64,
        received: i64,
        chunk_bitmap: Vec<u8>,
    ) -> anyhow::Result<bool> {
        let id = id.to_owned();
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE upload_sessions \
                 SET received = ?1, chunk_bitmap = ?2, updated_at = ?3 \
                 WHERE id = ?4 AND user_id = ?5",
                params![received, chunk_bitmap, unix_now(), id, user_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// Merge one received chunk into the bitmap and recompute the received
    /// byte count in a single serialized write.
    ///
    /// Concurrent chunk PUTs would otherwise write back stale bitmap copies and
    /// drop the bits set by other requests, which makes `complete_upload` fail
    /// even though every chunk reached the server. Returns the merged bitmap
    /// and byte count so callers can answer without a second read.
    pub async fn mark_upload_chunk(
        &self,
        id: &str,
        user_id: i64,
        chunk_index: i64,
    ) -> anyhow::Result<(i64, Vec<u8>)> {
        let id = id.to_owned();
        self.call_serialized(move |connection| {
            // A deferred transaction would read first and then fail with
            // SQLITE_BUSY_SNAPSHOT when another writer commits in between.
            // Take the writer lock up front instead.
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (total_size, chunk_size, mut bitmap): (i64, i64, Vec<u8>) = transaction.query_row(
                "SELECT total_size, chunk_size, chunk_bitmap FROM upload_sessions \
                     WHERE id = ?1 AND user_id = ?2",
                params![id, user_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            if chunk_size <= 0 {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let chunks = (total_size + chunk_size - 1) / chunk_size;
            if chunk_index < 0 || chunk_index >= chunks {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let byte_index = (chunk_index / 8) as usize;
            let bit = 1_u8 << (chunk_index % 8);
            let byte = bitmap
                .get_mut(byte_index)
                .ok_or(rusqlite::Error::InvalidQuery)?;
            *byte |= bit;
            let received = (0..chunks)
                .filter(|chunk| {
                    bitmap
                        .get((chunk / 8) as usize)
                        .is_some_and(|value| value & (1_u8 << (chunk % 8)) != 0)
                })
                .map(|chunk| {
                    if chunk == chunks - 1 {
                        total_size - chunk * chunk_size
                    } else {
                        chunk_size
                    }
                })
                .sum::<i64>();
            transaction.execute(
                "UPDATE upload_sessions SET received = ?1, chunk_bitmap = ?2, updated_at = ?3 \
                 WHERE id = ?4 AND user_id = ?5",
                params![received, bitmap, unix_now(), id, user_id],
            )?;
            transaction.commit()?;
            Ok((received, bitmap))
        })
        .await
    }

    pub async fn set_upload_received(
        &self,
        id: &str,
        user_id: i64,
        received: i64,
    ) -> anyhow::Result<()> {
        let id = id.to_owned();
        self.call(move |connection| {
            connection.execute(
                "UPDATE upload_sessions SET received = ?1, updated_at = ?2 \
                 WHERE id = ?3 AND user_id = ?4",
                params![received, unix_now(), id, user_id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn delete_upload(&self, id: &str, user_id: i64) -> anyhow::Result<()> {
        let id = id.to_owned();
        self.call(move |connection| {
            connection.execute(
                "DELETE FROM upload_sessions WHERE id = ?1 AND user_id = ?2",
                params![id, user_id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn insert_share_upload(&self, upload: &ShareUploadSession) -> anyhow::Result<()> {
        let upload = upload.clone();
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO share_upload_sessions \
                 (id, share_id, dir_path, filename, total_size, chunk_size, received, \
                  chunk_bitmap, temp_path, expires_at, created_at, updated_at, mtime, \
                  remote_upload_id) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    upload.id,
                    upload.share_id,
                    upload.dir_path,
                    upload.filename,
                    upload.total_size,
                    upload.chunk_size,
                    upload.received,
                    upload.chunk_bitmap,
                    upload.temp_path,
                    upload.expires_at,
                    upload.created_at,
                    upload.updated_at,
                    upload.mtime,
                    upload.remote_upload_id
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn find_share_upload(
        &self,
        id: &str,
        share_id: i64,
    ) -> anyhow::Result<Option<ShareUploadSession>> {
        let id = id.to_owned();
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT id, share_id, dir_path, filename, total_size, chunk_size, received, \
                     chunk_bitmap, temp_path, expires_at, created_at, updated_at, mtime, \
                     remote_upload_id \
                     FROM share_upload_sessions WHERE id = ?1 AND share_id = ?2",
                    params![id, share_id],
                    |row| {
                        Ok(ShareUploadSession {
                            id: row.get(0)?,
                            share_id: row.get(1)?,
                            dir_path: row.get(2)?,
                            filename: row.get(3)?,
                            total_size: row.get(4)?,
                            chunk_size: row.get(5)?,
                            received: row.get(6)?,
                            chunk_bitmap: row.get(7)?,
                            temp_path: row.get(8)?,
                            expires_at: row.get(9)?,
                            created_at: row.get(10)?,
                            updated_at: row.get(11)?,
                            mtime: row.get(12)?,
                            remote_upload_id: row.get(13)?,
                        })
                    },
                )
                .optional()
        })
        .await
    }

    pub async fn update_share_upload_progress(
        &self,
        id: &str,
        share_id: i64,
        received: i64,
        chunk_bitmap: Vec<u8>,
    ) -> anyhow::Result<bool> {
        let id = id.to_owned();
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE share_upload_sessions \
                 SET received = ?1, chunk_bitmap = ?2, updated_at = ?3 \
                 WHERE id = ?4 AND share_id = ?5",
                params![received, chunk_bitmap, unix_now(), id, share_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// Atomically merge one received share-upload chunk into its bitmap.
    pub async fn mark_share_upload_chunk(
        &self,
        id: &str,
        share_id: i64,
        chunk_index: i64,
    ) -> anyhow::Result<(i64, Vec<u8>)> {
        let id = id.to_owned();
        self.call_serialized(move |connection| {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (total_size, chunk_size, mut bitmap): (i64, i64, Vec<u8>) = transaction.query_row(
                "SELECT total_size, chunk_size, chunk_bitmap FROM share_upload_sessions \
                 WHERE id = ?1 AND share_id = ?2",
                params![id, share_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            if chunk_size <= 0 {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let chunks = (total_size + chunk_size - 1) / chunk_size;
            if chunk_index < 0 || chunk_index >= chunks {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let byte_index = (chunk_index / 8) as usize;
            let bit = 1_u8 << (chunk_index % 8);
            let byte = bitmap
                .get_mut(byte_index)
                .ok_or(rusqlite::Error::InvalidQuery)?;
            *byte |= bit;
            let received = (0..chunks)
                .filter(|chunk| {
                    bitmap
                        .get((chunk / 8) as usize)
                        .is_some_and(|value| value & (1_u8 << (chunk % 8)) != 0)
                })
                .map(|chunk| {
                    if chunk == chunks - 1 {
                        total_size - chunk * chunk_size
                    } else {
                        chunk_size
                    }
                })
                .sum::<i64>();
            transaction.execute(
                "UPDATE share_upload_sessions SET received = ?1, chunk_bitmap = ?2, updated_at = ?3 \
                 WHERE id = ?4 AND share_id = ?5",
                params![received, bitmap, unix_now(), id, share_id],
            )?;
            transaction.commit()?;
            Ok((received, bitmap))
        })
        .await
    }

    pub async fn user_upload_temps(&self, user_id: i64) -> anyhow::Result<Vec<String>> {
        self.call(move |connection| {
            let mut statement =
                connection.prepare("SELECT temp_path FROM upload_sessions WHERE user_id = ?1")?;
            let rows = statement.query_map(params![user_id], |row| row.get(0))?;
            rows.collect()
        })
        .await
    }

    pub async fn share_upload_temps_for_creator(
        &self,
        user_id: i64,
    ) -> anyhow::Result<Vec<String>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT s.temp_path FROM share_upload_sessions s                  JOIN shares sh ON sh.id = s.share_id WHERE sh.creator_id = ?1",
            )?;
            let rows = statement.query_map(params![user_id], |row| row.get(0))?;
            rows.collect()
        })
        .await
    }

    pub async fn share_upload_temps_for_share(&self, share_id: i64) -> anyhow::Result<Vec<String>> {
        self.call(move |connection| {
            let mut statement = connection
                .prepare("SELECT temp_path FROM share_upload_sessions WHERE share_id = ?1")?;
            let rows = statement.query_map(params![share_id], |row| row.get(0))?;
            rows.collect()
        })
        .await
    }

    pub async fn delete_share_upload(&self, id: &str, share_id: i64) -> anyhow::Result<()> {
        let id = id.to_owned();
        self.call(move |connection| {
            connection.execute(
                "DELETE FROM share_upload_sessions WHERE id = ?1 AND share_id = ?2",
                params![id, share_id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn take_expired_share_upload_temps(&self, now: i64) -> anyhow::Result<Vec<String>> {
        self.call(move |connection| {
            let mut statement = connection
                .prepare("SELECT temp_path FROM share_upload_sessions WHERE expires_at < ?1")?;
            let paths = statement
                .query_map(params![now], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            connection.execute(
                "DELETE FROM share_upload_sessions WHERE expires_at < ?1",
                params![now],
            )?;
            Ok(paths)
        })
        .await
    }

    pub async fn branding_icon(&self) -> anyhow::Result<Option<BrandingIcon>> {
        self.call(|connection| {
            connection
                .query_row(
                    "SELECT icon, mime_type, version, updated_at FROM branding WHERE id = 1",
                    [],
                    |row| {
                        Ok(BrandingIcon {
                            icon: row.get(0)?,
                            mime_type: row.get(1)?,
                            version: row.get(2)?,
                            updated_at: row.get(3)?,
                        })
                    },
                )
                .optional()
        })
        .await
    }

    pub async fn set_branding_icon(&self, icon: Vec<u8>, mime_type: &str) -> anyhow::Result<i64> {
        let mime_type = mime_type.to_owned();
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO branding (id, icon, mime_type, version, updated_at) \
                 VALUES (1, ?1, ?2, 1, ?3) \
                 ON CONFLICT(id) DO UPDATE SET \
                   icon = excluded.icon, mime_type = excluded.mime_type, \
                   version = branding.version + 1, updated_at = excluded.updated_at",
                params![icon, mime_type, unix_now()],
            )?;
            let version =
                connection.query_row("SELECT version FROM branding WHERE id = 1", [], |row| {
                    row.get(0)
                })?;
            Ok(version)
        })
        .await
    }

    pub async fn delete_branding_icon(&self) -> anyhow::Result<bool> {
        self.call(|connection| {
            let removed = connection.execute("DELETE FROM branding WHERE id = 1", [])?;
            Ok(removed > 0)
        })
        .await
    }

    pub async fn count_active_uploads(&self, user_id: i64, now: i64) -> anyhow::Result<usize> {
        self.call(move |connection| {
            let count = connection.query_row(
                "SELECT COUNT(*) FROM upload_sessions WHERE user_id = ?1 AND expires_at > ?2",
                params![user_id, now],
                |row| row.get::<_, i64>(0),
            )?;
            Ok(count.max(0) as usize)
        })
        .await
    }

    pub async fn take_expired_upload_temps(&self, now: i64) -> anyhow::Result<Vec<String>> {
        self.call(move |connection| {
            let mut statement = connection
                .prepare("SELECT temp_path FROM upload_sessions WHERE expires_at < ?1")?;
            let paths = statement
                .query_map(params![now], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            connection.execute(
                "DELETE FROM upload_sessions WHERE expires_at < ?1",
                params![now],
            )?;
            Ok(paths)
        })
        .await
    }

    pub async fn add_root(
        &self,
        user_id: i64,
        real_path: &str,
        alias: &str,
        read_only: bool,
        sort_order: i64,
    ) -> anyhow::Result<i64> {
        let real_path = real_path.to_owned();
        let alias = alias.to_owned();
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO user_roots \
                 (user_id, real_path, alias, read_only, sort_order, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    user_id,
                    real_path,
                    alias,
                    read_only as i64,
                    sort_order,
                    unix_now()
                ],
            )?;
            Ok(connection.last_insert_rowid())
        })
        .await
    }

    /// Reorder only the submitted roots by permuting the `sort_order` slots
    /// they already occupy. Roots in other groups keep their positions, so a
    /// temporary offline root does not jump when it comes back.
    pub async fn reorder_roots(&self, user_id: i64, ids: &[i64]) -> anyhow::Result<bool> {
        let ids = ids.to_vec();
        self.call(move |connection| {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let roots: Vec<i64> = {
                let mut statement = transaction.prepare(
                    "SELECT id FROM user_roots WHERE user_id = ?1 ORDER BY sort_order, id",
                )?;
                statement
                    .query_map(params![user_id], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?
            };
            if ids.is_empty() || ids.len() > roots.len() {
                return Ok(false);
            }
            let mut position = std::collections::HashMap::new();
            for (index, id) in roots.iter().enumerate() {
                position.insert(*id, index as i64);
                transaction.execute(
                    "UPDATE user_roots SET sort_order = ?1 WHERE id = ?2",
                    params![index as i64, id],
                )?;
            }
            let mut slots = Vec::with_capacity(ids.len());
            for id in &ids {
                let Some(value) = position.get(id) else {
                    return Ok(false);
                };
                slots.push(*value);
            }
            let mut unique = slots.clone();
            unique.sort_unstable();
            unique.dedup();
            if unique.len() != slots.len() {
                return Ok(false);
            }
            slots.sort_unstable();
            for (slot, id) in slots.iter().zip(ids.iter()) {
                transaction.execute(
                    "UPDATE user_roots SET sort_order = ?1 WHERE id = ?2 AND user_id = ?3",
                    params![slot, id, user_id],
                )?;
            }
            transaction.commit()?;
            Ok(true)
        })
        .await
    }

    pub async fn update_root(
        &self,
        id: i64,
        user_id: i64,
        alias: &str,
        read_only: bool,
        sort_order: i64,
    ) -> anyhow::Result<bool> {
        let alias = alias.to_owned();
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE user_roots SET alias = ?1, read_only = ?2, sort_order = ?3 \
                 WHERE id = ?4 AND user_id = ?5",
                params![alias, read_only as i64, sort_order, id, user_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn delete_root(&self, id: i64, user_id: i64) -> anyhow::Result<bool> {
        self.call(move |connection| {
            let changed = connection.execute(
                "DELETE FROM user_roots WHERE id = ?1 AND user_id = ?2",
                params![id, user_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn list_trusted_links(&self) -> anyhow::Result<Vec<TrustedLink>> {
        self.call(|connection| {
            let mut statement = connection.prepare(
                "SELECT id, link_path, target_path, link_dev, link_ino, link_mtime, \
                 target_dev, target_ino, access, created_at FROM trusted_links ORDER BY id",
            )?;
            let rows = statement.query_map([], |row| {
                Ok(TrustedLink {
                    id: row.get(0)?,
                    link_path: row.get(1)?,
                    target_path: row.get(2)?,
                    link_dev: row.get(3)?,
                    link_ino: row.get(4)?,
                    link_mtime: row.get(5)?,
                    target_dev: row.get(6)?,
                    target_ino: row.get(7)?,
                    access: row.get(8)?,
                    created_at: row.get(9)?,
                })
            })?;
            rows.collect()
        })
        .await
    }

    pub async fn insert_trusted_link(&self, link: &TrustedLink) -> anyhow::Result<i64> {
        let link_path = link.link_path.clone();
        let target_path = link.target_path.clone();
        let link_dev = link.link_dev;
        let link_ino = link.link_ino;
        let link_mtime = link.link_mtime;
        let target_dev = link.target_dev;
        let target_ino = link.target_ino;
        let access = link.access.clone();
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO trusted_links \
                 (link_path, target_path, link_dev, link_ino, link_mtime, target_dev, target_ino, access, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    link_path,
                    target_path,
                    link_dev,
                    link_ino,
                    link_mtime,
                    target_dev,
                    target_ino,
                    access,
                    unix_now()
                ],
            )?;
            Ok(connection.last_insert_rowid())
        })
        .await
    }

    pub async fn delete_trusted_link(&self, id: i64) -> anyhow::Result<bool> {
        self.call(move |connection| {
            let changed =
                connection.execute("DELETE FROM trusted_links WHERE id = ?1", params![id])?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn list_server_paths(&self) -> anyhow::Result<Vec<ServerPath>> {
        self.call(|connection| {
            let mut statement = connection.prepare(
                "SELECT id, alias, real_path, created_at FROM server_paths ORDER BY alias COLLATE NOCASE",
            )?;
            let rows = statement.query_map([], |row| {
                Ok(ServerPath {
                    id: row.get(0)?,
                    alias: row.get(1)?,
                    real_path: row.get(2)?,
                    created_at: row.get(3)?,
                })
            })?;
            rows.collect()
        })
        .await
    }

    pub async fn insert_server_path(&self, alias: &str, real_path: &str) -> anyhow::Result<i64> {
        let alias = alias.to_owned();
        let real_path = real_path.to_owned();
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO server_paths (alias, real_path, created_at) VALUES (?1, ?2, ?3)",
                params![alias, real_path, unix_now()],
            )?;
            Ok(connection.last_insert_rowid())
        })
        .await
    }

    pub async fn update_server_path_alias(
        &self,
        id: i64,
        alias: &str,
    ) -> anyhow::Result<Option<Vec<i64>>> {
        let alias = alias.to_owned();
        self.call(move |connection| {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let real_path = transaction
                .query_row(
                    "SELECT real_path FROM server_paths WHERE id = ?1",
                    params![id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            let Some(real_path) = real_path else {
                transaction.commit()?;
                return Ok(None);
            };
            transaction.execute(
                "UPDATE server_paths SET alias = ?1 WHERE id = ?2",
                params![alias, id],
            )?;
            // Assigned roots mirror the server path alias, so renaming an
            // external path updates every user card without a second edit.
            transaction.execute(
                "UPDATE user_roots SET alias = ?1 WHERE real_path = ?2",
                params![alias, real_path],
            )?;
            let mut statement = transaction
                .prepare("SELECT DISTINCT user_id FROM user_roots WHERE real_path = ?1")?;
            let owners = statement
                .query_map(params![real_path], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(statement);
            transaction.commit()?;
            Ok(Some(owners))
        })
        .await
    }

    pub async fn delete_server_path(&self, id: i64) -> anyhow::Result<bool> {
        self.call(move |connection| {
            let changed =
                connection.execute("DELETE FROM server_paths WHERE id = ?1", params![id])?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn count_roots_for_path(&self, real_path: &str) -> anyhow::Result<i64> {
        let real_path = real_path.to_owned();
        self.call(move |connection| {
            connection.query_row(
                "SELECT COUNT(*) FROM user_roots WHERE real_path = ?1",
                params![real_path],
                |row| row.get(0),
            )
        })
        .await
    }
}
