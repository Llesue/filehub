use rusqlite::{OptionalExtension, params};

use crate::db::{Db, unix_now};

#[derive(Debug, Clone)]
pub struct FederationGrant {
    pub id: i64,
    pub user_id: i64,
    pub root_id: i64,
    pub real_path: String,
    pub label: String,
    pub mode: String,
    pub revoked: bool,
    pub created_at: i64,
    pub allow_chain_share: bool,
    /// Downstream may create public share links for this remote directory.
    pub allow_public_share: bool,
    /// Downstream may create further grants / remote sharing for this directory.
    pub allow_chain_grant: bool,
    pub chain_depth: i64,
    pub chain_path: String,
}

#[derive(Debug, Clone)]
pub struct FederationToken {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub prefix: String,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub revoked: bool,
    pub last_used_at: Option<i64>,
    /// For short-lived direct-chat tokens: the token that delegated it.
    pub delegated_from_token: Option<i64>,
    /// The grant on the delegating instance that bounds this token.
    pub delegated_from_grant: Option<i64>,
}

fn grant_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FederationGrant> {
    Ok(FederationGrant {
        id: row.get(0)?,
        user_id: row.get(1)?,
        root_id: row.get(2)?,
        real_path: row.get(3)?,
        label: row.get(4)?,
        mode: row.get(5)?,
        revoked: row.get::<_, i64>(6)? != 0,
        created_at: row.get(7)?,
        allow_chain_share: row.get::<_, i64>(8)? != 0,
        allow_public_share: row.get::<_, i64>(11)? != 0,
        allow_chain_grant: row.get::<_, i64>(12)? != 0,
        chain_depth: row.get(9)?,
        chain_path: row.get(10)?,
    })
}

fn token_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FederationToken> {
    Ok(FederationToken {
        id: row.get(0)?,
        user_id: row.get(1)?,
        name: row.get(2)?,
        prefix: row.get(3)?,
        created_at: row.get(4)?,
        expires_at: row.get(5)?,
        revoked: row.get::<_, i64>(6)? != 0,
        last_used_at: row.get(7)?,
        delegated_from_token: row.get(8)?,
        delegated_from_grant: row.get(9)?,
    })
}

