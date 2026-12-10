//! Users, sessions, API tokens, settings, audit and preference queries.

use super::*;

impl Db {
    pub async fn count_users(&self) -> anyhow::Result<i64> {
        self.call(|connection| {
            connection.query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))
        })
        .await
    }

    pub async fn count_active_admins(&self) -> anyhow::Result<i64> {
        self.call(|connection| {
            connection.query_row(
                "SELECT COUNT(*) FROM users WHERE role = 'admin' AND disabled = 0 AND deleted_at IS NULL",
                [],
                |row| row.get(0),
            )
        })
        .await
    }

    pub async fn find_user_by_username(&self, username: &str) -> anyhow::Result<Option<User>> {
        let username = username.to_owned();
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT * FROM users WHERE username = ?1 AND deleted_at IS NULL",
                    params![username],
                    User::from_row,
                )
                .optional()
        })
        .await
    }

    pub async fn find_user_by_id(&self, id: i64) -> anyhow::Result<Option<User>> {
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT * FROM users WHERE id = ?1 AND deleted_at IS NULL",
                    params![id],
                    User::from_row,
                )
                .optional()
        })
        .await
    }

    pub async fn list_users(&self) -> anyhow::Result<Vec<User>> {
        self.call(|connection| {
            let mut statement = connection.prepare(
                "SELECT * FROM users WHERE deleted_at IS NULL ORDER BY role = 'admin' DESC, username COLLATE NOCASE",
            )?;
            let rows = statement.query_map([], User::from_row)?;
            rows.collect()
        })
        .await
    }

    pub async fn insert_user(
        &self,
        username: &str,
        password_hash: &str,
        role: &str,
        home_dir: &str,
        quota_bytes: Option<i64>,
    ) -> anyhow::Result<i64> {
        let username = username.to_owned();
        let password_hash = password_hash.to_owned();
        let role = role.to_owned();
        let home_dir = home_dir.to_owned();
        self.call(move |connection| {
            let now = unix_now();
            connection.execute(
                "INSERT INTO users \
                 (username, password_hash, role, home_dir, quota_bytes, disabled, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?6)",
                params![username, password_hash, role, home_dir, quota_bytes, now],
            )?;
            Ok(connection.last_insert_rowid())
        })
        .await
    }

    pub async fn update_user(
        &self,
        id: i64,
        role: Option<&str>,
        quota_bytes: Option<Option<i64>>,
        disabled: Option<bool>,
    ) -> anyhow::Result<bool> {
        let role = role.map(str::to_owned);
        self.call(move |connection| {
            let now = unix_now();
            let current = connection
                .query_row("SELECT role, quota_bytes, disabled FROM users WHERE id = ?1 AND deleted_at IS NULL", params![id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, i64>(2)? != 0,
                    ))
                })
                .optional()?;

            let Some((current_role, current_quota, current_disabled)) = current else {
                return Ok(false);
            };

            connection.execute(
                "UPDATE users SET role = ?1, quota_bytes = ?2, disabled = ?3, updated_at = ?4 WHERE id = ?5",
                params![
                    role.unwrap_or(current_role),
                    quota_bytes.unwrap_or(current_quota),
                    disabled.unwrap_or(current_disabled) as i64,
                    now,
                    id
                ],
            )?;
            Ok(true)
        })
        .await
    }

    pub async fn update_user_password(
        &self,
        id: i64,
        password_hash: &str,
        must_change_password: bool,
        password_changed_at: Option<i64>,
    ) -> anyhow::Result<bool> {
        let password_hash = password_hash.to_owned();
        self.call(move |connection| {
            let now = unix_now();
            let changed = connection.execute(
                "UPDATE users SET password_hash = ?1, must_change_password = ?2, \
                 password_changed_at = ?3, updated_at = ?4 \
                 WHERE id = ?5 AND deleted_at IS NULL",
                params![
                    password_hash,
                    must_change_password as i64,
                    password_changed_at,
                    now,
                    id
                ],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn set_user_must_change_password(
        &self,
        id: i64,
        required: bool,
    ) -> anyhow::Result<()> {
        self.call(move |connection| {
            connection.execute(
                "UPDATE users SET must_change_password = ?1, updated_at = ?2 \
                 WHERE id = ?3 AND deleted_at IS NULL",
                params![required as i64, unix_now(), id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn delete_user_sessions(&self, user_id: i64) -> anyhow::Result<usize> {
        self.call(move |connection| {
            let removed =
                connection.execute("DELETE FROM sessions WHERE user_id = ?1", params![user_id])?;
            Ok(removed)
        })
        .await
    }

    pub async fn delete_user_sessions_except(
        &self,
        user_id: i64,
        keep_token_hash: Option<&str>,
    ) -> anyhow::Result<usize> {
        let keep_token_hash = keep_token_hash.map(str::to_owned);
        self.call(move |connection| {
            let removed = if let Some(keep) = keep_token_hash {
                connection.execute(
                    "DELETE FROM sessions WHERE user_id = ?1 AND token_hash != ?2",
                    params![user_id, keep],
                )?
            } else {
                connection.execute("DELETE FROM sessions WHERE user_id = ?1", params![user_id])?
            };
            Ok(removed)
        })
        .await
    }

    pub async fn delete_user_tokens(&self, user_id: i64) -> anyhow::Result<usize> {
        self.call(move |connection| {
            let removed = connection.execute(
                "DELETE FROM api_tokens WHERE user_id = ?1",
                params![user_id],
            )?;
            Ok(removed)
        })
        .await
    }

    pub async fn update_user_features(
        &self,
        id: i64,
        terminal: Option<bool>,
        zip: Option<bool>,
        unzip: Option<bool>,
        federation_mount: Option<bool>,
        federation_share: Option<bool>,
    ) -> anyhow::Result<bool> {
        self.call(move |connection| {
            let now = unix_now();
            let changed = connection.execute(
                "UPDATE users SET \
                 feature_terminal = COALESCE(?1, feature_terminal), \
                 feature_zip = COALESCE(?2, feature_zip), \
                 feature_unzip = COALESCE(?3, feature_unzip), \
                 feature_federation_mount = COALESCE(?4, feature_federation_mount), \
                 feature_federation_share = COALESCE(?5, feature_federation_share), \
                 updated_at = ?6 \
                 WHERE id = ?7 AND deleted_at IS NULL",
                params![
                    terminal.map(i64::from),
                    zip.map(i64::from),
                    unzip.map(i64::from),
                    federation_mount.map(i64::from),
                    federation_share.map(i64::from),
                    now,
                    id
                ],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub async fn soft_delete_user(&self, id: i64) -> anyhow::Result<bool> {
        self.call(move |connection| {
            let now = unix_now();
            let transaction = connection.transaction()?;
            let changed = transaction.execute(
                "UPDATE users SET deleted_at = ?1, disabled = 1, updated_at = ?1 \
                 WHERE id = ?2 AND deleted_at IS NULL",
                params![now, id],
            )?;
            if changed == 0 {
                transaction.commit()?;
                return Ok(false);
            }
            transaction.execute("DELETE FROM sessions WHERE user_id = ?1", params![id])?;
            transaction.execute("DELETE FROM api_tokens WHERE user_id = ?1", params![id])?;
            transaction.execute(
                "DELETE FROM upload_sessions WHERE user_id = ?1",
                params![id],
            )?;
            transaction.execute(
                "UPDATE shares SET revoked = 1 WHERE creator_id = ?1",
                params![id],
            )?;
            transaction.commit()?;
            Ok(true)
        })
        .await
    }

    pub async fn custom_css(&self) -> anyhow::Result<Option<(String, i64)>> {
        self.call(|connection| {
            connection
                .query_row(
                    "SELECT content, version FROM custom_css WHERE id = 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
        })
        .await
    }

    pub async fn set_custom_css(&self, content: &str) -> anyhow::Result<i64> {
        let content = content.to_owned();
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO custom_css (id, content, version, updated_at) \
                 VALUES (1, ?1, 1, ?2) \
                 ON CONFLICT(id) DO UPDATE SET content = excluded.content, \
                   version = custom_css.version + 1, updated_at = excluded.updated_at",
                params![content, unix_now()],
            )?;
            connection.query_row("SELECT version FROM custom_css WHERE id = 1", [], |row| {
                row.get(0)
            })
        })
        .await
    }

    pub async fn clear_custom_css(&self) -> anyhow::Result<i64> {
        self.set_custom_css("").await
    }

    pub async fn insert_session(
        &self,
        token_hash: &str,
        csrf_token: &str,
        user_id: i64,
        expires_at: i64,
        ip: Option<&str>,
        user_agent: Option<&str>,
    ) -> anyhow::Result<()> {
        let token_hash = token_hash.to_owned();
        let csrf_token = csrf_token.to_owned();
        let ip = ip.map(str::to_owned);
        let user_agent = user_agent.map(str::to_owned);
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO sessions \
                 (token_hash, csrf_token, user_id, created_at, expires_at, ip, user_agent) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    token_hash,
                    csrf_token,
                    user_id,
                    unix_now(),
                    expires_at,
                    ip,
                    user_agent
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn find_session(&self, token_hash: &str) -> anyhow::Result<Option<SessionUser>> {
        let token_hash = token_hash.to_owned();
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT u.*, s.csrf_token AS session_csrf, s.expires_at AS session_expires, \
                     s.last_seen_at AS session_last_seen \
                     FROM sessions s JOIN users u ON u.id = s.user_id \
                     WHERE s.token_hash = ?1 AND u.deleted_at IS NULL",
                    params![token_hash],
                    |row| {
                        Ok(SessionUser {
                            user: User::from_row(row)?,
                            csrf_token: row.get("session_csrf")?,
                            expires_at: row.get("session_expires")?,
                            last_seen_at: row.get("session_last_seen")?,
                        })
                    },
                )
                .optional()
        })
        .await
    }

    pub async fn delete_session(&self, token_hash: &str) -> anyhow::Result<()> {
        let token_hash = token_hash.to_owned();
        self.call(move |connection| {
            connection.execute(
                "DELETE FROM sessions WHERE token_hash = ?1",
                params![token_hash],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn insert_token(
        &self,
        user_id: i64,
        name: &str,
        token_hash: &str,
        prefix: &str,
        scope: &str,
        expires_at: Option<i64>,
    ) -> anyhow::Result<i64> {
        let name = name.to_owned();
        let token_hash = token_hash.to_owned();
        let prefix = prefix.to_owned();
        let scope = scope.to_owned();
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO api_tokens \
                 (user_id, name, token_hash, prefix, scope, last_used_at, expires_at, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7)",
                params![
                    user_id,
                    name,
                    token_hash,
                    prefix,
                    scope,
                    expires_at,
                    unix_now()
                ],
            )?;
            Ok(connection.last_insert_rowid())
        })
        .await
    }

    pub async fn list_tokens(&self, user_id: i64) -> anyhow::Result<Vec<ApiToken>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT id, name, prefix, scope, last_used_at, expires_at, created_at \
                 FROM api_tokens WHERE user_id = ?1 ORDER BY created_at DESC",
            )?;
            let rows = statement.query_map(params![user_id], |row| {
                Ok(ApiToken {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    prefix: row.get(2)?,
                    scope: row.get(3)?,
                    last_used_at: row.get(4)?,
                    expires_at: row.get(5)?,
                    created_at: row.get(6)?,
                })
            })?;
            rows.collect()
        })
        .await
    }

    pub async fn find_token(&self, token_hash: &str) -> anyhow::Result<Option<TokenUser>> {
        let token_hash = token_hash.to_owned();
        self.call(move |connection| {
            connection
                .query_row(
                    "SELECT t.id AS token_id, t.scope AS token_scope, \
                            t.expires_at AS token_expires, t.last_used_at AS token_last_used, u.* \
                     FROM api_tokens t JOIN users u ON u.id = t.user_id \
                     WHERE t.token_hash = ?1 AND u.deleted_at IS NULL",
                    params![token_hash],
                    |row| {
                        Ok(TokenUser {
                            token_id: row.get("token_id")?,
                            user: User::from_row(row)?,
                            scope: row.get("token_scope")?,
                            expires_at: row.get("token_expires")?,
                            last_used_at: row.get("token_last_used")?,
                        })
                    },
                )
                .optional()
        })
        .await
    }

    pub async fn touch_token(&self, token_id: i64) -> anyhow::Result<()> {
        self.call(move |connection| {
            connection.execute(
                "UPDATE api_tokens SET last_used_at = ?1 WHERE id = ?2",
                params![unix_now(), token_id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn delete_token(&self, id: i64, user_id: i64) -> anyhow::Result<bool> {
        self.call(move |connection| {
            let deleted = connection.execute(
                "DELETE FROM api_tokens WHERE id = ?1 AND user_id = ?2",
                params![id, user_id],
            )?;
            Ok(deleted > 0)
        })
        .await
    }

    pub async fn settings_overrides(&self) -> anyhow::Result<Vec<(String, String)>> {
        self.call(|connection| {
            let mut statement =
                connection.prepare("SELECT key, value FROM settings ORDER BY key")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect()
        })
        .await
    }

    pub async fn upsert_setting(&self, key: &str, value: &str) -> anyhow::Result<()> {
        let key = key.to_owned();
        let value = value.to_owned();
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![key, value, unix_now()],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn upsert_settings_batch(&self, values: Vec<(String, String)>) -> anyhow::Result<()> {
        if values.is_empty() {
            return Ok(());
        }
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            for (key, value) in &values {
                transaction.execute(
                    "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                    params![key, value, unix_now()],
                )?;
            }
            transaction.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn delete_setting(&self, key: &str) -> anyhow::Result<bool> {
        let key = key.to_owned();
        self.call(move |connection| {
            let deleted =
                connection.execute("DELETE FROM settings WHERE key = ?1", params![key])?;
            Ok(deleted > 0)
        })
        .await
    }

    pub async fn touch_last_login(&self, user_id: i64) -> anyhow::Result<()> {
        self.call(move |connection| {
            connection.execute(
                "UPDATE users SET last_login_at = ?1 WHERE id = ?2",
                params![unix_now(), user_id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn audit(
        &self,
        user_id: Option<i64>,
        action: &str,
        path: Option<&str>,
        detail: Option<&str>,
        ip: Option<&str>,
    ) -> anyhow::Result<()> {
        self.audit_batch(vec![AuditRecord {
            user_id,
            action: action.to_owned(),
            path: path.map(str::to_owned),
            detail: detail.map(str::to_owned),
            ip: ip.map(str::to_owned),
        }])
        .await
    }

    pub async fn audit_batch(&self, records: Vec<AuditRecord>) -> anyhow::Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let now = unix_now();
        self.call(move |connection| {
            let transaction = connection.transaction()?;
            {
                let mut statement = transaction.prepare(
                    "INSERT INTO audit_logs (user_id, action, path, detail, ip, created_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?;
                for record in &records {
                    statement.execute(params![
                        record.user_id,
                        record.action,
                        record.path,
                        record.detail,
                        record.ip,
                        now
                    ])?;
                }
            }
            transaction.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn list_audit(
        &self,
        limit: i64,
        before_id: Option<i64>,
    ) -> anyhow::Result<Vec<AuditEntry>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT a.id, u.username, a.action, a.path, a.detail, a.ip, a.created_at \
                 FROM audit_logs a LEFT JOIN users u ON u.id = a.user_id \
                 WHERE (?1 IS NULL OR a.id < ?1) \
                 ORDER BY a.id DESC LIMIT ?2",
            )?;
            let rows = statement.query_map(params![before_id, limit], |row| {
                Ok(AuditEntry {
                    id: row.get(0)?,
                    username: row.get(1)?,
                    action: row.get(2)?,
                    path: row.get(3)?,
                    detail: row.get(4)?,
                    ip: row.get(5)?,
                    created_at: row.get(6)?,
                })
            })?;
            rows.collect()
        })
        .await
    }

    pub async fn prune_audit(&self, retention_days: u64, max_rows: u64) -> anyhow::Result<usize> {
        let _ = self.federation_prune_op_log(retention_days, max_rows).await;
        self.call(move |connection| {
            let mut removed = 0;
            if retention_days > 0 {
                let cutoff = unix_now() - (retention_days.min(36_500) as i64) * 86_400;
                removed += connection.execute(
                    "DELETE FROM audit_logs WHERE created_at < ?1",
                    params![cutoff],
                )?;
            }
            if max_rows > 0 {
                removed += connection.execute(
                    "DELETE FROM audit_logs WHERE id NOT IN \
                       (SELECT id FROM audit_logs ORDER BY id DESC LIMIT ?1)",
                    params![max_rows.min(i64::MAX as u64) as i64],
                )?;
            }
            Ok(removed)
        })
        .await
    }

    pub async fn get_user_preferences(&self, user_id: i64) -> anyhow::Result<UserPreferences> {
        self.call(move |connection| {
            let preferences = connection
                .query_row(
                    "SELECT theme, language, show_hidden, show_thumbnails, upload_conflict, terminal_enabled, editor_enabled, \
                     custom_css_root_id, custom_css_path, custom_css_version, remote_mount_enabled, \
                     avatar_path, avatar_version \
                     FROM user_preferences WHERE user_id = ?1",
                    params![user_id],
                    |row| {
                        Ok(UserPreferences {
                            theme: row.get(0)?,
                            language: row.get(1)?,
                            show_hidden: row.get::<_, i64>(2)? != 0,
                            show_thumbnails: row.get::<_, i64>(3)? != 0,
                            upload_conflict: row.get(4)?,
                            terminal_enabled: row.get::<_, i64>(5)? != 0,
                            editor_enabled: row.get::<_, i64>(6)? != 0,
                            custom_css_root_id: row.get(7)?,
                            custom_css_path: row.get(8)?,
                            custom_css_version: row.get(9)?,
                            remote_mount_enabled: row.get::<_, i64>(10)? != 0,
                            avatar_path: row.get(11)?,
                            avatar_version: row.get(12)?,
                        })
                    },
                )
                .optional()?;
            Ok(preferences.unwrap_or_else(|| UserPreferences {
                theme: "light".to_owned(),
                language: "en".to_owned(),
                show_hidden: true,
                show_thumbnails: true,
                upload_conflict: "rename".to_owned(),
                terminal_enabled: true,
                editor_enabled: true,
                custom_css_root_id: None,
                custom_css_path: None,
                custom_css_version: 0,
                remote_mount_enabled: true,
                avatar_path: None,
                avatar_version: 0,
            }))
        })
        .await
    }

    pub async fn avatar_versions(&self) -> anyhow::Result<HashMap<i64, i64>> {
        self.call(|connection| {
            let mut statement =
                connection.prepare("SELECT user_id, avatar_version FROM user_preferences")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let mut versions = HashMap::new();
            for row in rows {
                let (user_id, version) = row?;
                versions.insert(user_id, version);
            }
            Ok(versions)
        })
        .await
    }

    pub async fn save_user_preferences(
        &self,
        user_id: i64,
        preferences: &UserPreferences,
    ) -> anyhow::Result<()> {
        let preferences = preferences.clone();
        self.call(move |connection| {
            connection.execute(
                "INSERT INTO user_preferences \
                 (user_id, theme, language, show_hidden, show_thumbnails, upload_conflict, terminal_enabled, editor_enabled, \
                  custom_css_root_id, custom_css_path, custom_css_version, remote_mount_enabled, \
                  avatar_path, avatar_version, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15) \
                 ON CONFLICT(user_id) DO UPDATE SET \
                   theme = excluded.theme, language = excluded.language, \
                   show_hidden = excluded.show_hidden, show_thumbnails = excluded.show_thumbnails, \
                   upload_conflict = excluded.upload_conflict, terminal_enabled = excluded.terminal_enabled, \
                   editor_enabled = excluded.editor_enabled, custom_css_root_id = excluded.custom_css_root_id, \
                   custom_css_path = excluded.custom_css_path, custom_css_version = excluded.custom_css_version, \
                   remote_mount_enabled = excluded.remote_mount_enabled, \
                   avatar_path = excluded.avatar_path, avatar_version = excluded.avatar_version, \
                   updated_at = excluded.updated_at",
                params![
                    user_id,
                    preferences.theme,
                    preferences.language,
                    preferences.show_hidden as i64,
                    preferences.show_thumbnails as i64,
                    preferences.upload_conflict,
                    preferences.terminal_enabled as i64,
                    preferences.editor_enabled as i64,
                    preferences.custom_css_root_id,
                    preferences.custom_css_path,
                    preferences.custom_css_version,
                    preferences.remote_mount_enabled as i64,
                    preferences.avatar_path,
                    preferences.avatar_version,
                    unix_now(),
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn touch_session(&self, token_hash: &str) -> anyhow::Result<()> {
        let token_hash = token_hash.to_owned();
        self.call(move |connection| {
            connection.execute(
                "UPDATE sessions SET last_seen_at = ?1 WHERE token_hash = ?2",
                params![unix_now(), token_hash],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn online_user_ids(&self, since: i64, now: i64) -> anyhow::Result<Vec<i64>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT DISTINCT user_id FROM sessions \
                 WHERE expires_at > ?1 AND COALESCE(last_seen_at, 0) >= ?2",
            )?;
            let rows = statement.query_map(params![now, since], |row| row.get(0))?;
            rows.collect()
        })
        .await
    }

    pub async fn prune_expired_sessions(&self, now: i64) -> anyhow::Result<usize> {
        self.call(move |connection| {
            let removed =
                connection.execute("DELETE FROM sessions WHERE expires_at < ?1", params![now])?;
            Ok(removed)
        })
        .await
    }
}
