use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth;
use crate::authz;
use crate::db::unix_now;
use crate::error::AppError;
use crate::federation::mounts::client_for_root;
use crate::state::AppState;

fn require_share(state: &Arc<AppState>, user: &crate::db::User) -> Result<(), AppError> {
    if !state.settings().settings.federation.enabled_inbound || !user.feature_federation_share {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

fn validate_label(label: &str) -> Result<(), AppError> {
    let label = label.trim();
    if label.is_empty() || label.chars().count() > 64 || label.chars().any(char::is_control) {
        return Err(AppError::bad_request("invalid label"));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct CreateGrantRequest {
    root: i64,
    path: Option<String>,
    label: String,
    mode: Option<String>,
    /// Legacy switch: maps to both new permissions when the split fields are absent.
    allow_chain_share: Option<bool>,
    allow_public_share: Option<bool>,
    allow_chain_grant: Option<bool>,
}

fn join_virtual(base: &str, path: &str) -> String {
    let base = base.trim_end_matches(['/', '\\']);
    let path = path.trim_matches(['/', '\\']);
    if path.is_empty() {
        base.to_owned()
    } else if base.is_empty() {
        path.to_owned()
    } else {
        format!("{base}/{path}")
    }
}

fn chain_ids(value: &str) -> Vec<String> {
    serde_json::from_str(value).unwrap_or_default()
}

pub async fn create_grant(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<CreateGrantRequest>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    require_share(&state, &current.user)?;
    validate_label(&request.label)?;
    let mode = request.mode.as_deref().unwrap_or("ro");
    if !matches!(mode, "ro" | "rw") {
        return Err(AppError::bad_request("mode must be ro or rw"));
    }
    let limit = state.settings().settings.federation.max_grants_per_user as i64;
    if state
        .db
        .federation_count_grants(current.user.id)
        .await
        .map_err(AppError::internal)?
        >= limit
    {
        return Err(AppError::TooManyRequests);
    }
    let path = request.path.unwrap_or_default();
    let legacy = request.allow_chain_share;
    let allow_public_share = request.allow_public_share.or(legacy).unwrap_or(false);
    let allow_chain_grant = request.allow_chain_grant.or(legacy).unwrap_or(false);
    let root = state
        .db
        .find_root(request.root, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    let instance_id = state
        .db
        .federation_instance_id()
        .await
        .map_err(AppError::internal)?;

    let (real_path, chain_depth, chain_path) = if root.is_remote() {
        let mount = state
            .db
            .federation_mount_by_root(root.id, current.user.id)
            .await
            .map_err(AppError::internal)?
            .ok_or(AppError::GrantRevoked)?;
        crate::federation::mounts::refresh_mount_grant(&state, &mount).await?;
        let mount = state
            .db
            .federation_mount_by_root(root.id, current.user.id)
            .await
            .map_err(AppError::internal)?
            .ok_or(AppError::GrantRevoked)?;
        if !mount.allow_chain_grant {
            return Err(AppError::ChainSharingDisabled);
        }
        if mode == "rw" && (mount.mode != "rw" || root.read_only) {
            return Err(AppError::Forbidden);
        }
        let (client, _) = client_for_root(&state, current.user.id, root.id).await?;
        let stat = client
            .stat(mount.grant_id, &path)
            .await
            .map_err(|error| error.into_app())?;
        if stat.get("is_dir").and_then(Value::as_bool) != Some(true) {
            return Err(AppError::bad_request("grant must be a directory"));
        }
        let mut chain = chain_ids(&mount.chain_path);
        if chain.is_empty() && !mount.peer_instance_id.is_empty() {
            chain.push(mount.peer_instance_id.clone());
        }
        if chain.iter().any(|id| id == &instance_id) {
            return Err(AppError::ChainLoop);
        }
        chain.push(instance_id.clone());
        let depth = mount.chain_depth.saturating_add(1);
        let max = state.settings().settings.federation.max_chain_depth as i64;
        if depth > 32 || (max > 0 && depth > max) {
            return Err(AppError::ChainDepthExceeded);
        }
        (join_virtual(&root.real_path, &path), depth, chain)
    } else {
        let resolved = authz::resolve(&state, current.user.id, root.id, &path, false).await?;
        if !resolved.absolute.is_dir() {
            return Err(AppError::bad_request("grant must be a directory"));
        }
        if mode == "rw" && resolved.access_read_only {
            return Err(AppError::bad_request("directory is read-only"));
        }
        (
            resolved.absolute.to_string_lossy().into_owned(),
            0,
            vec![instance_id],
        )
    };
    if state
        .db
        .federation_list_grants(current.user.id)
        .await
        .map_err(AppError::internal)?
        .iter()
        .any(|grant| !grant.revoked && grant.real_path == real_path)
    {
        return Err(AppError::Conflict(
            "an active grant for this directory already exists".to_owned(),
        ));
    }
    let chain_path = serde_json::to_string(&chain_path).map_err(AppError::internal)?;
    let id = state
        .db
        .federation_create_chained_grant(
            current.user.id,
            root.id,
            &real_path,
            request.label.trim(),
            mode,
            allow_public_share,
            allow_chain_grant,
            chain_depth,
            &chain_path,
        )
        .await
        .map_err(AppError::internal)?;
    state.events.publish(
        "roots.changed",
        Some(current.user.id),
        json!({ "user_id": current.user.id }),
    );
    Ok(Json(json!({
        "id": id,
        "label": request.label.trim(),
        "mode": mode,
        "allow_chain_share": allow_public_share || allow_chain_grant,
        "allow_public_share": allow_public_share,
        "allow_chain_grant": allow_chain_grant,
        "chain_depth": chain_depth,
        "created_at": unix_now(),
    })))
}

pub async fn list_grants(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    require_share(&state, &current.user)?;
    let grants = state
        .db
        .federation_list_grants(current.user.id)
        .await
        .map_err(AppError::internal)?;
    let roots = state
        .db
        .list_roots(current.user.id)
        .await
        .map_err(AppError::internal)?;
    let mut items = Vec::new();
    for grant in grants {
        let tokens = state
            .db
            .federation_grant_token_count(grant.id)
            .await
            .map_err(AppError::internal)?;
        let root = roots.iter().find(|root| root.id == grant.root_id);
        let display_path = root
            .map(|root| {
                let relative = grant
                    .real_path
                    .strip_prefix(&root.real_path)
                    .unwrap_or(&grant.real_path)
                    .trim_start_matches(['/', '\\']);
                if relative.is_empty() {
                    "/".to_owned()
                } else {
                    format!("/{relative}")
                }
            })
            .unwrap_or_else(|| grant.real_path.clone());
        let available = root.is_some_and(|root| {
            root.is_remote() || std::path::Path::new(&grant.real_path).is_dir()
        });
        let root_read_only = root.is_none_or(|root| root.read_only);
        items.push(json!({
            "id": grant.id,
            "root_id": grant.root_id,
            "label": grant.label,
            "path": grant.real_path,
            "display_path": display_path,
            "mode": grant.mode,
            "root_read_only": root_read_only,
            "revoked": grant.revoked,
            "available": available,
            "allow_chain_share": grant.allow_chain_share,
            "allow_public_share": grant.allow_public_share,
            "allow_chain_grant": grant.allow_chain_grant,
            "chain_depth": grant.chain_depth,
            "chain_path": chain_ids(&grant.chain_path),
            "token_count": tokens,
            "created_at": grant.created_at,
        }));
    }
    Ok(Json(json!({ "grants": items })))
}

#[derive(Debug, Deserialize)]
pub struct UpdateGrantRequest {
    label: Option<String>,
    mode: Option<String>,
    allow_chain_share: Option<bool>,
    allow_public_share: Option<bool>,
    allow_chain_grant: Option<bool>,
}

pub async fn update_grant(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<UpdateGrantRequest>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    require_share(&state, &current.user)?;
    let mode = match request.mode.as_deref() {
        None => None,
        Some("ro" | "rw") => request.mode.as_deref(),
        Some(_) => return Err(AppError::bad_request("mode must be ro or rw")),
    };
    let label = request
        .label
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(label) = label {
        validate_label(label)?;
    }
    let permissions_changed = request.allow_chain_share.is_some()
        || request.allow_public_share.is_some()
        || request.allow_chain_grant.is_some();
    if label.is_none() && mode.is_none() && !permissions_changed {
        return Err(AppError::bad_request("nothing to update"));
    }

    let existing = state
        .db
        .federation_grant(id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    if existing.user_id != current.user.id {
        return Err(AppError::NotFound);
    }
    let mut allow_public_share = existing.allow_public_share;
    let mut allow_chain_grant = existing.allow_chain_grant;
    if let Some(legacy) = request.allow_chain_share {
        if request.allow_public_share.is_none() {
            allow_public_share = legacy;
        }
        if request.allow_chain_grant.is_none() {
            allow_chain_grant = legacy;
        }
    }
    if let Some(value) = request.allow_public_share {
        allow_public_share = value;
    }
    if let Some(value) = request.allow_chain_grant {
        allow_chain_grant = value;
    }

    if mode == Some("rw") {
        let root = state
            .db
            .find_root(existing.root_id, current.user.id)
            .await
            .map_err(AppError::internal)?
            .ok_or(AppError::GrantRevoked)?;
        if root.is_remote() {
            let mount = state
                .db
                .federation_mount_by_root(root.id, current.user.id)
                .await
                .map_err(AppError::internal)?
                .ok_or(AppError::GrantRevoked)?;
            if mount.mode != "rw" || root.read_only {
                return Err(AppError::Forbidden);
            }
        } else if root.read_only {
            return Err(AppError::Forbidden);
        }
    }
    let changed = state
        .db
        .federation_update_grant(id, current.user.id, label, mode)
        .await
        .map_err(AppError::internal)?;
    if !changed {
        return Err(AppError::NotFound);
    }
    if permissions_changed {
        let changed = state
            .db
            .federation_update_grant_permissions(
                id,
                current.user.id,
                allow_public_share,
                allow_chain_grant,
            )
            .await
            .map_err(AppError::internal)?;
        if !changed {
            return Err(AppError::NotFound);
        }
    }
    crate::federation::presence::notify_grant(
        &state,
        current.user.id,
        id,
        "grant.updated",
        json!({
            "grant": id,
            "label": label,
            "mode": mode,
            "allow_chain_share": allow_public_share || allow_chain_grant,
            "allow_public_share": allow_public_share,
            "allow_chain_grant": allow_chain_grant,
        }),
    );
    Ok(Json(json!({
        "id": id,
        "label": label,
        "mode": mode,
        "allow_chain_share": allow_public_share || allow_chain_grant,
        "allow_public_share": allow_public_share,
        "allow_chain_grant": allow_chain_grant,
    })))
}

pub async fn revoke_grant(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    require_share(&state, &current.user)?;
    let changed = state
        .db
        .federation_revoke_grant(id, current.user.id)
        .await
        .map_err(AppError::internal)?;
    if !changed {
        return Err(AppError::NotFound);
    }
    crate::federation::presence::notify_grant(
        &state,
        current.user.id,
        id,
        "grant.revoked",
        json!({ "grant": id }),
    );
    state.events.publish(
        "roots.changed",
        Some(current.user.id),
        json!({ "user_id": current.user.id }),
    );
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Debug, Deserialize)]
pub struct CreateTokenRequest {
    name: String,
    grant_ids: Vec<i64>,
    expires_at: Option<i64>,
}

pub async fn create_token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<CreateTokenRequest>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    require_share(&state, &current.user)?;
    let name = request.name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(AppError::bad_request("invalid token name"));
    }
    if request.grant_ids.is_empty() || request.grant_ids.len() > 100 {
        return Err(AppError::bad_request("select 1-100 grants"));
    }
    if request
        .expires_at
        .is_some_and(|expires| expires <= unix_now())
    {
        return Err(AppError::bad_request("expires_at must be in the future"));
    }
    let owned = state
        .db
        .federation_list_grants(current.user.id)
        .await
        .map_err(AppError::internal)?;
    for grant_id in &request.grant_ids {
        if !owned
            .iter()
            .any(|grant| grant.id == *grant_id && !grant.revoked)
        {
            return Err(AppError::Forbidden);
        }
    }
    let limit = state.settings().settings.federation.max_grants_per_user as i64;
    if state
        .db
        .federation_count_tokens(current.user.id)
        .await
        .map_err(AppError::internal)?
        >= limit
    {
        return Err(AppError::TooManyRequests);
    }
    let raw = format!("fhfed_{}", auth::random_token(32));
    let hash = auth::sha256_hex(&raw);
    let prefix: String = raw.chars().take(10).collect();
    let id = state
        .db
        .federation_create_token(
            current.user.id,
            name,
            &hash,
            &prefix,
            request.expires_at,
            &request.grant_ids,
        )
        .await
        .map_err(AppError::internal)?;
    Ok(Json(json!({
        "id": id,
        "name": name,
        "token": raw,
        "prefix": prefix,
        "expires_at": request.expires_at,
        "grant_ids": request.grant_ids,
    })))
}

pub async fn list_tokens(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    require_share(&state, &current.user)?;
    let tokens = state
        .db
        .federation_list_tokens(current.user.id)
        .await
        .map_err(AppError::internal)?;
    let mut items = Vec::new();
    for token in tokens {
        let grants = state
            .db
            .federation_token_grant_ids(token.id)
            .await
            .map_err(AppError::internal)?;
        items.push(json!({
            "id": token.id,
            "name": token.name,
            "prefix": token.prefix,
            "created_at": token.created_at,
            "expires_at": token.expires_at,
            "revoked": token.revoked,
            "last_used_at": token.last_used_at,
            "grant_ids": grants,
        }));
    }
    Ok(Json(json!({ "tokens": items })))
}

fn deserialize_double_option<'de, D>(deserializer: D) -> Result<Option<Option<i64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<i64>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize)]
pub struct UpdateTokenRequest {
    name: Option<String>,
    grant_ids: Option<Vec<i64>>,
    /// Missing = leave unchanged, null = permanent, number = Unix expiry.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    expires_at: Option<Option<i64>>,
}

pub async fn update_token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<UpdateTokenRequest>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    require_share(&state, &current.user)?;
    let name = request
        .name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    if name.is_none() && request.grant_ids.is_none() && request.expires_at.is_none() {
        return Err(AppError::bad_request("nothing to update"));
    }
    if let Some(grant_ids) = &request.grant_ids
        && (grant_ids.is_empty() || grant_ids.len() > 100)
    {
        return Err(AppError::bad_request("select 1-100 grants"));
    }
    if let Some(Some(expires_at)) = request.expires_at
        && expires_at <= unix_now()
    {
        return Err(AppError::bad_request("expires_at must be in the future"));
    }
    if let Some(name) = name.as_deref() {
        validate_label(name)?;
        let changed = state
            .db
            .federation_update_token_name(id, current.user.id, name)
            .await
            .map_err(AppError::internal)?;
        if !changed {
            return Err(AppError::NotFound);
        }
    }
    if let Some(grant_ids) = &request.grant_ids {
        let changed = state
            .db
            .federation_update_token_grants(id, current.user.id, grant_ids)
            .await
            .map_err(AppError::internal)?;
        if !changed {
            return Err(AppError::NotFound);
        }
    }
    if let Some(expires_at) = request.expires_at {
        let changed = state
            .db
            .federation_update_token_expiry(id, current.user.id, expires_at)
            .await
            .map_err(AppError::internal)?;
        if !changed {
            return Err(AppError::NotFound);
        }
    }
    if let Some(name) = name.as_deref() {
        crate::federation::presence::notify_token(
            &state,
            id,
            "token.updated",
            json!({ "token": id, "token_name": name }),
        );
    }
    if request.expires_at.is_some() {
        crate::federation::presence::notify_token(
            &state,
            id,
            "token.updated",
            json!({ "token": id }),
        );
    }
    Ok(Json(json!({
        "id": id,
        "name": name,
        "grant_ids": request.grant_ids,
        "expires_at": request.expires_at,
    })))
}

pub async fn token_activity(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    require_share(&state, &current.user)?;
    let token = state
        .db
        .federation_list_tokens(current.user.id)
        .await
        .map_err(AppError::internal)?
        .into_iter()
        .find(|token| token.id == id)
        .ok_or(AppError::NotFound)?;
    let activity = state
        .db
        .federation_token_activity(current.user.id, token.id, 100)
        .await
        .map_err(AppError::internal)?;
    let items: Vec<Value> = activity
        .into_iter()
        .map(|entry| {
            json!({
                "op": entry.op,
                "path": entry.path,
                "status": entry.status,
                "bytes": entry.bytes,
                "ip": entry.ip,
                "created_at": entry.created_at,
            })
        })
        .collect();
    Ok(Json(json!({ "token_id": id, "activity": items })))
}

pub async fn revoke_token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    require_share(&state, &current.user)?;
    let changed = state
        .db
        .federation_revoke_token(id, current.user.id)
        .await
        .map_err(AppError::internal)?;
    if !changed {
        return Err(AppError::NotFound);
    }
    crate::federation::presence::notify_token(&state, id, "token.revoked", json!({ "token": id }));
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub async fn rotate_token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    require_share(&state, &current.user)?;
    let raw = format!("fhfed_{}", auth::random_token(32));
    let hash = auth::sha256_hex(&raw);
    let prefix: String = raw.chars().take(10).collect();
    let changed = state
        .db
        .federation_update_token_hash(id, current.user.id, &hash, &prefix)
        .await
        .map_err(AppError::internal)?;
    if !changed {
        return Err(AppError::NotFound);
    }
    // The stored ciphertext on every mount still holds the old token. Push
    // the change and close those sockets so clients do not keep using it.
    crate::federation::presence::notify_token(&state, id, "token.rotated", json!({ "token": id }));
    Ok(Json(json!({ "id": id, "token": raw, "prefix": prefix })))
}

/// Admin-only data-transport observability: counters, idle pooled sessions
/// and roots currently skipped because of a recent direct-path failure.
pub async fn transport(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_admin(&current)?;
    let stats = state.transport_stats.lock();
    let pool: Vec<Value> = state
        .data_pool
        .lock()
        .iter()
        .map(|((user_id, root_id), entry)| {
            json!({
                "user": user_id,
                "root": root_id,
                "kind": entry.session.kind().as_str(),
                "idle_seconds": entry.idle_since.elapsed().as_secs(),
            })
        })
        .collect();
    let decisions: Vec<Value> = state
        .data_path_cache
        .lock()
        .iter()
        .map(|((root_id, for_write), decision)| {
            json!({
                "root": root_id,
                "direction": if *for_write { "upload" } else { "download" },
                "selected": if decision.use_rtc { "webrtc" } else { "relay" },
                "reason": decision.reason,
                "rtc_mbps": decision.rtc_mbps,
                "relay_mbps": decision.relay_mbps,
                "age_seconds": decision.measured_at.elapsed().as_secs(),
            })
        })
        .collect();
    Ok(Json(json!({
        "stats": &*stats,
        "pool": pool,
        "decisions": decisions,
    })))
}