impl Db {
    pub async fn federation_instance_id(&self) -> anyhow::Result<String> {
        self.call(|connection| {
            let existing: Option<String> = connection
                .query_row(
                    "SELECT value FROM server_secrets WHERE name = 'federation.instance_id'",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(value) = existing {
                return Ok(value);
            }
            let value = crate::auth::random_token(18);
            connection.execute(
                "INSERT INTO server_secrets (name, value) VALUES ('federation.instance_id', ?1)",
                params![value],
            )?;
            Ok(value)
        })
        .await
    }

    pub async fn federation_find_token(
        &self,
        token_hash: &str,
    ) -> anyhow::Result<Option<FederationToken>> {
        let token_hash = token_hash.to_owned();
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT id, user_id, name, prefix, created_at, expires_at, revoked, last_used_at, \
                            delegated_from_token, delegated_from_grant \
                     FROM federation_tokens WHERE token_hash = ?1",
                    params![token_hash],
                    token_from_row,
                )
                .optional()
        })
        .await
    }

    pub async fn federation_update_mount_grant(
        &self,
        id: i64,
        user_id: i64,
        label: Option<&str>,
    ) -> anyhow::Result<()> {
        let label = label.map(str::to_owned);
        self.call(move |connection| {
            connection.execute(
                "UPDATE federation_mounts SET grant_label = COALESCE(?1, grant_label) \
                 WHERE id = ?2 AND user_id = ?3",
                params![label, id, user_id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn federation_update_mount_permissions(
        &self,
        id: i64,
        user_id: i64,
        allow_public_share: bool,
        allow_chain_grant: bool,
    ) -> anyhow::Result<()> {
        let allow_chain_share = allow_public_share || allow_chain_grant;
        self.call(move |connection| {
            connection.execute(
                "UPDATE federation_mounts \
                 SET allow_chain_share = ?1, allow_public_share = ?2, allow_chain_grant = ?3 \
                 WHERE id = ?4 AND user_id = ?5",
                params![
                    allow_chain_share as i64,
                    allow_public_share as i64,
                    allow_chain_grant as i64,
                    id,
                    user_id
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn federation_update_mount_chain(
        &self,
        id: i64,
        user_id: i64,
        allow_public_share: bool,
        allow_chain_grant: bool,
        chain_depth: i64,
        chain_path: &str,
    ) -> anyhow::Result<()> {
        let chain_path = chain_path.to_owned();
        let allow_chain_share = allow_public_share || allow_chain_grant;
        self.call(move |connection| {
            connection.execute(
                "UPDATE federation_mounts \
                 SET allow_chain_share = ?1, allow_public_share = ?2, allow_chain_grant = ?3, \
                     chain_depth = ?4, chain_path = ?5 \
                 WHERE id = ?6 AND user_id = ?7",
                params![
                    allow_chain_share as i64,
                    allow_public_share as i64,
                    allow_chain_grant as i64,
                    chain_depth,
                    chain_path,
                    id,
                    user_id
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn federation_token_prefix(&self, id: i64) -> anyhow::Result<Option<String>> {
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT prefix FROM federation_tokens WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()
        })
        .await
    }

    pub async fn federation_token_alive(&self, id: i64) -> anyhow::Result<bool> {
        self.call(move |connection| {
            let row: Option<(i64, Option<i64>)> = connection
                .query_row(
                    "SELECT revoked, expires_at FROM federation_tokens WHERE id = ?1",
                    params![id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            Ok(row.is_some_and(|(revoked, expires)| {
                revoked == 0 && expires.is_none_or(|value| value > unix_now())
            }))
        })
        .await
    }

    pub async fn federation_token_grants(
        &self,
        token_id: i64,
    ) -> anyhow::Result<Vec<FederationGrant>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT g.id, g.user_id, g.root_id, g.real_path, g.label, g.mode, g.revoked, g.created_at, \
                        g.allow_chain_share, g.chain_depth, g.chain_path, g.allow_public_share, g.allow_chain_grant \
                 FROM federation_grants g \
                 JOIN federation_token_grants tg ON tg.grant_id = g.id \
                 WHERE tg.token_id = ?1 AND g.revoked = 0 ORDER BY g.id",
            )?;
            let rows = statement.query_map(params![token_id], grant_from_row)?;
            rows.collect()
        })
        .await
    }

    pub async fn federation_grant(&self, id: i64) -> anyhow::Result<Option<FederationGrant>> {
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT id, user_id, root_id, real_path, label, mode, revoked, created_at, \
                        allow_chain_share, chain_depth, chain_path, allow_public_share, allow_chain_grant \
                     FROM federation_grants WHERE id = ?1",
                    params![id],
                    grant_from_row,
                )
                .optional()
        })
        .await
    }

    pub async fn federation_list_grants(
        &self,
        user_id: i64,
    ) -> anyhow::Result<Vec<FederationGrant>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT id, user_id, root_id, real_path, label, mode, revoked, created_at, \
                        allow_chain_share, chain_depth, chain_path, allow_public_share, allow_chain_grant \
                 FROM federation_grants WHERE user_id = ?1 ORDER BY created_at DESC, id DESC",
            )?;
            let rows = statement.query_map(params![user_id], grant_from_row)?;
            rows.collect()
        })
        .await
    }

    pub async fn federation_create_grant(
        &self,
        user_id: i64,
        root_id: i64,
        real_path: &str,
        label: &str,
        mode: &str,
    ) -> anyhow::Result<i64> {
        self.federation_create_chained_grant(
            user_id, root_id, real_path, label, mode, false, false, 0, "[]",
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn federation_create_chained_grant(
        &self,
        user_id: i64,
        root_id: i64,
        real_path: &str,
        label: &str,
        mode: &str,
        allow_public_share: bool,
        allow_chain_grant: bool,
        chain_depth: i64,
        chain_path: &str,
    ) -> anyhow::Result<i64> {
        let real_path = real_path.to_owned();
        let label = label.to_owned();
        let mode = mode.to_owned();
        let chain_path = chain_path.to_owned();
        let allow_chain_share = allow_public_share || allow_chain_grant;
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO federation_grants \
                 (user_id, root_id, real_path, label, mode, revoked, created_at, \
                  allow_chain_share, chain_depth, chain_path, allow_public_share, allow_chain_grant) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    user_id,
                    root_id,
                    real_path,
                    label,
                    mode,
                    unix_now(),
                    allow_chain_share as i64,
                    chain_depth,
                    chain_path,
                    allow_public_share as i64,
                    allow_chain_grant as i64
                ],
            )?;
            Ok(connection.last_insert_rowid())
        })
        .await
    }

    pub async fn federation_update_grant_permissions(
        &self,
        id: i64,
        user_id: i64,
        allow_public_share: bool,
        allow_chain_grant: bool,
    ) -> anyhow::Result<bool> {
        let allow_chain_share = allow_public_share || allow_chain_grant;
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE federation_grants \
                 SET allow_chain_share = ?1, allow_public_share = ?2, allow_chain_grant = ?3 \
                 WHERE id = ?4 AND user_id = ?5 AND revoked = 0",
                params![
                    allow_chain_share as i64,
                    allow_public_share as i64,
                    allow_chain_grant as i64,
                    id,
                    user_id
                ],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn federation_update_grant(
        &self,
        id: i64,
        user_id: i64,
        label: Option<&str>,
        mode: Option<&str>,
    ) -> anyhow::Result<bool> {
        let label = label.map(str::to_owned);
        let mode = mode.map(str::to_owned);
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE federation_grants SET label = COALESCE(?1, label), \
                        mode = COALESCE(?2, mode) \
                 WHERE id = ?3 AND user_id = ?4 AND revoked = 0",
                params![label, mode, id, user_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn federation_revoke_grant(&self, id: i64, user_id: i64) -> anyhow::Result<bool> {
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let changed = transaction.execute(
                "UPDATE federation_grants SET revoked = 1                  WHERE id = ?1 AND user_id = ?2 AND revoked = 0",
                params![id, user_id],
            )?;
            if changed == 0 {
                return Ok(false);
            }
            transaction.execute(
                "DELETE FROM federation_token_grants WHERE grant_id = ?1",
                params![id],
            )?;
            transaction.commit()?;
            Ok(true)
        })
        .await
    }

    pub async fn federation_list_tokens(
        &self,
        user_id: i64,
    ) -> anyhow::Result<Vec<FederationToken>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT id, user_id, name, prefix, created_at, expires_at, revoked, last_used_at, \
                        delegated_from_token, delegated_from_grant \
                 FROM federation_tokens WHERE user_id = ?1 ORDER BY created_at DESC, id DESC",
            )?;
            let rows = statement.query_map(params![user_id], token_from_row)?;
            rows.collect()
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn federation_create_token(
        &self,
        user_id: i64,
        name: &str,
        token_hash: &str,
        prefix: &str,
        expires_at: Option<i64>,
        grant_ids: &[i64],
    ) -> anyhow::Result<i64> {
        let name = name.to_owned();
        let token_hash = token_hash.to_owned();
        let prefix = prefix.to_owned();
        let grant_ids = grant_ids.to_vec();
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            transaction.execute(
                "INSERT INTO federation_tokens \
                 (user_id, name, token_hash, prefix, created_at, expires_at, revoked) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
                params![user_id, name, token_hash, prefix, unix_now(), expires_at],
            )?;
            let token_id = transaction.last_insert_rowid();
            for grant_id in grant_ids {
                transaction.execute(
                    "INSERT OR IGNORE INTO federation_token_grants (token_id, grant_id) \
                     VALUES (?1, ?2)",
                    params![token_id, grant_id],
                )?;
            }
            transaction.commit()?;
            Ok(token_id)
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn federation_create_delegated_token(
        &self,
        user_id: i64,
        name: &str,
        token_hash: &str,
        prefix: &str,
        expires_at: i64,
        grant_id: i64,
        parent_token: i64,
        parent_grant: i64,
    ) -> anyhow::Result<i64> {
        let name = name.to_owned();
        let token_hash = token_hash.to_owned();
        let prefix = prefix.to_owned();
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            transaction.execute(
                "INSERT INTO federation_tokens \
                 (user_id, name, token_hash, prefix, created_at, expires_at, revoked, \
                  delegated_from_token, delegated_from_grant) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8)",
                params![
                    user_id,
                    name,
                    token_hash,
                    prefix,
                    unix_now(),
                    expires_at,
                    parent_token,
                    parent_grant
                ],
            )?;
            let token_id = transaction.last_insert_rowid();
            transaction.execute(
                "INSERT OR IGNORE INTO federation_token_grants (token_id, grant_id) \
                 VALUES (?1, ?2)",
                params![token_id, grant_id],
            )?;
            transaction.commit()?;
            Ok(token_id)
        })
        .await
    }

    /// Remove expired direct-chat tokens and the grants that were created
    /// solely for them. Grants still referenced by another token are kept.
    pub async fn federation_prune_delegated(&self) -> anyhow::Result<usize> {
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let mut grants = Vec::new();
            {
                let mut statement = transaction.prepare(
                    "SELECT delegated_from_grant FROM federation_tokens \
                     WHERE delegated_from_token IS NOT NULL \
                       AND expires_at IS NOT NULL AND expires_at <= ?1",
                )?;
                let rows =
                    statement.query_map(params![unix_now()], |row| row.get::<_, Option<i64>>(0))?;
                for grant in rows {
                    if let Some(grant) = grant? {
                        grants.push(grant);
                    }
                }
            }
            let removed = transaction.execute(
                "DELETE FROM federation_token_grants WHERE token_id IN (\
                   SELECT id FROM federation_tokens WHERE delegated_from_token IS NOT NULL \
                     AND expires_at IS NOT NULL AND expires_at <= ?1)",
                params![unix_now()],
            )?;
            transaction.execute(
                "DELETE FROM federation_tokens WHERE delegated_from_token IS NOT NULL \
                   AND expires_at IS NOT NULL AND expires_at <= ?1",
                params![unix_now()],
            )?;
            for grant in grants {
                transaction.execute(
                    "DELETE FROM federation_grants WHERE id = ?1 \
                       AND NOT EXISTS (SELECT 1 FROM federation_token_grants WHERE grant_id = ?1)",
                    params![grant],
                )?;
            }
            transaction.commit()?;
            Ok(removed)
        })
        .await
    }

    pub async fn federation_revoke_token(&self, id: i64, user_id: i64) -> anyhow::Result<bool> {
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE federation_tokens SET revoked = 1 WHERE id = ?1 AND user_id = ?2 AND revoked = 0",
                params![id, user_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn federation_update_token_name(
        &self,
        id: i64,
        user_id: i64,
        name: &str,
    ) -> anyhow::Result<bool> {
        let name = name.to_owned();
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let changed = transaction.execute(
                "UPDATE federation_tokens SET name = ?1 \
                 WHERE id = ?2 AND user_id = ?3 AND revoked = 0",
                params![name, id, user_id],
            )?;
            if changed == 0 {
                return Ok(false);
            }
            transaction.execute(
                "UPDATE federation_mount_tokens SET token_name = ?1, updated_at = ?2 \
                 WHERE token_key = (\
                   SELECT token_hash FROM federation_tokens WHERE id = ?3 AND user_id = ?4\
                 )",
                params![name, unix_now(), id, user_id],
            )?;
            transaction.commit()?;
            Ok(true)
        })
        .await
    }

    pub async fn federation_update_mount_token_name(
        &self,
        mount_id: i64,
        name: &str,
    ) -> anyhow::Result<()> {
        let name = name.to_owned();
        self.call(move |connection| {
            connection.execute(
                "UPDATE federation_mount_tokens SET token_name = ?1, updated_at = ?2 \
                 WHERE mount_id = ?3",
                params![name, unix_now(), mount_id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn federation_update_token_expiry(
        &self,
        id: i64,
        user_id: i64,
        expires_at: Option<i64>,
    ) -> anyhow::Result<bool> {
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE federation_tokens SET expires_at = ?1 \
                 WHERE id = ?2 AND user_id = ?3 AND revoked = 0",
                params![expires_at, id, user_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn federation_token_activity(
        &self,
        user_id: i64,
        token_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<FederationTokenActivity>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT op, path, status, bytes, ip, created_at FROM federation_op_log \
                 WHERE user_id = ?1 AND token_id = ?2 ORDER BY id DESC LIMIT ?3",
            )?;
            let rows = statement.query_map(
                params![user_id, token_id, limit.clamp(1, 500) as i64],
                |row| {
                    Ok(FederationTokenActivity {
                        op: row.get(0)?,
                        path: row.get(1)?,
                        status: row.get(2)?,
                        bytes: row.get(3)?,
                        ip: row.get(4)?,
                        created_at: row.get(5)?,
                    })
                },
            )?;
            rows.collect()
        })
        .await
    }

    pub async fn federation_update_token_hash(
        &self,
        id: i64,
        user_id: i64,
        token_hash: &str,
        prefix: &str,
    ) -> anyhow::Result<bool> {
        let token_hash = token_hash.to_owned();
        let prefix = prefix.to_owned();
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE federation_tokens SET token_hash = ?1, prefix = ?2 \
                 WHERE id = ?3 AND user_id = ?4 AND revoked = 0",
                params![token_hash, prefix, id, user_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn federation_token_grant_ids(&self, token_id: i64) -> anyhow::Result<Vec<i64>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT tg.grant_id FROM federation_token_grants tg                  JOIN federation_grants g ON g.id = tg.grant_id                  WHERE tg.token_id = ?1 AND g.revoked = 0 ORDER BY tg.grant_id",
            )?;
            let rows = statement.query_map(params![token_id], |row| row.get(0))?;
            rows.collect()
        })
        .await
    }

    pub async fn federation_count_grants(&self, user_id: i64) -> anyhow::Result<i64> {
        self.call(move |connection| {
            connection.query_row(
                "SELECT COUNT(*) FROM federation_grants WHERE user_id = ?1 AND revoked = 0",
                params![user_id],
                |row| row.get(0),
            )
        })
        .await
    }

    pub async fn federation_count_tokens(&self, user_id: i64) -> anyhow::Result<i64> {
        self.call(move |connection| {
            connection.query_row(
                "SELECT COUNT(*) FROM federation_tokens WHERE user_id = ?1 AND revoked = 0",
                params![user_id],
                |row| row.get(0),
            )
        })
        .await
    }

    pub async fn federation_grant_token_count(&self, grant_id: i64) -> anyhow::Result<i64> {
        self.call(move |connection| {
            connection.query_row(
                "SELECT COUNT(*) FROM federation_token_grants tg \
                 JOIN federation_tokens t ON t.id = tg.token_id \
                 WHERE tg.grant_id = ?1 AND t.revoked = 0",
                params![grant_id],
                |row| row.get(0),
            )
        })
        .await
    }

    pub async fn federation_touch_token(&self, id: i64) -> anyhow::Result<()> {
        self.call(move |connection| {
            connection.execute(
                "UPDATE federation_tokens SET last_used_at = ?1 WHERE id = ?2",
                params![unix_now(), id],
            )?;
            Ok(())
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn federation_log(
        &self,
        user_id: i64,
        token_id: i64,
        grant_id: Option<i64>,
        op: &str,
        path: Option<&str>,
        status: i64,
        bytes: i64,
        duration_ms: i64,
        ip: Option<&str>,
    ) -> anyhow::Result<()> {
        let op = op.to_owned();
        let path = path.map(str::to_owned);
        let ip = ip.map(str::to_owned);
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO federation_op_log \
                 (user_id, token_id, grant_id, op, path, status, bytes, duration_ms, ip, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    user_id,
                    token_id,
                    grant_id,
                    op,
                    path,
                    status,
                    bytes,
                    duration_ms,
                    ip,
                    unix_now()
                ],
            )?;
            Ok(())
        })
        .await
    }
}

#[derive(Debug, Clone)]
pub struct FederationMount {
    pub id: i64,
    pub user_id: i64,
    pub root_id: i64,
    pub base_url: String,
    pub grant_id: i64,
    pub grant_label: String,
    pub mode: String,
    pub owner_name: String,
    pub avatar_version: i64,
    pub peer_version: String,
    pub capabilities: String,
    pub token_ciphertext: String,
    pub created_at: i64,
    pub last_ok_at: Option<i64>,
    pub last_error: Option<String>,
    pub last_error_code: Option<String>,
    pub peer_instance_id: String,
    pub allow_chain_share: bool,
    /// Downstream may create public share links for this mounted directory.
    pub allow_public_share: bool,
    /// Downstream may create further grants / remote sharing for this directory.
    pub allow_chain_grant: bool,
    /// Read-only latch: 1 while the mount stays read-only until the user
    /// explicitly switches it back to read-write. An upstream read-only mode
    /// sets this; an upstream read-write mode does not clear it.
    pub read_only_locked: bool,
    pub chain_depth: i64,
    pub chain_path: String,
}

/// Result of intersecting a mount's local mode with the upstream grant.
#[derive(Debug, Default)]
pub struct MountModeChange {
    pub mode_changed: bool,
    pub downgraded_grants: Vec<i64>,
    pub downgraded_shares: Vec<i64>,
}

#[derive(Debug, Clone)]
pub struct FederationMountToken {
    pub mount_id: i64,
    pub token_key: String,
    pub token_name: String,
    pub token_prefix: String,
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct FederationMountEndpoint {
    pub id: i64,
    pub mount_id: i64,
    pub url: String,
    pub sort_order: i64,
    pub state: String,
    pub last_ok_at: Option<i64>,
    pub last_error: Option<String>,
    pub last_error_code: Option<String>,
}

fn mount_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FederationMount> {
    Ok(FederationMount {
        id: row.get(0)?,
        user_id: row.get(1)?,
        root_id: row.get(2)?,
        base_url: row.get(3)?,
        grant_id: row.get(4)?,
        grant_label: row.get(5)?,
        mode: row.get(6)?,
        owner_name: row.get(14)?,
        avatar_version: row.get(15)?,
        peer_version: row.get(7)?,
        capabilities: row.get(8)?,
        token_ciphertext: row.get(9)?,
        created_at: row.get(10)?,
        last_ok_at: row.get(11)?,
        last_error: row.get(12)?,
        last_error_code: row.get(13)?,
        peer_instance_id: row.get(16)?,
        allow_chain_share: row.get::<_, i64>(17)? != 0,
        allow_public_share: row.get::<_, i64>(20)? != 0,
        allow_chain_grant: row.get::<_, i64>(21)? != 0,
        read_only_locked: row.get::<_, i64>(22)? != 0,
        chain_depth: row.get(18)?,
        chain_path: row.get(19)?,
    })
}

impl Db {
    pub async fn federation_mount_key(&self) -> anyhow::Result<String> {
        self.call(|connection| {
            let existing: Option<String> = connection
                .query_row(
                    "SELECT value FROM server_secrets WHERE name = 'federation.mount_key'",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(value) = existing {
                return Ok(value);
            }
            let value = crate::auth::random_token(32);
            connection.execute(
                "INSERT INTO server_secrets (name, value) VALUES ('federation.mount_key', ?1)",
                params![value],
            )?;
            Ok(value)
        })
        .await
    }

    pub async fn federation_add_remote_root(
        &self,
        user_id: i64,
        alias: &str,
        real_path: &str,
        read_only: bool,
    ) -> anyhow::Result<i64> {
        let alias = alias.to_owned();
        let real_path = real_path.to_owned();
        self.call(move |connection| {
            let next: i64 = connection.query_row(
                "SELECT COALESCE(MAX(sort_order), 0) + 1 FROM user_roots WHERE user_id = ?1",
                params![user_id],
                |row| row.get(0),
            )?;
            connection.execute(
                "INSERT INTO user_roots \
                 (user_id, real_path, alias, read_only, sort_order, created_at, kind, mount_id) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'remote', NULL)",
                params![
                    user_id,
                    real_path,
                    alias,
                    read_only as i64,
                    next,
                    unix_now()
                ],
            )?;
            Ok(connection.last_insert_rowid())
        })
        .await
    }

    pub async fn federation_bind_root(&self, root_id: i64, mount_id: i64) -> anyhow::Result<()> {
        self.call(move |connection| {
            connection.execute(
                "UPDATE user_roots SET mount_id = ?1 WHERE id = ?2",
                params![mount_id, root_id],
            )?;
            Ok(())
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn federation_mount_token(
        &self,
        mount_id: i64,
    ) -> anyhow::Result<Option<FederationMountToken>> {
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT mount_id, token_key, token_name, token_prefix, expires_at \
                     FROM federation_mount_tokens WHERE mount_id = ?1",
                    params![mount_id],
                    |row| {
                        Ok(FederationMountToken {
                            mount_id: row.get(0)?,
                            token_key: row.get(1)?,
                            token_name: row.get(2)?,
                            token_prefix: row.get(3)?,
                            expires_at: row.get(4)?,
                        })
                    },
                )
                .optional()
        })
        .await
    }

    pub async fn federation_list_mount_tokens(
        &self,
        user_id: i64,
    ) -> anyhow::Result<std::collections::HashMap<i64, FederationMountToken>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT mt.mount_id, mt.token_key, mt.token_name, mt.token_prefix, mt.expires_at \
                 FROM federation_mount_tokens mt \
                 JOIN federation_mounts m ON m.id = mt.mount_id \
                 WHERE m.user_id = ?1",
            )?;
            let rows = statement.query_map(params![user_id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    FederationMountToken {
                        mount_id: row.get(0)?,
                        token_key: row.get(1)?,
                        token_name: row.get(2)?,
                        token_prefix: row.get(3)?,
                        expires_at: row.get(4)?,
                    },
                ))
            })?;
            let mut tokens = std::collections::HashMap::new();
            for row in rows {
                let (id, token) = row?;
                tokens.insert(id, token);
            }
            Ok(tokens)
        })
        .await
    }

    pub async fn federation_upsert_mount_token(
        &self,
        mount_id: i64,
        token_key: &str,
        token_name: &str,
        token_prefix: &str,
        expires_at: Option<i64>,
    ) -> anyhow::Result<()> {
        let token_key = token_key.to_owned();
        let token_name = token_name.to_owned();
        let token_prefix = token_prefix.to_owned();
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO federation_mount_tokens \
                 (mount_id, token_key, token_name, token_prefix, expires_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT(mount_id) DO UPDATE SET \
                   token_key = excluded.token_key, token_name = excluded.token_name, \
                   token_prefix = excluded.token_prefix, expires_at = excluded.expires_at, \
                   updated_at = excluded.updated_at",
                params![
                    mount_id,
                    token_key,
                    token_name,
                    token_prefix,
                    expires_at,
                    unix_now()
                ],
            )?;
            Ok(())
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn federation_rename_mount_token(
        &self,
        mount_id: i64,
        user_id: i64,
        token_name: &str,
    ) -> anyhow::Result<bool> {
        let token_name = token_name.to_owned();
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE federation_mount_tokens SET token_name = ?1, updated_at = ?2 \
                 WHERE token_key = (\
                   SELECT mt.token_key FROM federation_mount_tokens mt \
                   JOIN federation_mounts m ON m.id = mt.mount_id \
                   WHERE mt.mount_id = ?3 AND m.user_id = ?4\
                 ) AND mount_id IN (SELECT id FROM federation_mounts WHERE user_id = ?4)",
                params![token_name, unix_now(), mount_id, user_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn federation_set_mount_mode(
        &self,
        id: i64,
        user_id: i64,
        mode: &str,
    ) -> anyhow::Result<bool> {
        let mode = mode.to_owned();
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let locked = (mode != "rw") as i64;
            let changed = transaction.execute(
                "UPDATE federation_mounts SET mode = ?1, read_only_locked = ?2 \
                 WHERE id = ?3 AND user_id = ?4",
                params![mode, locked, id, user_id],
            )?;
            if changed == 0 {
                return Ok(false);
            }
            transaction.execute(
                "UPDATE user_roots SET read_only = ?1 \
                 WHERE id = (SELECT root_id FROM federation_mounts WHERE id = ?2 AND user_id = ?3)",
                params![locked, id, user_id],
            )?;
            transaction.commit()?;
            Ok(true)
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn federation_create_mount(
        &self,
        user_id: i64,
        root_id: i64,
        base_url: &str,
        grant_id: i64,
        grant_label: &str,
        mode: &str,
        peer_version: &str,
        capabilities: &str,
        token_ciphertext: &str,
        owner_name: &str,
        avatar_version: i64,
        peer_instance_id: &str,
    ) -> anyhow::Result<i64> {
        self.federation_create_chained_mount(
            user_id,
            root_id,
            base_url,
            grant_id,
            grant_label,
            mode,
            peer_version,
            capabilities,
            token_ciphertext,
            owner_name,
            avatar_version,
            peer_instance_id,
            false,
            false,
            0,
            "[]",
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn federation_create_chained_mount(
        &self,
        user_id: i64,
        root_id: i64,
        base_url: &str,
        grant_id: i64,
        grant_label: &str,
        mode: &str,
        peer_version: &str,
        capabilities: &str,
        token_ciphertext: &str,
        owner_name: &str,
        avatar_version: i64,
        peer_instance_id: &str,
        allow_public_share: bool,
        allow_chain_grant: bool,
        chain_depth: i64,
        chain_path: &str,
    ) -> anyhow::Result<i64> {
        let base_url = base_url.to_owned();
        let grant_label = grant_label.to_owned();
        let mode = mode.to_owned();
        let peer_version = peer_version.to_owned();
        let capabilities = capabilities.to_owned();
        let token_ciphertext = token_ciphertext.to_owned();
        let owner_name = owner_name.to_owned();
        let peer_instance_id = peer_instance_id.to_owned();
        let chain_path = chain_path.to_owned();
        let allow_chain_share = allow_public_share || allow_chain_grant;
        let read_only_locked = (mode != "rw") as i64;
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO federation_mounts \
                 (user_id, root_id, base_url, grant_id, grant_label, mode, peer_version, \
                  capabilities, token_ciphertext, created_at, owner_name, avatar_version, \
                  peer_instance_id, allow_chain_share, chain_depth, chain_path, allow_public_share, allow_chain_grant, read_only_locked) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
                params![
                    user_id,
                    root_id,
                    base_url,
                    grant_id,
                    grant_label,
                    mode,
                    peer_version,
                    capabilities,
                    token_ciphertext,
                    unix_now(),
                    owner_name,
                    avatar_version,
                    peer_instance_id,
                    allow_chain_share as i64,
                    chain_depth,
                    chain_path,
                    allow_public_share as i64,
                    allow_chain_grant as i64,
                    read_only_locked
                ],
            )?;
            Ok(connection.last_insert_rowid())
        })
        .await
    }

    pub async fn federation_list_endpoints(
        &self,
        mount_id: i64,
    ) -> anyhow::Result<Vec<FederationMountEndpoint>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT id, mount_id, url, sort_order, state, last_ok_at, last_error, \
                        last_error_code \
                 FROM federation_mount_endpoints WHERE mount_id = ?1 ORDER BY sort_order, id",
            )?;
            let rows = statement.query_map(params![mount_id], |row| {
                Ok(FederationMountEndpoint {
                    id: row.get(0)?,
                    mount_id: row.get(1)?,
                    url: row.get(2)?,
                    sort_order: row.get(3)?,
                    state: row.get(4)?,
                    last_ok_at: row.get(5)?,
                    last_error: row.get(6)?,
                    last_error_code: row.get(7)?,
                })
            })?;
            rows.collect()
        })
        .await
    }

    pub async fn federation_list_endpoints_for_user(
        &self,
        user_id: i64,
    ) -> anyhow::Result<std::collections::HashMap<i64, Vec<FederationMountEndpoint>>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT e.id, e.mount_id, e.url, e.sort_order, e.state, e.last_ok_at, \
                        e.last_error, e.last_error_code \
                 FROM federation_mount_endpoints e \
                 JOIN federation_mounts m ON m.id = e.mount_id \
                 WHERE m.user_id = ?1 ORDER BY e.mount_id, e.sort_order, e.id",
            )?;
            let rows = statement.query_map(params![user_id], |row| {
                Ok(FederationMountEndpoint {
                    id: row.get(0)?,
                    mount_id: row.get(1)?,
                    url: row.get(2)?,
                    sort_order: row.get(3)?,
                    state: row.get(4)?,
                    last_ok_at: row.get(5)?,
                    last_error: row.get(6)?,
                    last_error_code: row.get(7)?,
                })
            })?;
            let mut endpoints: std::collections::HashMap<i64, Vec<FederationMountEndpoint>> =
                std::collections::HashMap::new();
            for row in rows {
                let endpoint = row?;
                endpoints
                    .entry(endpoint.mount_id)
                    .or_default()
                    .push(endpoint);
            }
            Ok(endpoints)
        })
        .await
    }

    /// Replace the ordered endpoint list while keeping health state for URLs
    /// that were already present.
    pub async fn federation_replace_endpoints(
        &self,
        mount_id: i64,
        urls: &[String],
    ) -> anyhow::Result<()> {
        let urls = urls.to_vec();
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let mut existing = std::collections::HashMap::new();
            {
                let mut statement = transaction.prepare(
                    "SELECT url, state, last_ok_at, last_error, last_error_code \
                     FROM federation_mount_endpoints WHERE mount_id = ?1",
                )?;
                let rows = statement.query_map(params![mount_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        (
                            row.get::<_, String>(1)?,
                            row.get::<_, Option<i64>>(2)?,
                            row.get::<_, Option<String>>(3)?,
                            row.get::<_, Option<String>>(4)?,
                        ),
                    ))
                })?;
                for row in rows {
                    let (url, state) = row?;
                    existing.insert(url, state);
                }
            }
            transaction.execute(
                "DELETE FROM federation_mount_endpoints WHERE mount_id = ?1",
                params![mount_id],
            )?;
            let now = unix_now();
            for (index, url) in urls.iter().enumerate() {
                let (state, last_ok_at, last_error, last_error_code) = existing
                    .get(url)
                    .cloned()
                    .unwrap_or_else(|| ("unknown".to_owned(), None, None, None));
                transaction.execute(
                    "INSERT INTO federation_mount_endpoints \
                     (mount_id, url, sort_order, state, last_ok_at, last_error, \
                      last_error_code, created_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        mount_id,
                        url,
                        index as i64,
                        state,
                        last_ok_at,
                        last_error,
                        last_error_code,
                        now
                    ],
                )?;
            }
            transaction.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn federation_update_endpoint_state(
        &self,
        mount_id: i64,
        url: &str,
        state: &str,
        last_ok: bool,
        error: Option<&str>,
        error_code: Option<&str>,
    ) -> anyhow::Result<()> {
        let url = url.to_owned();
        let state = state.to_owned();
        let error = error.map(str::to_owned);
        let error_code = error_code.map(str::to_owned);
        self.call(move |connection| {
            if last_ok {
                connection.execute(
                    "UPDATE federation_mount_endpoints \
                     SET state = ?1, last_ok_at = ?2, last_error = NULL, last_error_code = NULL \
                     WHERE mount_id = ?3 AND url = ?4",
                    params![state, unix_now(), mount_id, url],
                )?;
            } else {
                connection.execute(
                    "UPDATE federation_mount_endpoints \
                     SET state = ?1, last_error = ?2, last_error_code = ?3 \
                     WHERE mount_id = ?4 AND url = ?5",
                    params![state, error, error_code, mount_id, url],
                )?;
            }
            Ok(())
        })
        .await
    }

    pub async fn federation_set_mount_active_url(
        &self,
        id: i64,
        user_id: i64,
        url: &str,
    ) -> anyhow::Result<bool> {
        let url = url.to_owned();
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE federation_mounts SET base_url = ?1 WHERE id = ?2 AND user_id = ?3",
                params![url, id, user_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn federation_set_mount_peer_instance(
        &self,
        id: i64,
        instance_id: &str,
    ) -> anyhow::Result<()> {
        let instance_id = instance_id.to_owned();
        self.call(move |connection| {
            connection.execute(
                "UPDATE federation_mounts SET peer_instance_id = ?1 WHERE id = ?2",
                params![instance_id, id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn federation_find_mount_by_peer(
        &self,
        user_id: i64,
        peer_instance_id: &str,
        grant_id: i64,
    ) -> anyhow::Result<Option<FederationMount>> {
        let peer_instance_id = peer_instance_id.to_owned();
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT id, user_id, root_id, base_url, grant_id, grant_label, mode, \
                            peer_version, capabilities, token_ciphertext, created_at, \
                            last_ok_at, last_error, last_error_code, owner_name, avatar_version, \
                            peer_instance_id, allow_chain_share, chain_depth, chain_path, allow_public_share, allow_chain_grant, read_only_locked \
                     FROM federation_mounts \
                     WHERE user_id = ?1 AND peer_instance_id = ?2 AND grant_id = ?3 \
                     ORDER BY id LIMIT 1",
                    params![user_id, peer_instance_id, grant_id],
                    mount_from_row,
                )
                .optional()
        })
        .await
    }

    pub async fn federation_list_mounts(
        &self,
        user_id: i64,
    ) -> anyhow::Result<Vec<FederationMount>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT m.id, m.user_id, m.root_id, m.base_url, m.grant_id, m.grant_label, m.mode, \
                        m.peer_version, m.capabilities, m.token_ciphertext, m.created_at, \
                        m.last_ok_at, m.last_error, m.last_error_code, \
                        m.owner_name, m.avatar_version, m.peer_instance_id, \
                        m.allow_chain_share, m.chain_depth, m.chain_path, m.allow_public_share, m.allow_chain_grant, m.read_only_locked \
                 FROM federation_mounts m JOIN user_roots r ON r.id = m.root_id \
                 WHERE m.user_id = ?1 AND r.kind = 'remote' ORDER BY r.sort_order, m.id",
            )?;
            let rows = statement.query_map(params![user_id], mount_from_row)?;
            rows.collect()
        })
        .await
    }

    pub async fn federation_all_mounts(&self) -> anyhow::Result<Vec<FederationMount>> {
        self.call(|connection| {
            let mut statement = connection.prepare(
                "SELECT id, user_id, root_id, base_url, grant_id, grant_label, mode, \
                        peer_version, capabilities, token_ciphertext, created_at, \
                        last_ok_at, last_error, last_error_code, owner_name, avatar_version, \
                        peer_instance_id, allow_chain_share, chain_depth, chain_path, allow_public_share, allow_chain_grant, read_only_locked \
                 FROM federation_mounts ORDER BY id",
            )?;
            let rows = statement.query_map([], mount_from_row)?;
            rows.collect()
        })
        .await
    }

    pub async fn federation_mount_by_root(
        &self,
        root_id: i64,
        user_id: i64,
    ) -> anyhow::Result<Option<FederationMount>> {
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT id, user_id, root_id, base_url, grant_id, grant_label, mode, \
                            peer_version, capabilities, token_ciphertext, created_at, \
                            last_ok_at, last_error, last_error_code, owner_name, avatar_version, \
                            peer_instance_id, allow_chain_share, chain_depth, chain_path, allow_public_share, allow_chain_grant, read_only_locked \
                     FROM federation_mounts WHERE root_id = ?1 AND user_id = ?2",
                    params![root_id, user_id],
                    mount_from_row,
                )
                .optional()
        })
        .await
    }

    pub async fn federation_mount(
        &self,
        id: i64,
        user_id: i64,
    ) -> anyhow::Result<Option<FederationMount>> {
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT id, user_id, root_id, base_url, grant_id, grant_label, mode, \
                            peer_version, capabilities, token_ciphertext, created_at, \
                            last_ok_at, last_error, last_error_code, owner_name, avatar_version, \
                            peer_instance_id, allow_chain_share, chain_depth, chain_path, allow_public_share, allow_chain_grant, read_only_locked \
                     FROM federation_mounts WHERE id = ?1 AND user_id = ?2",
                    params![id, user_id],
                    mount_from_row,
                )
                .optional()
        })
        .await
    }

    pub async fn federation_mount_any(&self, id: i64) -> anyhow::Result<Option<FederationMount>> {
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT id, user_id, root_id, base_url, grant_id, grant_label, mode, \
                            peer_version, capabilities, token_ciphertext, created_at, \
                            last_ok_at, last_error, last_error_code, owner_name, avatar_version, \
                            peer_instance_id, allow_chain_share, chain_depth, chain_path, allow_public_share, allow_chain_grant, read_only_locked \
                     FROM federation_mounts WHERE id = ?1",
                    params![id],
                    mount_from_row,
                )
                .optional()
        })
        .await
    }

    /// Remove a mount and its virtual root.
    ///
    /// Public shares keep a reference to the root without `ON DELETE CASCADE`,
    /// so revoke and detach them first; otherwise the foreign key check aborts
    /// the delete. Returns the revoked share ids so callers can notify viewers.
    pub async fn federation_delete_mount(
        &self,
        id: i64,
        user_id: i64,
    ) -> anyhow::Result<Option<Vec<i64>>> {
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let root_id: Option<i64> = transaction
                .query_row(
                    "SELECT root_id FROM federation_mounts WHERE id = ?1 AND user_id = ?2",
                    params![id, user_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(root_id) = root_id else {
                return Ok(None);
            };
            let share_ids = {
                let mut statement = transaction.prepare(
                    "SELECT id FROM shares                      WHERE root_id = ?1 AND creator_id = ?2 AND revoked = 0",
                )?;
                let rows = statement
                    .query_map(params![root_id, user_id], |row| row.get::<_, i64>(0))?;
                rows.collect::<rusqlite::Result<Vec<i64>>>()?
            };
            transaction.execute(
                "UPDATE shares SET revoked = 1, root_id = NULL \
                 WHERE root_id = ?1 AND creator_id = ?2",
                params![root_id, user_id],
            )?;
            transaction.execute(
                "DELETE FROM user_roots WHERE id = ?1 AND user_id = ?2 AND kind = 'remote'",
                params![root_id, user_id],
            )?;
            transaction.commit()?;
            Ok(Some(share_ids))
        })
        .await
    }

    pub async fn federation_update_mount_token(
        &self,
        id: i64,
        user_id: i64,
        token_ciphertext: &str,
    ) -> anyhow::Result<bool> {
        let token_ciphertext = token_ciphertext.to_owned();
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE federation_mounts SET token_ciphertext = ?1, last_error = NULL \
                 WHERE id = ?2 AND user_id = ?3",
                params![token_ciphertext, id, user_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn federation_update_mount_peer_version(
        &self,
        user_id: i64,
        base_url: &str,
        peer_version: &str,
    ) -> anyhow::Result<()> {
        let base_url = base_url.to_owned();
        let peer_version = peer_version.to_owned();
        self.call(move |connection| {
            connection.execute(
                "UPDATE federation_mounts SET peer_version = ?1 \
                 WHERE user_id = ?2 AND base_url = ?3",
                params![peer_version, user_id, base_url],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn federation_update_mount_capabilities(
        &self,
        id: i64,
        user_id: i64,
        capabilities: &str,
    ) -> anyhow::Result<bool> {
        let capabilities = capabilities.to_owned();
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE federation_mounts SET capabilities = ?1 WHERE id = ?2 AND user_id = ?3",
                params![capabilities, id, user_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn federation_update_mount_state(
        &self,
        id: i64,
        ok: bool,
        error: Option<&str>,
        error_code: Option<&str>,
    ) -> anyhow::Result<()> {
        let error = error.map(str::to_owned);
        let error_code = error_code.map(str::to_owned);
        self.call(move |connection| {
            if ok {
                connection.execute(
                    "UPDATE federation_mounts SET last_ok_at = ?1, last_error = NULL, \
                     last_error_code = NULL WHERE id = ?2",
                    params![unix_now(), id],
                )?;
            } else {
                connection.execute(
                    "UPDATE federation_mounts SET last_error = ?1, last_error_code = ?2 \
                     WHERE id = ?3",
                    params![error, error_code, id],
                )?;
            }
            Ok(())
        })
        .await
    }

    pub async fn federation_count_mounts(&self, user_id: i64) -> anyhow::Result<i64> {
        self.call(move |connection| {
            connection.query_row(
                "SELECT COUNT(*) FROM federation_mounts WHERE user_id = ?1",
                params![user_id],
                |row| row.get(0),
            )
        })
        .await
    }
}

#[derive(Debug, Clone)]
pub struct FederationTokenActivity {
    pub op: String,
    pub path: Option<String>,
    pub status: i64,
    pub bytes: i64,
    pub ip: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct FederationSearchHit {
    pub name: String,
    pub real_path: String,
    pub is_dir: bool,
    pub size: i64,
    pub mtime: i64,
}

impl Db {
    pub async fn federation_search(
        &self,
        base: &str,
        query: &str,
        limit: usize,
        offset: usize,
    ) -> anyhow::Result<Vec<FederationSearchHit>> {
        let base = base.trim_end_matches('/').to_owned();
        let escaped = query
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pattern = format!("%{escaped}%");
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT name, real_path, is_dir, size, mtime FROM index_entries \
                 WHERE name LIKE ?1 ESCAPE '\\' \
                   AND (real_path = ?2 OR real_path LIKE ?2 || '/%') \
                 ORDER BY name COLLATE NOCASE LIMIT ?3 OFFSET ?4",
            )?;
            let rows = statement.query_map(
                params![pattern, base, limit as i64, offset as i64],
                |row| {
                    Ok(FederationSearchHit {
                        name: row.get(0)?,
                        real_path: row.get(1)?,
                        is_dir: row.get::<_, i64>(2)? != 0,
                        size: row.get(3)?,
                        mtime: row.get(4)?,
                    })
                },
            )?;
            rows.collect()
        })
        .await
    }
}

/// Downgrade grants and public shares derived from a remote root. Returns the
/// grants that actually changed mode so their consumers can be notified.
fn downgrade_root_downstream(
    transaction: &rusqlite::Transaction<'_>,
    user_id: i64,
    root_id: i64,
) -> rusqlite::Result<(Vec<i64>, Vec<i64>)> {
    let grant_ids = {
        let mut statement = transaction.prepare(
            "SELECT id FROM federation_grants \
             WHERE user_id = ?1 AND root_id = ?2 AND revoked = 0 AND mode = 'rw'",
        )?;
        let rows = statement.query_map(params![user_id, root_id], |row| row.get::<_, i64>(0))?;
        rows.collect::<rusqlite::Result<Vec<i64>>>()?
    };
    let share_ids = {
        let mut statement = transaction.prepare(
            "SELECT id FROM shares \
             WHERE creator_id = ?1 AND root_id = ?2 AND revoked = 0 AND read_only = 0",
        )?;
        let rows = statement.query_map(params![user_id, root_id], |row| row.get::<_, i64>(0))?;
        rows.collect::<rusqlite::Result<Vec<i64>>>()?
    };
    transaction.execute(
        "UPDATE federation_grants SET mode = 'ro' \
         WHERE user_id = ?1 AND root_id = ?2 AND revoked = 0 AND mode = 'rw'",
        params![user_id, root_id],
    )?;
    transaction.execute(
        "UPDATE shares SET read_only = 1 \
         WHERE creator_id = ?1 AND root_id = ?2 AND revoked = 0 AND read_only = 0",
        params![user_id, root_id],
    )?;
    Ok((grant_ids, share_ids))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn grants_and_tokens_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("federation.db"), 2).unwrap();
        db.call(|connection| {
            connection.execute(
                "INSERT INTO users (username, password_hash, role, home_dir, created_at, updated_at) \
                 VALUES ('u', 'x', 'admin', '/tmp', 0, 0)",
                [],
            )?;
            connection.execute(
                "INSERT INTO user_roots \
                 (user_id, real_path, alias, read_only, sort_order, created_at, kind) \
                 VALUES (1, '/tmp', 'root', 0, 0, 0, 'local')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();

        let grant = db
            .federation_create_grant(1, 1, "/tmp", "Test", "rw")
            .await
            .unwrap();
        let token = db
            .federation_create_token(1, "t", "hash", "fhfed_abc", None, &[grant])
            .await
            .unwrap();
        let found = db
            .federation_find_token("hash")
            .await
            .unwrap()
            .expect("token exists");
        assert_eq!(found.id, token);
        assert_eq!(found.user_id, 1);
        let grants = db.federation_token_grants(token).await.unwrap();
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].id, grant);
        assert_eq!(grants[0].mode, "rw");

        assert!(db.federation_revoke_grant(grant, 1).await.unwrap());
        assert!(db.federation_token_grants(token).await.unwrap().is_empty());
        assert!(
            db.federation_token_grant_ids(token)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(db.federation_revoke_token(token, 1).await.unwrap());
        assert!(
            db.federation_find_token("hash")
                .await
                .unwrap()
                .unwrap()
                .revoked
        );
    }
}

#[derive(Debug, Clone)]
pub struct FederationActivity {
    pub op: String,
    pub path: Option<String>,
    pub status: i64,
    pub bytes: i64,
    pub created_at: i64,
}

impl Db {
    pub async fn federation_activity(
        &self,
        user_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<FederationActivity>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT op, path, status, bytes, created_at FROM federation_op_log \
                 WHERE user_id = ?1 ORDER BY id DESC LIMIT ?2",
            )?;
            let rows = statement.query_map(params![user_id, limit as i64], |row| {
                Ok(FederationActivity {
                    op: row.get(0)?,
                    path: row.get(1)?,
                    status: row.get(2)?,
                    bytes: row.get(3)?,
                    created_at: row.get(4)?,
                })
            })?;
            rows.collect()
        })
        .await
    }
}

impl Db {
    pub async fn federation_grant_revoked(&self, id: i64, user_id: i64) -> anyhow::Result<bool> {
        self.call(move |connection| {
            let revoked = connection
                .query_row(
                    "SELECT revoked FROM federation_grants WHERE id = ?1 AND user_id = ?2",
                    params![id, user_id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            Ok(revoked == Some(1))
        })
        .await
    }

    pub async fn federation_update_mount_error_code(
        &self,
        id: i64,
        code: Option<&str>,
    ) -> anyhow::Result<()> {
        let code = code.map(str::to_owned);
        self.call(move |connection| {
            connection.execute(
                "UPDATE federation_mounts SET last_error_code = ?1 WHERE id = ?2",
                params![code, id],
            )?;
            Ok(())
        })
        .await
    }

    /// Apply the upstream grant mode. Read-only is a latch: an upstream
    /// read-only mode forces the mount read-only and sets `read_only_locked`,
    /// while an upstream read-write mode never clears it. Only an explicit
    /// user switch to read-write clears the latch.
    ///
    /// When the effective mode drops to read-only, every local grant and
    /// public share derived from this root is downgraded in the same
    /// transaction. The returned grant ids must be published to downstream
    /// peers so their mounts follow.
    pub async fn federation_apply_upstream_mode(
        &self,
        id: i64,
        user_id: i64,
        upstream_mode: &str,
    ) -> anyhow::Result<Option<MountModeChange>> {
        let upstream_mode = upstream_mode.to_owned();
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let current: Option<(i64, String, i64, i64)> = transaction
                .query_row(
                    "SELECT m.root_id, m.mode, m.read_only_locked, r.read_only \
                     FROM federation_mounts m JOIN user_roots r ON r.id = m.root_id \
                     WHERE m.id = ?1 AND m.user_id = ?2",
                    params![id, user_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?;
            let Some((root_id, mode, locked, read_only)) = current else {
                return Ok(None);
            };
            // Read-only is sticky: an upstream read-only mode latches the mount,
            // but an upstream read-write mode never clears the latch. Only the
            // user's explicit mode switch does that.
            let previous_locked = locked;
            let locked = if upstream_mode == "ro" { 1 } else { locked };
            let effective = if upstream_mode == "rw" && locked == 0 {
                "rw"
            } else {
                "ro"
            };
            let desired_read_only = (effective != "rw") as i64;
            if effective == mode && desired_read_only == read_only && locked == previous_locked {
                return Ok(Some(MountModeChange::default()));
            }
            transaction.execute(
                "UPDATE federation_mounts SET mode = ?1, read_only_locked = ?2 \
                 WHERE id = ?3 AND user_id = ?4",
                params![effective, locked, id, user_id],
            )?;
            transaction.execute(
                "UPDATE user_roots SET read_only = ?1 WHERE id = ?2 AND user_id = ?3",
                params![desired_read_only, root_id, user_id],
            )?;
            let (downgraded_grants, downgraded_shares) = if effective == "ro" {
                downgrade_root_downstream(&transaction, user_id, root_id)?
            } else {
                (Vec::new(), Vec::new())
            };
            transaction.commit()?;
            Ok(Some(MountModeChange {
                mode_changed: effective != mode,
                downgraded_grants,
                downgraded_shares,
            }))
        })
        .await
    }

    /// Revoke active grants under a remote root only. Used when the upstream
    /// disables further grant/remote sharing but still allows public shares.
    pub async fn federation_revoke_root_grants(
        &self,
        user_id: i64,
        root_id: i64,
    ) -> anyhow::Result<Vec<i64>> {
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let grants = {
                let mut statement = transaction.prepare(
                    "SELECT id FROM federation_grants \
                     WHERE user_id = ?1 AND root_id = ?2 AND revoked = 0",
                )?;
                let rows =
                    statement.query_map(params![user_id, root_id], |row| row.get::<_, i64>(0))?;
                rows.collect::<rusqlite::Result<Vec<i64>>>()?
            };
            transaction.execute(
                "UPDATE federation_grants SET revoked = 1 \
                 WHERE user_id = ?1 AND root_id = ?2 AND revoked = 0",
                params![user_id, root_id],
            )?;
            transaction.commit()?;
            Ok(grants)
        })
        .await
    }

    /// Revoke active public shares under a remote root only. Used when the
    /// upstream disables public sharing but still allows further grants.
    pub async fn federation_revoke_root_shares(
        &self,
        user_id: i64,
        root_id: i64,
    ) -> anyhow::Result<Vec<i64>> {
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let shares = {
                let mut statement = transaction.prepare(
                    "SELECT id FROM shares \
                     WHERE creator_id = ?1 AND root_id = ?2 AND revoked = 0",
                )?;
                let rows =
                    statement.query_map(params![user_id, root_id], |row| row.get::<_, i64>(0))?;
                rows.collect::<rusqlite::Result<Vec<i64>>>()?
            };
            transaction.execute(
                "UPDATE shares SET revoked = 1 \
                 WHERE creator_id = ?1 AND root_id = ?2 AND revoked = 0",
                params![user_id, root_id],
            )?;
            transaction.commit()?;
            Ok(shares)
        })
        .await
    }

    /// Downgrade every active grant and public share under a remote root.
    /// Used when the local mount is switched to read-only by the user.
    pub async fn federation_downgrade_root(
        &self,
        user_id: i64,
        root_id: i64,
    ) -> anyhow::Result<MountModeChange> {
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            let (downgraded_grants, downgraded_shares) =
                downgrade_root_downstream(&transaction, user_id, root_id)?;
            transaction.commit()?;
            Ok(MountModeChange {
                mode_changed: true,
                downgraded_grants,
                downgraded_shares,
            })
        })
        .await
    }

    pub async fn federation_update_mount_owner(
        &self,
        id: i64,
        owner_name: &str,
        avatar_version: i64,
    ) -> anyhow::Result<()> {
        let owner_name = owner_name.to_owned();
        self.call(move |connection| {
            connection.execute(
                "UPDATE federation_mounts SET owner_name = ?1, avatar_version = ?2 WHERE id = ?3",
                params![owner_name, avatar_version, id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn federation_update_mount_alias(
        &self,
        id: i64,
        user_id: i64,
        alias: &str,
    ) -> anyhow::Result<bool> {
        let alias = alias.to_owned();
        self.call(move |connection| {
            let changed = connection.execute(
                "UPDATE user_roots SET alias = ?1 \
                 WHERE id = (SELECT root_id FROM federation_mounts WHERE id = ?2 AND user_id = ?3) \
                 AND user_id = ?3",
                params![alias, id, user_id],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn federation_prune_op_log(
        &self,
        retention_days: u64,
        max_rows: u64,
    ) -> anyhow::Result<usize> {
        self.call(move |connection| {
            let cutoff = unix_now().saturating_sub((retention_days as i64).saturating_mul(86_400));
            let removed = connection.execute(
                "DELETE FROM federation_op_log WHERE id IN (\
                   SELECT id FROM federation_op_log WHERE created_at < ?1 LIMIT ?2)",
                params![cutoff, max_rows as i64],
            )?;
            Ok(removed)
        })
        .await
    }
}

impl Db {
    pub async fn federation_update_token_grants(
        &self,
        id: i64,
        user_id: i64,
        grant_ids: &[i64],
    ) -> anyhow::Result<bool> {
        let grant_ids = grant_ids.to_vec();
        self.call(move |connection| {
            let owned: Option<i64> = connection
                .query_row(
                    "SELECT id FROM federation_tokens \
                     WHERE id = ?1 AND user_id = ?2 AND revoked = 0",
                    params![id, user_id],
                    |row| row.get(0),
                )
                .optional()?;
            if owned.is_none() {
                return Ok(false);
            }
            let transaction = connection.transaction()?;
            transaction.execute(
                "DELETE FROM federation_token_grants WHERE token_id = ?1",
                params![id],
            )?;
            for grant_id in grant_ids {
                let valid: Option<i64> = transaction
                    .query_row(
                        "SELECT id FROM federation_grants \
                         WHERE id = ?1 AND user_id = ?2 AND revoked = 0",
                        params![grant_id, user_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if valid.is_some() {
                    transaction.execute(
                        "INSERT OR IGNORE INTO federation_token_grants (token_id, grant_id) \
                         VALUES (?1, ?2)",
                        params![id, grant_id],
                    )?;
                }
            }
            transaction.commit()?;
            Ok(true)
        })
        .await
    }
}
