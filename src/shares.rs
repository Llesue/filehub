use std::path::Path;
use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::ws::{WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use std::convert::Infallible;
use std::time::Duration;

use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::auth;
use crate::authz;
use crate::db::{Root, Share, unix_now};
use crate::error::AppError;
use crate::fsops;
use crate::pathresolver;
use crate::state::{AppState, ShareTicket};

type ShareHmac = Hmac<Sha256>;

const PUBLIC_TEXT_MAX_BYTES: u64 = 2 * 1024 * 1024;

fn share_token_signature(secret: &str, id: i64, nonce: i64) -> Option<String> {
    let mut mac = ShareHmac::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(format!("filehub-share:{id}:{nonce}").as_bytes());
    let digest = mac.finalize().into_bytes();
    Some(
        digest
            .iter()
            .take(16)
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

fn derive_share_token(secret: &str, id: i64, nonce: i64) -> Option<String> {
    Some(format!(
        "sh2_{id}_{nonce}_{}",
        share_token_signature(secret, id, nonce)?
    ))
}

fn parse_derived_share_token(token: &str) -> Option<(i64, i64, &str)> {
    let rest = token.strip_prefix("sh2_")?;
    let mut parts = rest.split('_');
    let id = parts.next()?.parse().ok()?;
    let nonce = parts.next()?.parse().ok()?;
    let signature = parts.next()?;
    if parts.next().is_some() || signature.len() != 32 {
        return None;
    }
    Some((id, nonce, signature))
}

#[derive(Debug, Deserialize)]
pub struct CreateShareRequest {
    root: i64,
    path: Option<String>,
    paths: Option<Vec<String>>,
    password: Option<String>,
    expires_at: Option<i64>,
    read_only: Option<bool>,
}

pub async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<CreateShareRequest>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    let mut root = load_root(&state, current.user.id, request.root).await?;
    let candidates: Vec<String> = request
        .paths
        .clone()
        .filter(|paths| !paths.is_empty())
        .unwrap_or_else(|| vec![request.path.clone().unwrap_or_default()]);
    if candidates.is_empty() || candidates.len() > 100 {
        return Err(AppError::bad_request("share between 1 and 100 paths"));
    }
    if request
        .expires_at
        .is_some_and(|expires| expires <= unix_now())
    {
        return Err(AppError::bad_request("expires_at must be in the future"));
    }
    if root.is_remote() {
        if candidates.len() != 1 {
            return Err(AppError::bad_request(
                "remote directories can only be shared one at a time",
            ));
        }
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
        root = state
            .db
            .find_root(root.id, current.user.id)
            .await
            .map_err(AppError::internal)?
            .ok_or(AppError::GrantRevoked)?;
        if !mount.allow_public_share {
            return Err(AppError::ChainSharingDisabled);
        }
        let path = candidates[0].trim_matches(['/', '\\']).to_owned();
        if path.contains("..") || path.contains('\\') {
            return Err(AppError::invalid_path("invalid remote path"));
        }
        let (client, _) =
            crate::federation::mounts::client_for_root(&state, current.user.id, root.id).await?;
        let stat = client
            .stat(mount.grant_id, &path)
            .await
            .map_err(|error| error.into_app())?;
        let is_dir = stat.get("is_dir").and_then(Value::as_bool) == Some(true);
        let read_only = request.read_only.unwrap_or(true) || mount.mode != "rw" || root.read_only;
        let password_hash = match request
            .password
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            Some(password) => Some(
                auth::hash_password_limited(&state, password.to_owned())
                    .await
                    .map_err(AppError::internal)?,
            ),
            None => None,
        };
        let token_secret = state
            .db
            .share_token_secret()
            .await
            .map_err(AppError::internal)?;
        let token_hash = auth::sha256_hex(&format!("pending-{}", auth::random_token(16)));
        let real_path = if path.is_empty() {
            root.real_path.clone()
        } else {
            format!("{}/{}", root.real_path.trim_end_matches('/'), path)
        };
        let id = state
            .db
            .insert_share(
                &token_hash,
                current.user.id,
                &real_path,
                is_dir,
                password_hash.as_deref(),
                request.expires_at,
                read_only,
            )
            .await
            .map_err(AppError::internal)?;
        state
            .db
            .set_share_remote_source(id, root.id, &path)
            .await
            .map_err(AppError::internal)?;
        let token = derive_share_token(&token_secret, id, 0)
            .ok_or_else(|| AppError::internal(anyhow::anyhow!("share token derivation failed")))?;
        let real_hash = auth::sha256_hex(&token);
        state
            .db
            .update_share_token_hash(id, current.user.id, &real_hash)
            .await
            .map_err(AppError::internal)?;
        audit(
            &state,
            current.user.id,
            "share_created",
            &real_path,
            &headers,
        )
        .await;
        state.events.publish(
            "share.created",
            Some(current.user.id),
            json!({ "id": id, "kind": "single" }),
        );
        return Ok(Json(json!({
            "id": id,
            "token": token,
            "url": format!("/s/{token}"),
            "expires_at": request.expires_at,
            "kind": "single",
            "item_count": 1,
        })));
    }

    let mut items = Vec::with_capacity(candidates.len());
    for path in candidates {
        let resolved = authz::resolve(&state, current.user.id, root.id, &path, false).await?;
        if !resolved.absolute.exists() {
            return Err(AppError::NotFound);
        }
        items.push(resolved);
    }
    let collection = items.len() > 1;
    if collection && items.iter().any(|item| item.absolute.is_dir()) {
        return Err(AppError::bad_request(
            "directories must be shared separately",
        ));
    }

    let password_hash = match request
        .password
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        Some(password) => Some(
            auth::hash_password_limited(&state, password.to_owned())
                .await
                .map_err(AppError::internal)?,
        ),
        None => None,
    };
    let token_secret = state
        .db
        .share_token_secret()
        .await
        .map_err(AppError::internal)?;
    // The real token is derived from the row id, so insert with an
    // unreachable placeholder hash first.
    let token_hash = auth::sha256_hex(&format!("pending-{}", auth::random_token(16)));

    let (id, audit_path, item_count) = if collection {
        let entries: Vec<(String, String, bool, Option<i64>, String)> = items
            .iter()
            .map(|item| {
                let absolute = item.absolute.to_string_lossy().to_string();
                let name = item
                    .absolute
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("file")
                    .to_owned();
                (
                    absolute,
                    name,
                    false,
                    Some(item.root.id),
                    item.relative.clone(),
                )
            })
            .collect();
        let id = state
            .db
            .insert_collection_share(
                &token_hash,
                current.user.id,
                &entries,
                password_hash.as_deref(),
                request.expires_at,
                true,
            )
            .await
            .map_err(AppError::internal)?;
        (id, "collection".to_owned(), entries.len())
    } else {
        let item = &items[0];
        let real_path = item.absolute.to_string_lossy().to_string();
        let id = state
            .db
            .insert_share(
                &token_hash,
                current.user.id,
                &real_path,
                item.absolute.is_dir(),
                password_hash.as_deref(),
                request.expires_at,
                request.read_only.unwrap_or(true) || item.access_read_only,
            )
            .await
            .map_err(AppError::internal)?;
        state
            .db
            .set_share_remote_source(id, item.root.id, &item.relative)
            .await
            .map_err(AppError::internal)?;
        (id, real_path, 1)
    };

    let token = derive_share_token(&token_secret, id, 0)
        .ok_or_else(|| AppError::internal(anyhow::anyhow!("share token derivation failed")))?;
    let real_hash = auth::sha256_hex(&token);
    state
        .db
        .update_share_token_hash(id, current.user.id, &real_hash)
        .await
        .map_err(AppError::internal)?;

    audit(
        &state,
        current.user.id,
        "share_created",
        &audit_path,
        &headers,
    )
    .await;
    state.events.publish(
        "share.created",
        Some(current.user.id),
        json!({ "id": id, "kind": if collection { "collection" } else { "single" } }),
    );
    Ok(Json(json!({
        "id": id,
        "token": token,
        "url": format!("/s/{token}"),
        "expires_at": request.expires_at,
        "kind": if collection { "collection" } else { "single" },
        "item_count": item_count,
    })))
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    limit: Option<i64>,
    cursor: Option<String>,
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    let limit = query.limit.unwrap_or(100).clamp(1, 200);
    let offset = query
        .cursor
        .as_deref()
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let mut shares = state
        .db
        .list_shares(current.user.id, offset, limit + 1)
        .await
        .map_err(AppError::internal)?;
    let has_more = shares.len() as i64 > limit;
    shares.truncate(limit as usize);
    let mut items = Vec::with_capacity(shares.len());
    for share in &shares {
        let (name, remote, upstream_writable) = share_view(&state, share).await?;
        items.push(share_json(share, &name, remote, upstream_writable));
    }
    Ok(Json(json!({
        "next_cursor": has_more.then(|| (offset + limit).to_string()),
        "shares": items
    })))
}

#[derive(Debug, Deserialize)]
pub struct UpdateShareRequest {
    read_only: Option<bool>,
    expires_at: Option<i64>,
    clear_expires: Option<bool>,
    password: Option<String>,
    clear_password: Option<bool>,
    revoked: Option<bool>,
}

pub async fn update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Json(request): Json<UpdateShareRequest>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    let share = state
        .db
        .find_share_by_id(id)
        .await
        .map_err(AppError::internal)?
        .filter(|share| share.creator_id == current.user.id)
        .ok_or(AppError::NotFound)?;
    if let Some(expires_at) = request.expires_at
        && expires_at <= unix_now()
    {
        return Err(AppError::bad_request("expires_at must be in the future"));
    }
    let final_expiry = if request.clear_expires.unwrap_or(false) {
        None
    } else {
        request.expires_at.or(share.expires_at)
    };
    let final_revoked = request.revoked.unwrap_or(share.revoked);
    if !final_revoked && final_expiry.is_some_and(|expires| expires <= unix_now()) {
        return Err(AppError::bad_request(
            "share would still be expired; set a new expiry or clear it",
        ));
    }
    if request.read_only == Some(false) {
        if share.kind == "collection" {
            return Err(AppError::Forbidden);
        }
        if let Some((root, base)) = local_share_source(&state, &share).await? {
            crate::authz::resolve(&state, current.user.id, root.id, &base, true)
                .await
                .map_err(|_| AppError::Forbidden)?;
        } else if let Some((root_id, _)) = state
            .db
            .share_remote_source(share.id)
            .await
            .map_err(AppError::internal)?
        {
            let mount = state
                .db
                .federation_mount_by_root(root_id, current.user.id)
                .await
                .map_err(AppError::internal)?
                .ok_or(AppError::GrantRevoked)?;
            let root = state
                .db
                .find_root(root_id, current.user.id)
                .await
                .map_err(AppError::internal)?
                .ok_or(AppError::GrantRevoked)?;
            if mount.mode != "rw" || root.read_only {
                return Err(AppError::Forbidden);
            }
        } else {
            return Err(AppError::Forbidden);
        }
    }
    let mut changed = false;
    if let Some(read_only) = request.read_only {
        changed |= state
            .db
            .update_share_read_only(id, current.user.id, read_only)
            .await
            .map_err(AppError::internal)?;
    }
    if request.clear_expires.unwrap_or(false) {
        changed |= state
            .db
            .update_share_expiry(id, current.user.id, None)
            .await
            .map_err(AppError::internal)?;
    } else if let Some(expires_at) = request.expires_at {
        changed |= state
            .db
            .update_share_expiry(id, current.user.id, Some(expires_at))
            .await
            .map_err(AppError::internal)?;
    }
    let password_changed = request.clear_password.unwrap_or(false) || request.password.is_some();
    if request.clear_password.unwrap_or(false) {
        changed |= state
            .db
            .update_share_password(id, current.user.id, None)
            .await
            .map_err(AppError::internal)?;
    } else if let Some(password) = request.password {
        let hash = if password.is_empty() {
            None
        } else {
            Some(
                auth::hash_password_limited(&state, password)
                    .await
                    .map_err(AppError::internal)?,
            )
        };
        changed |= state
            .db
            .update_share_password(id, current.user.id, hash.as_deref())
            .await
            .map_err(AppError::internal)?;
    }
    if let Some(revoked) = request.revoked {
        changed |= state
            .db
            .update_share_revoked(id, current.user.id, revoked)
            .await
            .map_err(AppError::internal)?;
        if revoked && changed {
            state
                .share_tickets
                .lock()
                .retain(|_, value| value.share_id != id);
        }
    }
    if password_changed {
        state
            .share_tickets
            .lock()
            .retain(|_, value| value.share_id != id);
    }
    if !changed {
        return Err(AppError::NotFound);
    }
    state
        .events
        .publish("share.updated", Some(current.user.id), json!({ "id": id }));
    state
        .events
        .publish_share("share.updated", id, json!({ "id": id }));
    Ok(Json(json!({ "ok": true })))
}

pub async fn url(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    let share = state
        .db
        .find_share_by_id(id)
        .await
        .map_err(AppError::internal)?
        .filter(|share| share.creator_id == current.user.id)
        .ok_or(AppError::NotFound)?;
    if share.revoked {
        return Err(AppError::ShareRevoked);
    }
    if share
        .expires_at
        .is_some_and(|expires| expires <= unix_now())
    {
        return Err(AppError::ShareExpired);
    }
    let secret = state
        .db
        .share_token_secret()
        .await
        .map_err(AppError::internal)?;
    let token = derive_share_token(&secret, share.id, share.token_nonce)
        .ok_or_else(|| AppError::internal(anyhow::anyhow!("share token derivation failed")))?;
    Ok(Json(json!({
        "token": token,
        "url": format!("/s/{token}"),
    })))
}

pub async fn rotate(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    let secret = state
        .db
        .share_token_secret()
        .await
        .map_err(AppError::internal)?;
    let nonce = state
        .db
        .bump_share_nonce(id, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    let token = derive_share_token(&secret, id, nonce)
        .ok_or_else(|| AppError::internal(anyhow::anyhow!("share token derivation failed")))?;
    let token_hash = auth::sha256_hex(&token);
    state
        .db
        .update_share_token_hash(id, current.user.id, &token_hash)
        .await
        .map_err(AppError::internal)?;
    state
        .share_tickets
        .lock()
        .retain(|_, value| value.share_id != id);
    Ok(Json(json!({
        "token": token,
        "url": format!("/s/{token}"),
    })))
}

#[derive(Debug, Deserialize)]
pub struct UploadQuery {
    path: Option<String>,
    filename: String,
    ticket: Option<String>,
}

pub async fn upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(token): AxumPath<String>,
    Query(query): Query<UploadQuery>,
    body: axum::body::Bytes,
) -> Result<Json<Value>, AppError> {
    let share = load_public_share(&state, &token).await?;
    require_ticket(&state, &share, &headers, query.ticket.as_deref())?;
    check_public_rate(&state, &share, &headers)?;
    if !share.is_dir || share.read_only {
        return Err(AppError::Forbidden);
    }
    let path = query.path.unwrap_or_default();
    ensure_public_path(&share, &path)?;
    let resolved = resolve_share_path(&state, &share, &path).await?;
    if !resolved.absolute.is_dir() {
        return Err(AppError::bad_request("upload target is not a directory"));
    }
    let creator = state
        .db
        .find_user_by_id(share.creator_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::Forbidden)?;
    let filename = query.filename.trim();
    if !share_root_is_hidden(&share) && filename.starts_with('.') {
        return Err(AppError::invalid_path(
            "hidden files cannot be uploaded to a public share",
        ));
    }
    if filename.is_empty()
        || filename == "."
        || filename == ".."
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains('\0')
    {
        return Err(AppError::invalid_path("invalid filename"));
    }
    #[cfg(windows)]
    if filename.contains(':')
        || filename
            .chars()
            .any(|value| matches!(value, '<' | '>' | '"' | '|' | '?' | '*'))
        || filename.ends_with(' ')
        || filename.ends_with('.')
    {
        return Err(AppError::invalid_path("invalid Windows filename"));
    }
    let base_target = resolved.absolute.join(filename);
    let upload_size = body.len() as i64;
    crate::files::validate_upload_size(&state, upload_size)?;
    crate::usage::ensure_entry_capacity(&state, &creator, 1).await?;
    if let Some(quota_bytes) = creator.quota_bytes
        && crate::platform::path_within(&resolved.absolute, std::path::Path::new(&creator.home_dir))
    {
        let used = crate::usage::cached_or_scan(&state, &creator).await?;
        if used.saturating_add(upload_size.max(0) as u64) > quota_bytes.max(0) as u64 {
            return Err(AppError::QuotaExceeded);
        }
    }
    let data = body.to_vec();
    let existed = std::fs::symlink_metadata(&base_target).is_ok();
    let target = tokio::task::spawn_blocking(move || {
        let mut candidate = fsops::unique_target(&base_target);
        for _ in 0..16 {
            match fsops::write_new_file(&candidate, &data) {
                Ok(()) => return Ok(candidate),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    candidate = fsops::unique_target(&candidate);
                }
                Err(error) => {
                    return Err(AppError::internal(anyhow::Error::from(error)));
                }
            }
        }
        Err(AppError::conflict("upload target keeps changing"))
    })
    .await
    .map_err(|err| AppError::internal(anyhow::anyhow!("upload task failed: {err}")))??;
    if !existed || target != resolved.absolute.join(filename) {
        state.adjust_entries(share.creator_id, 1);
    }
    if crate::platform::path_within(&target, std::path::Path::new(&creator.home_dir)) {
        state.adjust_usage(share.creator_id, upload_size);
    }
    state
        .invalidate_path_caches(&target, Some(share.creator_id), false)
        .await;
    let name = target
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or(filename)
        .to_owned();
    let activity = json!({ "id": share.id, "name": name.clone(), "path": path });
    state
        .events
        .publish("share.uploaded", Some(share.creator_id), activity.clone());
    state
        .events
        .publish_share("share.uploaded", share.id, activity);
    Ok(Json(json!({ "name": name })))
}

#[derive(Debug, Deserialize)]
pub struct CreateShareUploadRequest {
    path: Option<String>,
    filename: String,
    total_size: i64,
    chunk_size: Option<i64>,
    ticket: Option<String>,
    /// Source file modified time as Unix seconds. Omitted keeps server time.
    mtime: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct ShareUploadQuery {
    ticket: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ShareChunkQuery {
    ticket: Option<String>,
}

pub async fn create_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(token): AxumPath<String>,
    Json(request): Json<CreateShareUploadRequest>,
) -> Result<Json<Value>, AppError> {
    let share = load_public_share(&state, &token).await?;
    require_ticket(&state, &share, &headers, request.ticket.as_deref())?;
    check_public_rate(&state, &share, &headers)?;
    if !share.is_dir || share.read_only {
        return Err(AppError::Forbidden);
    }
    let path = request.path.unwrap_or_default();
    let mtime = crate::files::validate_upload_mtime(request.mtime)?;
    ensure_public_path(&share, &path)?;
    let filename = crate::files::validate_filename(&request.filename)?;
    if !share_root_is_hidden(&share) && filename.starts_with('.') {
        return Err(AppError::invalid_path(
            "hidden files cannot be uploaded to a public share",
        ));
    }
    let size = crate::files::validate_upload_size(&state, request.total_size)?;
    let chunk_size = request
        .chunk_size
        .unwrap_or_else(|| state.settings().settings.uploads.chunk_size as i64);
    if !(1..=64 * 1024 * 1024).contains(&chunk_size) {
        return Err(AppError::bad_request(
            "chunk_size must be between 1 and 64 MiB",
        ));
    }
    let chunks = (size + chunk_size - 1) / chunk_size;
    if chunks > 100_000 {
        return Err(AppError::bad_request("too many upload chunks"));
    }
    if let Some((root, base)) = remote_share_source(&state, &share).await? {
        let remote_dir = share_remote_path(&base, &path)?;
        let (client, mount) =
            crate::federation::mounts::client_for_write(&state, share.creator_id, root.id).await?;
        let created = client
            .create_upload(
                mount.grant_id,
                &remote_dir,
                &filename,
                size,
                chunk_size,
                None,
                None,
                mtime,
            )
            .await
            .map_err(|error| error.into_app())?;
        let peer_id = created
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| AppError::internal(anyhow::anyhow!("peer did not return an upload id")))?
            .to_owned();
        let chunk_size = created
            .get("chunk_size")
            .and_then(Value::as_i64)
            .unwrap_or(chunk_size);
        let chunks = (size + chunk_size - 1) / chunk_size;
        let upload_id = format!("su_{}", auth::random_token(16));
        let now = unix_now();
        let ttl = state.settings().settings.uploads.session_ttl_hours as i64;
        let upload = crate::db::ShareUploadSession {
            id: upload_id.clone(),
            share_id: share.id,
            dir_path: path,
            filename,
            total_size: size,
            chunk_size,
            received: 0,
            chunk_bitmap: vec![0; ((chunks + 7) / 8) as usize],
            temp_path: String::new(),
            expires_at: now + ttl.saturating_mul(3600),
            created_at: now,
            updated_at: now,
            mtime,
            remote_upload_id: Some(peer_id),
        };
        state
            .db
            .insert_share_upload(&upload)
            .await
            .map_err(AppError::internal)?;
        return Ok(Json(json!({
            "upload_id": upload_id,
            "chunk_size": chunk_size,
            "chunks": chunks,
            "expires_at": upload.expires_at,
        })));
    }

    let resolved = resolve_share_path(&state, &share, &path).await?;
    if !resolved.absolute.is_dir() {
        return Err(AppError::bad_request("upload target is not a directory"));
    }
    let creator = state
        .db
        .find_user_by_id(share.creator_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::Forbidden)?;
    crate::usage::ensure_entry_capacity(&state, &creator, 1).await?;
    if let Some(quota_bytes) = creator.quota_bytes
        && crate::platform::path_within(&resolved.absolute, std::path::Path::new(&creator.home_dir))
    {
        let used = crate::usage::cached_or_scan(&state, &creator).await?;
        if used.saturating_add(size.max(0) as u64) > quota_bytes.max(0) as u64 {
            return Err(AppError::QuotaExceeded);
        }
    }
    let upload_id = format!("su_{}", auth::random_token(16));
    let temp = fsops::create_upload_temp(&resolved.absolute, &upload_id)?;
    let now = unix_now();
    let ttl = state.settings().settings.uploads.session_ttl_hours as i64;
    let upload = crate::db::ShareUploadSession {
        id: upload_id.clone(),
        share_id: share.id,
        dir_path: path,
        filename,
        total_size: size,
        chunk_size,
        received: 0,
        chunk_bitmap: vec![0; ((chunks + 7) / 8) as usize],
        temp_path: temp.to_string_lossy().to_string(),
        expires_at: now + ttl.saturating_mul(3600),
        created_at: now,
        updated_at: now,
        mtime,
        remote_upload_id: None,
    };
    if let Err(error) = state.db.insert_share_upload(&upload).await {
        fsops::delete_temp(&temp);
        return Err(AppError::internal(error));
    }
    Ok(Json(json!({
        "upload_id": upload_id,
        "chunk_size": chunk_size,
        "chunks": chunks,
        "expires_at": upload.expires_at,
    })))
}

async fn load_share_upload(
    state: &Arc<AppState>,
    share: &Share,
    id: &str,
) -> Result<crate::db::ShareUploadSession, AppError> {
    let upload = state
        .db
        .find_share_upload(id, share.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    if upload.expires_at <= unix_now() {
        let _ = state.db.delete_share_upload(id, share.id).await;
        fsops::delete_temp(std::path::Path::new(&upload.temp_path));
        return Err(AppError::NotFound);
    }
    Ok(upload)
}

fn share_received_chunks(upload: &crate::db::ShareUploadSession) -> Vec<i64> {
    let chunks = (upload.total_size + upload.chunk_size - 1) / upload.chunk_size;
    let mut received = Vec::new();
    for index in 0..chunks {
        let byte = (index / 8) as usize;
        let bit = 1_u8 << (index % 8);
        if upload
            .chunk_bitmap
            .get(byte)
            .is_some_and(|value| value & bit != 0)
        {
            received.push(index);
        }
    }
    received
}

pub async fn upload_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath((token, id)): AxumPath<(String, String)>,
    Query(query): Query<ShareUploadQuery>,
) -> Result<Json<Value>, AppError> {
    let share = load_public_share(&state, &token).await?;
    require_ticket(&state, &share, &headers, query.ticket.as_deref())?;
    check_public_rate(&state, &share, &headers)?;
    let upload = load_share_upload(&state, &share, &id).await?;
    Ok(Json(json!({
        "upload_id": upload.id,
        "received": upload.received,
        "total_size": upload.total_size,
        "chunks": (upload.total_size + upload.chunk_size - 1) / upload.chunk_size,
        "received_chunks": share_received_chunks(&upload),
        "expires_at": upload.expires_at,
    })))
}

pub async fn upload_chunk(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath((token, id, index)): AxumPath<(String, String, i64)>,
    Query(query): Query<ShareChunkQuery>,
    body: axum::body::Bytes,
) -> Result<Json<Value>, AppError> {
    let share = load_public_share(&state, &token).await?;
    require_ticket(&state, &share, &headers, query.ticket.as_deref())?;
    check_public_rate(&state, &share, &headers)?;
    if !share.is_dir || share.read_only {
        return Err(AppError::Forbidden);
    }
    let upload_lock = state.upload_lock(&format!("share:{}", id));
    let _upload_guard = upload_lock.lock().await;
    let upload = load_share_upload(&state, &share, &id).await?;
    let chunks = (upload.total_size + upload.chunk_size - 1) / upload.chunk_size;
    if index < 0 || index >= chunks {
        return Err(AppError::bad_request("chunk index out of range"));
    }
    let offset = index * upload.chunk_size;
    let expected = (upload.total_size - offset).min(upload.chunk_size) as usize;
    if body.len() != expected {
        return Err(AppError::bad_request("invalid chunk size"));
    }
    let temp = std::path::PathBuf::from(&upload.temp_path);
    if let Some(peer_id) = upload.remote_upload_id.as_deref() {
        let (root, _) = remote_share_source(&state, &share)
            .await?
            .ok_or(AppError::NotFound)?;
        let (client, mount) =
            crate::federation::mounts::client_for_write(&state, share.creator_id, root.id).await?;
        client
            .put_chunk(peer_id, index as u32, body.to_vec())
            .await
            .map_err(|error| error.into_app())?;
        let _ = mount;
    } else {
        let bytes = body.to_vec();
        tokio::task::spawn_blocking(move || {
            fsops::write_upload_chunk(&temp, offset as u64, &bytes)
        })
        .await
        .map_err(|error| AppError::internal(anyhow::anyhow!("chunk task failed: {error}")))??;
    }

    let (received, _bitmap) = state
        .db
        .mark_share_upload_chunk(&id, share.id, index)
        .await
        .map_err(AppError::internal)?;
    Ok(Json(json!({ "received": received, "chunk": index })))
}

pub async fn complete_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath((token, id)): AxumPath<(String, String)>,
    Query(query): Query<ShareUploadQuery>,
) -> Result<Json<Value>, AppError> {
    let share = load_public_share(&state, &token).await?;
    require_ticket(&state, &share, &headers, query.ticket.as_deref())?;
    check_public_rate(&state, &share, &headers)?;
    if !share.is_dir || share.read_only {
        return Err(AppError::Forbidden);
    }
    let upload_lock = state.upload_lock(&format!("share:{}", id));
    let _upload_guard = upload_lock.lock().await;
    let upload = load_share_upload(&state, &share, &id).await?;
    if let Some(peer_id) = upload.remote_upload_id.as_deref() {
        let (root, _) = remote_share_source(&state, &share)
            .await?
            .ok_or(AppError::NotFound)?;
        let (client, _) =
            crate::federation::mounts::client_for_write(&state, share.creator_id, root.id).await?;
        client
            .complete_upload(peer_id)
            .await
            .map_err(|error| error.into_app())?;
        let _ = state.db.delete_share_upload(&id, share.id).await;
        crate::federation::proxy::invalidate_root(&state, root.id);
        let activity = json!({
            "id": share.id,
            "name": upload.filename.clone(),
            "path": upload.dir_path,
        });
        state
            .events
            .publish("share.uploaded", Some(share.creator_id), activity.clone());
        state
            .events
            .publish_share("share.uploaded", share.id, activity);
        return Ok(Json(json!({ "name": upload.filename })));
    }
    let chunks = (upload.total_size + upload.chunk_size - 1) / upload.chunk_size;
    if share_received_chunks(&upload).len() as i64 != chunks {
        return Err(AppError::bad_request("upload is incomplete"));
    }
    let resolved = resolve_share_path(&state, &share, &upload.dir_path).await?;
    if !resolved.absolute.is_dir() {
        return Err(AppError::NotFound);
    }
    let temp = std::path::PathBuf::from(&upload.temp_path);
    let target = fsops::unique_target(&resolved.absolute.join(&upload.filename));
    let finalize_target = target.clone();
    tokio::task::spawn_blocking(move || {
        fsops::finalize_upload(&temp, &finalize_target, upload.mtime)
    })
    .await
    .map_err(|error| AppError::internal(anyhow::Error::from(error)))??;
    state
        .invalidate_path_caches(&target, Some(share.creator_id), false)
        .await;
    let _ = state.db.delete_share_upload(&id, share.id).await;
    state.adjust_entries(share.creator_id, 1);
    if let Ok(creator) = state.db.find_user_by_id(share.creator_id).await
        && let Some(creator) = creator
        && crate::platform::path_within(&target, std::path::Path::new(&creator.home_dir))
    {
        state.adjust_usage(share.creator_id, upload.total_size);
    }
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(&upload.filename)
        .to_owned();
    let activity = json!({
        "id": share.id,
        "name": name.clone(),
        "path": upload.dir_path,
    });
    state
        .events
        .publish("share.uploaded", Some(share.creator_id), activity.clone());
    state
        .events
        .publish_share("share.uploaded", share.id, activity);
    Ok(Json(json!({ "name": name })))
}

pub async fn cancel_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath((token, id)): AxumPath<(String, String)>,
    Query(query): Query<ShareUploadQuery>,
) -> Result<StatusCode, AppError> {
    let share = load_public_share(&state, &token).await?;
    require_ticket(&state, &share, &headers, query.ticket.as_deref())?;
    check_public_rate(&state, &share, &headers)?;
    if let Ok(upload) = load_share_upload(&state, &share, &id).await {
        if let Some(peer_id) = upload.remote_upload_id.as_deref() {
            let (root, _) = remote_share_source(&state, &share)
                .await?
                .ok_or(AppError::NotFound)?;
            let (client, _) =
                crate::federation::mounts::client_for_root(&state, share.creator_id, root.id)
                    .await?;
            let _ = client.cancel_upload(peer_id).await;
        } else {
            fsops::delete_temp(std::path::Path::new(&upload.temp_path));
        }
        let _ = state.db.delete_share_upload(&id, share.id).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn purge(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Result<StatusCode, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    let share = state
        .db
        .find_share_by_id(id)
        .await
        .map_err(AppError::internal)?
        .filter(|share| share.creator_id == current.user.id)
        .ok_or(AppError::NotFound)?;
    let temps = state
        .db
        .share_upload_temps_for_share(share.id)
        .await
        .map_err(AppError::internal)?;
    let deleted = state
        .db
        .purge_share(id, current.user.id)
        .await
        .map_err(AppError::internal)?;
    if !deleted {
        return Err(AppError::NotFound);
    }
    state
        .share_tickets
        .lock()
        .retain(|_, value| value.share_id != id);
    for temp in temps {
        crate::fsops::delete_temp(std::path::Path::new(&temp));
    }
    audit(
        &state,
        current.user.id,
        "share_purged",
        &id.to_string(),
        &headers,
    )
    .await;
    state
        .events
        .publish_share("share.revoked", id, json!({ "id": id }));
    Ok(StatusCode::NO_CONTENT)
}

pub async fn revoke(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Result<StatusCode, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    let revoked = state
        .db
        .revoke_share(id, current.user.id)
        .await
        .map_err(AppError::internal)?;
    if !revoked {
        return Err(AppError::NotFound);
    }
    state
        .share_tickets
        .lock()
        .retain(|_, value| value.share_id != id);
    audit(
        &state,
        current.user.id,
        "share_revoked",
        &id.to_string(),
        &headers,
    )
    .await;
    state
        .events
        .publish("share.revoked", Some(current.user.id), json!({ "id": id }));
    state
        .events
        .publish_share("share.revoked", id, json!({ "id": id }));
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct ShareQuery {
    path: Option<String>,
    ticket: Option<String>,
    cursor: Option<String>,
    limit: Option<i64>,
    item: Option<i64>,
    inline: Option<bool>,
}

pub async fn public_meta(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(token): AxumPath<String>,
    Query(query): Query<ShareQuery>,
) -> Result<Json<Value>, AppError> {
    let share = load_public_share(&state, &token).await?;
    require_ticket(&state, &share, &headers, query.ticket.as_deref())?;
    check_public_rate(&state, &share, &headers)?;
    let display_name = share_display_name(&state, &share).await?;
    let path = query.path.unwrap_or_default();
    ensure_public_path(&share, &path)?;
    // Only the root page load counts as a visit; thumbnails, downloads and
    // sub-directory paging must not inflate the counter.
    if path.is_empty() && query.cursor.is_none() {
        state
            .db
            .increment_share_visit(share.id)
            .await
            .map_err(AppError::internal)?;
        let activity = json!({
            "id": share.id,
            "name": if share.kind == "collection" {
                serde_json::Value::Null
            } else {
                serde_json::Value::String(display_name.clone())
            },
            "path": path,
            "at": unix_now(),
        });
        state
            .events
            .publish("share.visited", Some(share.creator_id), activity.clone());
        state
            .events
            .publish_share("share.visited", share.id, activity);
    }
    let zip_allowed = state
        .db
        .find_user_by_id(share.creator_id)
        .await
        .map_err(AppError::internal)?
        .is_some_and(|user| user.feature_zip);
    let video_enabled = {
        let settings = state.settings();
        settings.settings.thumbnails.enabled
            && settings.settings.thumbnails.video
            && state.ffmpeg.is_some()
    };

    if let Some((root, base)) = remote_share_source(&state, &share).await? {
        let mount = state
            .db
            .federation_mount_by_root(root.id, share.creator_id)
            .await
            .map_err(AppError::internal)?
            .ok_or(AppError::GrantRevoked)?;
        let effective_read_only = share.read_only || mount.mode != "rw" || root.read_only;
        let remote_zip_allowed = zip_allowed && zip_stream_supported(&mount);
        let remote_path = share_remote_path(&base, &path)?;
        if !share.is_dir {
            let Json(value) =
                crate::federation::proxy::stat(&state, share.creator_id, &root, &remote_path)
                    .await?;
            let name = display_name.clone();
            return Ok(Json(json!({
                "name": name,
                "path": path,
                "is_dir": false,
                "remote": true,
                "read_only": effective_read_only,
                "zip_allowed": remote_zip_allowed,
                "size": value.get("size").cloned().unwrap_or(json!(0)),
                "modified": value.get("modified").cloned().unwrap_or(json!(0)),
                "mime_type": mime_guess::from_path(&name).first_or_octet_stream().to_string(),
                "has_preview": crate::thumbs::can_preview(&name, video_enabled),
            })));
        }
        let Json(value) = crate::federation::proxy::list(
            &state,
            share.creator_id,
            &root,
            Some(remote_path.as_str()),
            query.cursor.as_deref(),
            query.limit.map(|value| value.clamp(1, 1000) as usize),
            Some("name"),
            Some("asc"),
            false,
        )
        .await?;
        let mut entries = value.get("entries").cloned().unwrap_or_else(|| json!([]));
        if !share_root_is_hidden(&share)
            && let Some(array) = entries.as_array_mut()
        {
            array.retain(|entry| {
                !entry
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| name.starts_with('.'))
            });
        }
        return Ok(Json(json!({
            "name": display_name.clone(),
            "path": path,
            "is_dir": true,
            "remote": true,
            "read_only": effective_read_only,
            "zip_allowed": remote_zip_allowed,
            "entries": entries,
            "next_cursor": value.get("next_cursor").cloned().unwrap_or(Value::Null),
        })));
    }

    if share.kind == "collection" {
        if !path.is_empty() {
            return Err(AppError::NotFound);
        }
        let items = state
            .db
            .share_items(share.id)
            .await
            .map_err(AppError::internal)?;
        let mut entries = Vec::new();
        for item in items {
            if item.is_dir {
                continue;
            }
            let Ok(resolved) = resolve_share_item(&state, &share, &item).await else {
                continue;
            };
            let item_path = resolved.absolute.clone();
            let info = tokio::task::spawn_blocking(move || fsops::file_info(&item_path)).await;
            let Ok(Ok(info)) = info else {
                continue;
            };
            entries.push(json!({
                "item_id": item.id,
                "name": item.display_name,
                "is_dir": false,
                "is_symlink": false,
                "size": info.size,
                "modified": info.modified,
                "mime_type": mime_guess::from_path(&resolved.absolute).first_or_octet_stream().to_string(),
                "has_preview": crate::thumbs::can_preview(&item.display_name, video_enabled),
            }));
        }
        return Ok(Json(json!({
            "name": format!("{} 个文件", entries.len()),
            "path": "",
            "is_dir": true,
            "collection": true,
            "read_only": true,
            "zip_allowed": zip_allowed,
            "entries": entries,
        })));
    }

    if !share.is_dir {
        if !path.is_empty() {
            return Err(AppError::NotFound);
        }
        let resolved = resolve_local_share_file(&state, &share).await?;
        let file_path = resolved.absolute.clone();
        let info = tokio::task::spawn_blocking(move || fsops::file_info(&file_path))
            .await
            .map_err(|err| {
                AppError::internal(anyhow::anyhow!("share metadata task failed: {err}"))
            })??;
        let name = display_name.clone();
        return Ok(Json(json!({
            "name": name,
            "path": "",
            "is_dir": false,
            "read_only": share.read_only,
            "zip_allowed": zip_allowed,
            "size": info.size,
            "modified": info.modified,
            "mime_type": mime_guess::from_path(&resolved.absolute).first_or_octet_stream().to_string(),
            "has_preview": crate::thumbs::can_preview(&name, video_enabled),
        })));
    }

    let resolved = resolve_share_path(&state, &share, &path).await?;

    if resolved.absolute.is_file() {
        let info = tokio::task::spawn_blocking({
            let path = resolved.absolute.clone();
            move || fsops::file_info(&path)
        })
        .await
        .map_err(|err| {
            AppError::internal(anyhow::anyhow!("share metadata task failed: {err}"))
        })??;
        let name = resolved
            .absolute
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("file")
            .to_owned();
        return Ok(Json(json!({
            "name": name,
            "path": resolved.relative,
            "is_dir": false,
            "read_only": share.read_only,
            "zip_allowed": zip_allowed,
            "size": info.size,
            "modified": info.modified,
            "mime_type": mime_guess::from_path(&resolved.absolute).first_or_octet_stream().to_string(),
            "has_preview": crate::thumbs::can_preview(&name, video_enabled),
        })));
    }

    let entries = tokio::task::spawn_blocking({
        let resolved = resolved.clone();
        move || fsops::list_dir(&resolved, "name", "asc")
    })
    .await
    .map_err(|err| AppError::internal(anyhow::anyhow!("share list task failed: {err}")))??;
    let entries = filter_public_share_entries(&state, &share, &resolved, entries).await;
    let limit = query.limit.unwrap_or(200).clamp(1, 1000) as usize;
    let offset = query
        .cursor
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .parse::<usize>()
                .map_err(|_| AppError::bad_request("invalid cursor"))
        })
        .transpose()?
        .unwrap_or(0);
    let total = entries.len();
    let entries: Vec<fsops::Entry> = entries
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|mut entry| {
            entry.has_preview =
                !entry.is_dir && crate::thumbs::can_preview(&entry.name, video_enabled);
            entry
        })
        .collect();

    let filesystem_read_only = if share.read_only {
        false
    } else {
        let path = resolved.absolute.clone();
        tokio::task::spawn_blocking(move || fsops::directory_writable(&path))
            .await
            .ok()
            .flatten()
            == Some(false)
    };

    Ok(Json(json!({
        "name": resolved.absolute.file_name().and_then(|name| name.to_str()).unwrap_or("分享"),
        "path": resolved.relative,
        "is_dir": true,
        "read_only": share.read_only || filesystem_read_only,
        "zip_allowed": zip_allowed,
        "entries": entries,
        "next_cursor": (offset.saturating_add(limit) < total)
            .then(|| (offset + limit).to_string()),
    })))
}

#[derive(Debug, Deserialize)]
pub struct UnlockRequest {
    password: String,
}

pub async fn unlock(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(token): AxumPath<String>,
    Json(request): Json<UnlockRequest>,
) -> Result<Json<Value>, AppError> {
    let share = load_public_share(&state, &token).await?;
    check_public_rate(&state, &share, &headers)?;
    let Some(password_hash) = share.password_hash.as_deref() else {
        return Err(AppError::bad_request("share does not require a password"));
    };
    let ip = auth::client_ip(&headers).unwrap_or_else(|| "unknown".to_owned());
    let key = format!("share:{}:{ip}", share.id);
    if state.rate_limiter.is_blocked(&key) {
        return Err(AppError::TooManyRequests);
    }

    let valid = auth::verify_password_limited(&state, request.password, password_hash.to_owned())
        .await
        .map_err(AppError::internal)?;
    if !valid {
        state.rate_limiter.record_failure(&key);
        return Err(AppError::Unauthorized);
    }
    state.rate_limiter.clear(&key);

    let ticket = auth::random_token(24);
    let expires_at = (unix_now() + 3600).min(share.expires_at.unwrap_or(i64::MAX));
    let mut tickets = state.share_tickets.lock();
    tickets.retain(|_, value| value.expires_at > unix_now());
    let share_ticket_count = tickets
        .values()
        .filter(|value| value.share_id == share.id)
        .count();
    if share_ticket_count >= 64 || tickets.len() >= 4096 {
        return Err(AppError::TooManyRequests);
    }
    tickets.insert(
        ticket.clone(),
        ShareTicket {
            share_id: share.id,
            expires_at,
        },
    );
    drop(tickets);

    let _ = headers;
    Ok(Json(json!({ "ticket": ticket, "expires_at": expires_at })))
}

#[derive(Debug, Deserialize)]
pub struct PublicTextQuery {
    path: Option<String>,
    ticket: Option<String>,
    item: Option<i64>,
}

fn no_store_json(value: Value) -> Response {
    let mut response = Json(value).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn local_text_preview(path: &Path) -> Result<Value, AppError> {
    let metadata = tokio::fs::metadata(path).await.map_err(fsops::io_error)?;
    if metadata.is_dir() {
        return Err(AppError::NotFound);
    }
    if metadata.len() > PUBLIC_TEXT_MAX_BYTES {
        return Err(AppError::too_large("file is too large to preview"));
    }
    let bytes = crate::editor::read_text_preview(path, PUBLIC_TEXT_MAX_BYTES).await?;
    let size = bytes.len() as u64;
    crate::editor::decode_preview_json(bytes, size).await
}

async fn remote_text_preview(
    state: &Arc<AppState>,
    share: &Share,
    root: &Root,
    remote_path: &str,
) -> Result<Value, AppError> {
    let Json(stat) =
        crate::federation::proxy::stat(state, share.creator_id, root, remote_path).await?;
    if stat.get("is_dir").and_then(Value::as_bool) == Some(true) {
        return Err(AppError::NotFound);
    }
    let size = stat.get("size").and_then(Value::as_u64).unwrap_or(0);
    if size > PUBLIC_TEXT_MAX_BYTES {
        return Err(AppError::too_large("file is too large to preview"));
    }
    if size == 0 {
        return crate::editor::decode_preview_json(Vec::new(), 0).await;
    }
    let mut headers = HeaderMap::new();
    let range = format!("bytes=0-{}", PUBLIC_TEXT_MAX_BYTES.saturating_sub(1));
    headers.insert(
        header::RANGE,
        HeaderValue::from_str(&range)
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?,
    );
    let response = crate::federation::proxy::download(
        state,
        share.creator_id,
        root,
        remote_path,
        true,
        &headers,
    )
    .await?;
    let status = response.status();
    if !status.is_success() {
        return Err(AppError::internal(anyhow::anyhow!(
            "remote text preview failed with status {status}"
        )));
    }
    let mut stream = response.into_body().into_data_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            AppError::internal(anyhow::anyhow!("remote text preview read failed: {error}"))
        })?;
        if bytes.len() as u64 + chunk.len() as u64 > PUBLIC_TEXT_MAX_BYTES {
            return Err(AppError::too_large("file is too large to preview"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let length = bytes.len() as u64;
    crate::editor::decode_preview_json(bytes, length).await
}

/// Public-share text preview. Mirrors the download authorization path but
/// returns decoded, size-bounded text for the share page reader.
pub async fn text_preview(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(token): AxumPath<String>,
    Query(query): Query<PublicTextQuery>,
) -> Result<Response, AppError> {
    let share = load_public_share(&state, &token).await?;
    require_ticket(&state, &share, &headers, query.ticket.as_deref())?;
    check_public_rate(&state, &share, &headers)?;

    if share.kind == "collection" {
        let item_id = query.item.ok_or(AppError::NotFound)?;
        let item = state
            .db
            .share_item(share.id, item_id)
            .await
            .map_err(AppError::internal)?
            .ok_or(AppError::NotFound)?;
        if item.is_dir {
            return Err(AppError::NotFound);
        }
        let resolved = resolve_share_item(&state, &share, &item).await?;
        let value = local_text_preview(&resolved.absolute).await?;
        return Ok(no_store_json(value));
    }

    let path = query.path.unwrap_or_default();
    ensure_public_path(&share, &path)?;
    if let Some((root, base)) = remote_share_source(&state, &share).await? {
        let remote_path = share_remote_path(&base, &path)?;
        let value = remote_text_preview(&state, &share, &root, &remote_path).await?;
        return Ok(no_store_json(value));
    }
    let resolved = if share.is_dir {
        resolve_share_path(&state, &share, &path).await?
    } else {
        if !path.is_empty() {
            return Err(AppError::NotFound);
        }
        resolve_local_share_file(&state, &share).await?
    };
    if resolved.absolute.is_dir() {
        return Err(AppError::NotFound);
    }
    let value = local_text_preview(&resolved.absolute).await?;
    Ok(no_store_json(value))
}

pub async fn download(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(token): AxumPath<String>,
    Query(query): Query<ShareQuery>,
) -> Result<Response, AppError> {
    let share = load_public_share(&state, &token).await?;
    require_ticket(&state, &share, &headers, query.ticket.as_deref())?;
    check_public_rate(&state, &share, &headers)?;
    if share.kind == "collection" {
        let item_id = query.item.ok_or(AppError::NotFound)?;
        let item = state
            .db
            .share_item(share.id, item_id)
            .await
            .map_err(AppError::internal)?
            .ok_or(AppError::NotFound)?;
        if item.is_dir {
            return Err(AppError::NotFound);
        }
        let resolved = resolve_share_item(&state, &share, &item).await?;
        let activity = json!({
            "id": share.id,
            "item": item.id,
            "name": item.display_name.clone(),
            "path": item.display_name,
        });
        if !query.inline.unwrap_or(false) && !headers.contains_key("range") {
            state
                .events
                .publish("share.downloaded", Some(share.creator_id), activity.clone());
            state
                .events
                .publish_share("share.downloaded", share.id, activity);
        }
        return crate::files::serve_file(
            &headers,
            Some(std::path::Path::new(&resolved.root.real_path)),
            &resolved.absolute,
            query.inline.unwrap_or(false),
        )
        .await;
    }
    let path = query.path.unwrap_or_default();
    ensure_public_path(&share, &path)?;
    if let Some((root, base)) = remote_share_source(&state, &share).await? {
        let remote_path = share_remote_path(&base, &path)?;
        if !query.inline.unwrap_or(false) && !headers.contains_key("range") {
            let name = if path.is_empty() {
                share_display_name(&state, &share).await?
            } else {
                path.rsplit('/').next().unwrap_or(&path).to_owned()
            };
            let activity = json!({ "id": share.id, "name": name, "path": path });
            state
                .events
                .publish("share.downloaded", Some(share.creator_id), activity.clone());
            state
                .events
                .publish_share("share.downloaded", share.id, activity);
        }
        return crate::federation::proxy::download(
            &state,
            share.creator_id,
            &root,
            &remote_path,
            query.inline.unwrap_or(false),
            &headers,
        )
        .await;
    }
    let resolved = if share.is_dir {
        resolve_share_path(&state, &share, &path).await?
    } else {
        if !path.is_empty() {
            return Err(AppError::NotFound);
        }
        resolve_local_share_file(&state, &share).await?
    };
    if resolved.absolute.is_dir() {
        return Err(AppError::NotFound);
    }
    let name = resolved
        .absolute
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_owned();
    let activity = json!({ "id": share.id, "name": name, "path": path });
    if !query.inline.unwrap_or(false) && !headers.contains_key("range") {
        state
            .events
            .publish("share.downloaded", Some(share.creator_id), activity.clone());
        state
            .events
            .publish_share("share.downloaded", share.id, activity);
    }
    crate::files::serve_file(
        &headers,
        Some(std::path::Path::new(&resolved.root.real_path)),
        &resolved.absolute,
        false,
    )
    .await
}

#[derive(Debug, Deserialize)]
pub struct ShareRtcQuery {
    path: Option<String>,
    ticket: Option<String>,
}

/// Public-share direct download. The browser negotiates a data channel with
/// the instance that actually owns the bytes:
///
/// - local share: the share instance streams the file itself;
/// - remote/multi-hop share: the share instance asks the origin for a
///   share-scoped delegated token and relays only the SDP. The data channel is
///   browser <-> origin, so the share instance is not in the payload path.
pub async fn rtc(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(token): AxumPath<String>,
    Query(query): Query<ShareRtcQuery>,
    upgrade: WebSocketUpgrade,
) -> Result<Response, AppError> {
    let share = load_public_share(&state, &token).await?;
    require_ticket(&state, &share, &headers, query.ticket.as_deref())?;
    check_public_rate(&state, &share, &headers)?;
    if !state.settings().settings.federation.public_share_direct {
        return Err(AppError::RemoteUnsupported);
    }
    if share.kind == "collection" {
        return Err(AppError::NotFound);
    }
    let path = query.path.unwrap_or_default();
    ensure_public_path(&share, &path)?;
    Ok(upgrade.on_upgrade(move |socket| share_rtc_session(state, share, path, socket)))
}

async fn share_rtc_session(state: Arc<AppState>, share: Share, path: String, socket: WebSocket) {
    let mut signal = crate::federation::data::ServerWsLink::new(socket);
    let mut stun = state.settings().settings.federation.stun_servers.clone();
    if !stun.is_empty() {
        stun = crate::stun::select_first_cached(&stun, crate::stun::PROBE_TIMEOUT)
            .await
            .map(|server| vec![server])
            .unwrap_or_default();
    }
    let Some(init) = crate::browser_rtc::recv_json(&mut signal, Duration::from_secs(15)).await
    else {
        return;
    };
    if init.get("type").and_then(Value::as_str) != Some("init") {
        crate::browser_rtc::fail(&mut signal, &AppError::bad_request("expected init")).await;
        return;
    }
    if let Some((root, base)) = match remote_share_source(&state, &share).await {
        Ok(value) => value,
        Err(error) => {
            crate::browser_rtc::fail(&mut signal, &error).await;
            return;
        }
    } {
        let remote_path = match share_remote_path(&base, &path) {
            Ok(path) => path,
            Err(error) => {
                crate::browser_rtc::fail(&mut signal, &error).await;
                return;
            }
        };
        let size =
            match crate::federation::proxy::stat(&state, share.creator_id, &root, &remote_path)
                .await
            {
                Ok(Json(value)) => value
                    .get("size")
                    .and_then(Value::as_u64)
                    .unwrap_or_default(),
                Err(error) => {
                    crate::browser_rtc::fail(&mut signal, &error).await;
                    return;
                }
            };
        let mount = match state
            .db
            .federation_mount_by_root(root.id, share.creator_id)
            .await
        {
            Ok(Some(mount)) => mount,
            _ => {
                crate::browser_rtc::fail(&mut signal, &AppError::GrantRevoked).await;
                return;
            }
        };
        if !mount.allow_public_share {
            crate::browser_rtc::fail(&mut signal, &AppError::ChainSharingDisabled).await;
            return;
        }
        let (client, _) =
            match crate::federation::mounts::client_for_root(&state, share.creator_id, root.id)
                .await
            {
                Ok(value) => value,
                Err(error) => {
                    crate::browser_rtc::fail(&mut signal, &error).await;
                    return;
                }
            };
        let peer_instance = format!("share-{}", auth::random_token(12));
        // A public share viewer may only reach the shared file/directory,
        // never the rest of the mount grant, and never with write access.
        let direct = match client
            .direct_session(
                mount.grant_id,
                &peer_instance,
                Some(remote_path.as_str()),
                Some("ro"),
            )
            .await
        {
            Ok(value) => value,
            Err(error) => {
                crate::browser_rtc::fail(&mut signal, &error.into_app()).await;
                return;
            }
        };
        let (Some(url), Some(token), Some(grant)) = (
            direct.get("url").and_then(Value::as_str),
            direct.get("token").and_then(Value::as_str),
            direct.get("grant").and_then(Value::as_i64),
        ) else {
            crate::browser_rtc::fail(&mut signal, &AppError::RemoteUnsupported).await;
            return;
        };
        if !crate::browser_rtc::send(
            &mut signal,
            json!({
                "type": "ready",
                "mode": "remote",
                "size": size,
                "stun": stun,
                "grant": grant,
                "path": "",
                "transport": "webrtc",
            }),
        )
        .await
        {
            return;
        }
        let Some(offer) = crate::browser_rtc::recv_json(&mut signal, Duration::from_secs(15)).await
        else {
            return;
        };
        if offer.get("type").and_then(Value::as_str) != Some("offer") {
            crate::browser_rtc::fail(&mut signal, &AppError::bad_request("expected offer")).await;
            return;
        }
        let sdp = offer.get("sdp").cloned().unwrap_or(Value::Null);
        let settings = state.settings();
        match crate::federation::webrtc::relay_offer(
            url,
            token,
            grant,
            &sdp,
            settings.settings.federation.allow_loopback,
            settings.settings.federation.allow_plaintext_lan,
        )
        .await
        {
            Ok(answer) => {
                let _ = crate::browser_rtc::send(
                    &mut signal,
                    json!({ "type": "answer", "sdp": answer.get("sdp").cloned().unwrap_or(Value::Null) }),
                )
                .await;
            }
            Err(error) => {
                crate::browser_rtc::fail(&mut signal, &error).await;
            }
        }
        return;
    }

    if !share.is_dir {
        crate::browser_rtc::fail(&mut signal, &AppError::NotFound).await;
        return;
    }
    let resolved = if share.is_dir {
        match resolve_share_path(&state, &share, &path).await {
            Ok(value) => value,
            Err(error) => {
                crate::browser_rtc::fail(&mut signal, &error).await;
                return;
            }
        }
    } else if path.is_empty() {
        match resolve_local_share_file(&state, &share).await {
            Ok(value) => value,
            Err(error) => {
                crate::browser_rtc::fail(&mut signal, &error).await;
                return;
            }
        }
    } else {
        crate::browser_rtc::fail(&mut signal, &AppError::NotFound).await;
        return;
    };
    let metadata = match tokio::fs::metadata(&resolved.absolute).await {
        Ok(metadata) if metadata.is_file() => metadata,
        _ => {
            crate::browser_rtc::fail(&mut signal, &AppError::NotFound).await;
            return;
        }
    };
    let size = metadata.len();
    if !crate::browser_rtc::send(
        &mut signal,
        json!({
            "type": "ready",
            "mode": "local",
            "size": size,
            "stun": stun,
            "transport": "webrtc",
        }),
    )
    .await
    {
        return;
    }
    let Some((peer, mut data)) = crate::browser_rtc::negotiate(&mut signal, &stun).await else {
        return;
    };
    let _ = crate::browser_rtc::browser_download(
        &mut data,
        std::path::Path::new(&resolved.root.real_path),
        &resolved.absolute,
        size,
    )
    .await;
    peer.close().await;
}

pub async fn events(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(token): AxumPath<String>,
    Query(query): Query<ShareQuery>,
) -> Result<Response, AppError> {
    let share = load_public_share(&state, &token).await?;
    require_ticket(&state, &share, &headers, query.ticket.as_deref())?;
    check_public_rate(&state, &share, &headers)?;
    let share_id = share.id;
    let deadline = share.expires_at.map(|expires| {
        tokio::time::Instant::now()
            + Duration::from_secs(expires.saturating_sub(unix_now()).max(0) as u64)
    });
    let receiver = state.events.subscribe();
    let shutdown = state.shutdown.clone();
    let permit = state
        .sse_semaphore
        .clone()
        .try_acquire_owned()
        .map_err(|_| AppError::TooManyRequests)?;
    let stream = futures_util::stream::unfold(
        (receiver, deadline, permit),
        move |(mut receiver, deadline, permit)| {
            let shutdown = shutdown.clone();
            async move {
                loop {
                    if shutdown.is_cancelled() {
                        return None;
                    }
                    if deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline) {
                        return None;
                    }
                    let received = match deadline {
                        Some(deadline) => tokio::select! {
                            biased;
                            () = shutdown.cancelled() => return None,
                            received = receiver.recv() => Some(received),
                            () = tokio::time::sleep_until(deadline) => None,
                        },
                        None => tokio::select! {
                            biased;
                            () = shutdown.cancelled() => return None,
                            received = receiver.recv() => Some(received),
                        },
                    };
                    let received = received?;
                    match received {
                        Ok(event) => {
                            if !event.visible_to_share(share_id) {
                                continue;
                            }
                            let data = serde_json::to_string(&event.data).unwrap_or_default();
                            let out = SseEvent::default()
                                .id(event.id.to_string())
                                .event(event.event)
                                .data(data);
                            return Some((Ok::<_, Infallible>(out), (receiver, deadline, permit)));
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                    }
                }
            }
        },
    );
    let mut response = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(20)))
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(response)
}

#[derive(Debug, Deserialize)]
pub struct PublicThumbQuery {
    path: Option<String>,
    ticket: Option<String>,
    w: Option<u32>,
    edge: Option<u32>,
    fit: Option<String>,
    item: Option<i64>,
    wait: Option<String>,
}

pub async fn thumb(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(token): AxumPath<String>,
    Query(query): Query<PublicThumbQuery>,
) -> Result<Response, AppError> {
    let share = load_public_share(&state, &token).await?;
    require_ticket(&state, &share, &headers, query.ticket.as_deref())?;
    check_public_rate(&state, &share, &headers)?;
    if share.kind == "collection" {
        let item_id = query.item.ok_or(AppError::NotFound)?;
        let item = state
            .db
            .share_item(share.id, item_id)
            .await
            .map_err(AppError::internal)?
            .ok_or(AppError::NotFound)?;
        if item.is_dir {
            return Err(AppError::NotFound);
        }
        let resolved = resolve_share_item(&state, &share, &item).await?;
        let fit = crate::thumbs::Fit::from_query(query.fit.as_deref());
        let edge = query
            .edge
            .unwrap_or_else(|| query.w.unwrap_or(256))
            .clamp(16, 2048);
        return crate::thumbs::thumbnail_response(
            &state,
            resolved.absolute,
            edge,
            edge,
            fit,
            0,
            share.creator_id,
            &headers,
            Some(crate::thumbs::ThumbScope {
                root_id: None,
                share_id: Some(share.id),
                item_id: Some(item.id),
                path: item.display_name.clone(),
            }),
            crate::thumbs::wants_wait(query.wait.as_deref()),
        )
        .await;
    }
    let path = query.path.unwrap_or_default();
    ensure_public_path(&share, &path)?;
    if let Some((root, base)) = remote_share_source(&state, &share).await? {
        let remote_path = share_remote_path(&base, &path)?;
        let fit = crate::thumbs::Fit::from_query(query.fit.as_deref());
        let edge = query
            .edge
            .unwrap_or_else(|| query.w.unwrap_or(256))
            .clamp(16, 2048);
        return crate::federation::proxy::thumb(
            &state,
            share.creator_id,
            &root,
            &remote_path,
            edge,
            edge,
            fit.as_str(),
        )
        .await;
    }
    let resolved = if share.is_dir {
        resolve_share_path(&state, &share, &path).await?
    } else {
        if !path.is_empty() {
            return Err(AppError::NotFound);
        }
        resolve_local_share_file(&state, &share).await?
    };
    if resolved.absolute.is_dir() {
        return Err(AppError::NotFound);
    }
    let fit = crate::thumbs::Fit::from_query(query.fit.as_deref());
    let edge = query
        .edge
        .unwrap_or_else(|| query.w.unwrap_or(256))
        .clamp(16, 2048);
    let scope_path = resolved.relative.clone();
    crate::thumbs::thumbnail_response(
        &state,
        resolved.absolute,
        edge,
        edge,
        fit,
        0,
        share.creator_id,
        &headers,
        Some(crate::thumbs::ThumbScope {
            root_id: None,
            share_id: Some(share.id),
            item_id: None,
            path: scope_path,
        }),
        crate::thumbs::wants_wait(query.wait.as_deref()),
    )
    .await
}

#[derive(Debug, Deserialize, Default)]
pub struct PublicZipRequest {
    path: Option<String>,
    paths: Option<Vec<String>>,
    item_ids: Option<Vec<i64>>,
    ticket: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PublicZipForm {
    path: Option<String>,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    item_ids: Vec<i64>,
    ticket: Option<String>,
}

async fn share_source(
    state: &Arc<AppState>,
    share: &Share,
) -> Result<Option<(Root, String)>, AppError> {
    let Some((root_id, base)) = state
        .db
        .share_remote_source(share.id)
        .await
        .map_err(AppError::internal)?
    else {
        return Ok(None);
    };
    let root = state
        .db
        .find_root(root_id, share.creator_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::GrantRevoked)?;
    Ok(Some((root, base)))
}

async fn remote_share_source(
    state: &Arc<AppState>,
    share: &Share,
) -> Result<Option<(Root, String)>, AppError> {
    let Some((root, base)) = share_source(state, share).await? else {
        return Ok(None);
    };
    if root.is_remote() {
        Ok(Some((root, base)))
    } else {
        Ok(None)
    }
}

async fn local_share_source(
    state: &Arc<AppState>,
    share: &Share,
) -> Result<Option<(Root, String)>, AppError> {
    if let Some((root, base)) = share_source(state, share).await?
        && !root.is_remote()
    {
        return Ok(Some((root, base)));
    }
    if share.real_path.is_empty() {
        return Ok(None);
    }
    let roots = state
        .db
        .list_roots(share.creator_id)
        .await
        .map_err(AppError::internal)?;
    let path = Path::new(&share.real_path);
    let Some(root) = roots
        .into_iter()
        .filter(|root| !root.is_remote())
        .filter(|root| crate::platform::path_within(path, Path::new(&root.real_path)))
        .max_by_key(|root| root.real_path.len())
    else {
        return Ok(None);
    };
    let relative = path
        .strip_prefix(&root.real_path)
        .ok()
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    Ok(Some((root, relative)))
}

fn share_remote_path(base: &str, path: &str) -> Result<String, AppError> {
    let base = base.trim_matches(['/', '\\']);
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(AppError::invalid_path("path traversal is not allowed")),
            value if value.contains('\\') || value.contains('\0') => {
                return Err(AppError::invalid_path("invalid path"));
            }
            value => parts.push(value),
        }
    }
    let path = parts.join("/");
    Ok(if base.is_empty() {
        path
    } else if path.is_empty() {
        base.to_owned()
    } else {
        format!("{base}/{path}")
    })
}

struct ZipTarget {
    resolved: pathresolver::ResolvedPath,
    name: Option<String>,
}

async fn resolve_zip_selection(
    state: &Arc<AppState>,
    share: &Share,
    path: Option<String>,
    paths: Vec<String>,
    item_ids: Vec<i64>,
) -> Result<(Vec<ZipTarget>, String), AppError> {
    if share.kind == "collection" {
        let items = if item_ids.is_empty() {
            state
                .db
                .share_items(share.id)
                .await
                .map_err(AppError::internal)?
        } else {
            if item_ids.len() > 1000 {
                return Err(AppError::bad_request("select at most 1000 items"));
            }
            let mut selected = Vec::new();
            for item_id in item_ids {
                if let Some(item) = state
                    .db
                    .share_item(share.id, item_id)
                    .await
                    .map_err(AppError::internal)?
                {
                    selected.push(item);
                }
            }
            selected
        };
        let mut selected = Vec::new();
        for item in items {
            if item.is_dir {
                continue;
            }
            let Ok(resolved) = resolve_share_item(state, share, &item).await else {
                continue;
            };
            selected.push(ZipTarget {
                resolved,
                name: Some(item.display_name),
            });
        }
        if selected.is_empty() {
            return Err(AppError::NotFound);
        }
        return Ok((selected, "files.zip".to_owned()));
    }

    if !share.is_dir {
        return Ok((
            vec![ZipTarget {
                resolved: resolve_local_share_file(state, share).await?,
                name: None,
            }],
            resolved_filename(share, ""),
        ));
    }
    let candidates: Vec<String> = if paths.is_empty() {
        vec![path.unwrap_or_default()]
    } else {
        paths
    };
    if candidates.len() > 1000 {
        return Err(AppError::bad_request("select at most 1000 paths"));
    }
    let filename = if candidates.len() == 1 {
        resolved_filename(share, &candidates[0])
    } else {
        "filehub.zip".to_owned()
    };
    let mut selected = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        ensure_public_path(share, &candidate)?;
        let resolved = resolve_share_path(state, share, &candidate).await?;
        if !resolved.absolute.exists() {
            return Err(AppError::NotFound);
        }
        selected.push(ZipTarget {
            resolved,
            name: None,
        });
    }
    Ok((selected, filename))
}

async fn collect_public_zip_entries(
    state: &Arc<AppState>,
    share: &Share,
    selected: Vec<ZipTarget>,
) -> Result<Vec<fsops::ZipEntry>, AppError> {
    let settings = state.settings();
    let max_bytes = settings.settings.downloads.zip_max_bytes;
    let max_files = settings.settings.downloads.zip_max_files;
    let skip_hidden = !share_root_is_hidden(share);
    tokio::task::spawn_blocking(move || {
        let mut entries = Vec::new();
        let mut total_bytes = 0_u64;
        for target in selected {
            if let Some(name) = target.name {
                fsops::collect_zip_named(
                    &target.resolved.absolute,
                    &name,
                    &mut entries,
                    &mut total_bytes,
                    max_bytes,
                    max_files,
                    skip_hidden,
                )?;
            } else {
                fsops::collect_zip_path(
                    &target.resolved,
                    &mut entries,
                    &mut total_bytes,
                    max_bytes,
                    max_files,
                    skip_hidden,
                )?;
            }
        }
        Ok::<_, AppError>(entries)
    })
    .await
    .map_err(|error| AppError::internal(anyhow::anyhow!("share zip task failed: {error}")))?
}

#[allow(clippy::too_many_arguments)]
async fn public_zip_response(
    state: Arc<AppState>,
    headers: &HeaderMap,
    token: String,
    path: Option<String>,
    paths: Vec<String>,
    item_ids: Vec<i64>,
    ticket: Option<String>,
) -> Result<Response, AppError> {
    let share = load_public_share(&state, &token).await?;
    let creator = state
        .db
        .find_user_by_id(share.creator_id)
        .await
        .map_err(AppError::internal)?;
    let Some(creator) = creator else {
        return Err(AppError::Forbidden);
    };
    let capabilities = crate::capabilities::load(&state, &creator).await?;
    if !capabilities.zip {
        return Err(AppError::Forbidden);
    }
    require_ticket(&state, &share, headers, ticket.as_deref())?;
    check_public_rate(&state, &share, headers)?;
    if let Some((root, base)) = remote_share_source(&state, &share).await? {
        if !item_ids.is_empty() {
            return Err(AppError::bad_request(
                "remote share collections are not supported",
            ));
        }
        let candidates: Vec<String> = if paths.is_empty() {
            vec![path.unwrap_or_default()]
        } else {
            paths
        };
        if candidates.len() > 1000 {
            return Err(AppError::bad_request("select at most 1000 paths"));
        }
        let mut mapped = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            ensure_public_path(&share, &candidate)?;
            mapped.push(share_remote_path(&base, &candidate)?);
        }
        return crate::federation::proxy::zip_stream(
            &state,
            share.creator_id,
            &root,
            &mapped,
            None,
        )
        .await;
    }
    let (selected, filename) = resolve_zip_selection(&state, &share, path, paths, item_ids).await?;
    let entries = collect_public_zip_entries(&state, &share, selected).await?;
    let activity = json!({
        "id": share.id,
        "name": filename,
        "path": filename,
        "items": entries.len(),
        "bytes": entries.iter().map(|entry| entry.size).sum::<u64>(),
        "zip": true,
    });
    state
        .events
        .publish("share.downloaded", Some(share.creator_id), activity.clone());
    state
        .events
        .publish_share("share.downloaded", share.id, activity);
    crate::files::zip_response(&state, entries, &filename)
}

pub async fn zip(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(token): AxumPath<String>,
    Json(request): Json<PublicZipRequest>,
) -> Result<Response, AppError> {
    public_zip_response(
        state,
        &headers,
        token,
        request.path,
        request.paths.unwrap_or_default(),
        request.item_ids.unwrap_or_default(),
        request.ticket,
    )
    .await
}

fn form_value(raw: &str) -> String {
    percent_encoding::percent_decode_str(&raw.replace('+', " "))
        .decode_utf8_lossy()
        .into_owned()
}

/// Browsers serialize repeated form fields as repeated keys. `serde_urlencoded`
/// cannot turn those into a `Vec`, so parse the pairs directly.
fn parse_zip_form(body: &[u8]) -> Result<PublicZipForm, AppError> {
    let text = std::str::from_utf8(body).map_err(|_| AppError::bad_request("invalid form body"))?;
    let mut form = PublicZipForm {
        path: None,
        paths: Vec::new(),
        item_ids: Vec::new(),
        ticket: None,
    };
    for pair in text.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = form_value(key);
        let value = form_value(value);
        match key.as_str() {
            "path" => form.path = Some(value),
            "paths" => form.paths.push(value),
            "item_ids" => {
                let id = value
                    .parse::<i64>()
                    .map_err(|_| AppError::bad_request("invalid item id"))?;
                form.item_ids.push(id);
            }
            "ticket" if !value.is_empty() => form.ticket = Some(value),
            _ => {}
        }
    }
    Ok(form)
}

pub async fn zip_form(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(token): AxumPath<String>,
    body: Bytes,
) -> Result<Response, AppError> {
    let request = parse_zip_form(&body)?;
    public_zip_response(
        state,
        &headers,
        token,
        request.path,
        request.paths,
        request.item_ids,
        request.ticket,
    )
    .await
}

pub async fn zip_preflight(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(token): AxumPath<String>,
    Json(request): Json<PublicZipRequest>,
) -> Result<Json<Value>, AppError> {
    let share = load_public_share(&state, &token).await?;
    let creator = state
        .db
        .find_user_by_id(share.creator_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::Forbidden)?;
    let capabilities = crate::capabilities::load(&state, &creator).await?;
    if !capabilities.zip {
        return Ok(Json(json!({
            "allowed": false,
            "files": 0,
            "bytes": 0,
            "max_bytes": state.settings().settings.downloads.zip_max_bytes,
            "max_files": state.settings().settings.downloads.zip_max_files,
            "message": "zip is disabled for the share owner",
        })));
    }
    require_ticket(&state, &share, &headers, request.ticket.as_deref())?;
    check_public_rate(&state, &share, &headers)?;
    if let Some((root, base)) = remote_share_source(&state, &share).await? {
        let mount = state
            .db
            .federation_mount_by_root(root.id, share.creator_id)
            .await
            .map_err(AppError::internal)?
            .ok_or(AppError::GrantRevoked)?;
        let candidates: Vec<String> = request
            .paths
            .as_ref()
            .filter(|paths| !paths.is_empty())
            .cloned()
            .unwrap_or_else(|| vec![request.path.clone().unwrap_or_default()]);
        for candidate in &candidates {
            let _ = share_remote_path(&base, candidate)?;
        }
        let allowed = zip_stream_supported(&mount);
        return Ok(Json(json!({
            "allowed": allowed,
            "files": 0,
            "bytes": 0,
            "max_bytes": state.settings().settings.downloads.zip_max_bytes,
            "max_files": state.settings().settings.downloads.zip_max_files,
            "message": if allowed { "" } else { "上游版本不支持流式 ZIP" },
        })));
    }
    let (selected, _filename) = resolve_zip_selection(
        &state,
        &share,
        request.path,
        request.paths.unwrap_or_default(),
        request.item_ids.unwrap_or_default(),
    )
    .await?;
    let settings = state.settings();
    let max_bytes = settings.settings.downloads.zip_max_bytes;
    let max_files = settings.settings.downloads.zip_max_files;
    let skip_hidden = !share_root_is_hidden(&share);
    let outcome = tokio::task::spawn_blocking(move || {
        let mut entries = Vec::new();
        let mut total_bytes = 0_u64;
        for target in selected {
            let result = if let Some(name) = target.name {
                fsops::collect_zip_named(
                    &target.resolved.absolute,
                    &name,
                    &mut entries,
                    &mut total_bytes,
                    max_bytes,
                    max_files,
                    skip_hidden,
                )
            } else {
                fsops::collect_zip_path(
                    &target.resolved,
                    &mut entries,
                    &mut total_bytes,
                    max_bytes,
                    max_files,
                    skip_hidden,
                )
            };
            match result {
                Ok(()) => {}
                Err(AppError::TooLarge(message)) => return Err(message),
                Err(error) => return Err(error.to_string()),
            }
        }
        Ok((true, entries.len() as u64, total_bytes))
    })
    .await
    .map_err(|err| AppError::internal(anyhow::anyhow!("share zip preflight failed: {err}")))?;
    match outcome {
        Ok((allowed, files, bytes)) => Ok(Json(json!({
            "allowed": allowed,
            "files": files,
            "bytes": bytes,
            "max_bytes": max_bytes,
            "max_files": max_files,
        }))),
        Err(message) => Ok(Json(json!({
            "allowed": false,
            "message": message,
            "max_bytes": max_bytes,
            "max_files": max_files,
        }))),
    }
}

fn resolved_filename(share: &Share, path: &str) -> String {
    if path.is_empty() {
        return format!("{}.zip", share_name(share));
    }
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| format!("{name}.zip"))
        .unwrap_or_else(|| "filehub.zip".to_owned())
}

async fn load_public_share(state: &Arc<AppState>, token: &str) -> Result<Share, AppError> {
    let share = if let Some((id, nonce, signature)) = parse_derived_share_token(token) {
        let secret = state
            .db
            .share_token_secret()
            .await
            .map_err(AppError::internal)?;
        let expected = share_token_signature(&secret, id, nonce)
            .ok_or_else(|| AppError::internal(anyhow::anyhow!("share token derivation failed")))?;
        if !auth::constant_time_eq(&expected, signature) {
            return Err(AppError::NotFound);
        }
        let share = state
            .db
            .find_share_by_id(id)
            .await
            .map_err(AppError::internal)?
            .ok_or(AppError::NotFound)?;
        if share.token_nonce != nonce {
            return Err(AppError::NotFound);
        }
        share
    } else {
        let hash = auth::sha256_hex(token);
        state
            .db
            .find_share_by_hash(&hash)
            .await
            .map_err(AppError::internal)?
            .ok_or(AppError::NotFound)?
    };
    if share.revoked {
        return Err(AppError::ShareRevoked);
    }
    if share
        .expires_at
        .is_some_and(|expires| expires <= unix_now())
    {
        return Err(AppError::ShareExpired);
    }
    Ok(share)
}

fn check_public_rate(
    state: &Arc<AppState>,
    share: &Share,
    headers: &HeaderMap,
) -> Result<(), AppError> {
    let limit = state
        .settings()
        .settings
        .security
        .public_rate_limit_per_minute;
    if limit == 0 {
        return Ok(());
    }
    let ip = auth::client_ip(headers).unwrap_or_else(|| "unknown".to_owned());
    let key = format!("share:{}:{ip}", share.id);
    if state.public_rate.allow(&key, limit, 60) {
        Ok(())
    } else {
        Err(AppError::TooManyRequests)
    }
}

fn require_ticket(
    state: &Arc<AppState>,
    share: &Share,
    headers: &HeaderMap,
    query_ticket: Option<&str>,
) -> Result<(), AppError> {
    if share.password_hash.is_none() {
        return Ok(());
    }
    let ticket = headers
        .get("x-share-ticket")
        .and_then(|value| value.to_str().ok())
        .or(query_ticket)
        .ok_or(AppError::Unauthorized)?;
    let tickets = state.share_tickets.lock();
    let valid = tickets
        .get(ticket)
        .is_some_and(|value| value.share_id == share.id && value.expires_at > unix_now());
    if valid {
        Ok(())
    } else {
        Err(AppError::Unauthorized)
    }
}

async fn share_view(
    state: &Arc<AppState>,
    share: &Share,
) -> Result<(String, bool, bool), AppError> {
    if let Some((root, base)) = remote_share_source(state, share).await? {
        let name = if base.is_empty() {
            root.alias
        } else {
            Path::new(&base)
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
                .unwrap_or(root.alias)
        };
        let upstream_writable = state
            .db
            .federation_mount_by_root(root.id, share.creator_id)
            .await
            .map_err(AppError::internal)?
            .is_some_and(|mount| mount.mode == "rw" && !root.read_only);
        return Ok((name, true, upstream_writable));
    }
    Ok((share_name(share), false, true))
}

async fn share_display_name(state: &Arc<AppState>, share: &Share) -> Result<String, AppError> {
    Ok(share_view(state, share).await?.0)
}

fn zip_stream_supported(mount: &crate::federation::db::FederationMount) -> bool {
    serde_json::from_str::<Vec<String>>(&mount.capabilities)
        .unwrap_or_default()
        .iter()
        .any(|value| value == "zip-stream")
}

fn share_name(share: &Share) -> String {
    Path::new(&share.real_path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file")
        .to_owned()
}

fn share_root_is_hidden(share: &Share) -> bool {
    Path::new(&share.real_path)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with('.'))
}

fn ensure_public_path(share: &Share, path: &str) -> Result<(), AppError> {
    if share_root_is_hidden(share) {
        return Ok(());
    }
    if path
        .split(['/', '\\'])
        .any(|part| part.starts_with('.') && part != "." && part != "..")
    {
        return Err(AppError::NotFound);
    }
    Ok(())
}

fn join_share_path(base: &str, path: &str) -> String {
    let base = base.trim_matches('/');
    let path = path.trim_matches('/');
    match (base.is_empty(), path.is_empty()) {
        (true, _) => path.to_owned(),
        (false, true) => base.to_owned(),
        (false, false) => format!("{base}/{path}"),
    }
}

async fn resolve_share_path(
    state: &Arc<AppState>,
    share: &Share,
    path: &str,
) -> Result<pathresolver::ResolvedPath, AppError> {
    let (root, base) = local_share_source(state, share)
        .await?
        .ok_or(AppError::NotFound)?;
    let combined = join_share_path(&base, path);
    let resolved =
        crate::authz::resolve(state, share.creator_id, root.id, &combined, false).await?;
    let share_root = std::fs::canonicalize(&share.real_path).map_err(crate::fsops::io_error)?;
    if !crate::platform::path_within(&resolved.absolute, &share_root)
        || !crate::platform::path_within(&resolved.entry_path, &share_root)
    {
        return Err(AppError::invalid_path("path escapes the shared directory"));
    }
    if !share_root_is_hidden(share) {
        for candidate in [&resolved.absolute, &resolved.entry_path] {
            let relative = candidate
                .strip_prefix(&share_root)
                .map_err(|_| AppError::invalid_path("path escapes the shared directory"))?;
            if relative.components().any(|component| {
                let part = component.as_os_str().to_string_lossy();
                part.starts_with('.') && part != "." && part != ".."
            }) {
                return Err(AppError::NotFound);
            }
        }
    }
    Ok(resolved)
}

async fn resolve_local_share_file(
    state: &Arc<AppState>,
    share: &Share,
) -> Result<pathresolver::ResolvedPath, AppError> {
    let (root, base) = local_share_source(state, share)
        .await?
        .ok_or(AppError::NotFound)?;
    let resolved = crate::authz::resolve(state, share.creator_id, root.id, &base, false).await?;
    if resolved.absolute.is_dir() {
        return Err(AppError::NotFound);
    }
    if !share_root_is_hidden(share) {
        let share_root = std::fs::canonicalize(&share.real_path).map_err(crate::fsops::io_error)?;
        for candidate in [&resolved.absolute, &resolved.entry_path] {
            if let Ok(relative) = candidate.strip_prefix(&share_root)
                && relative.components().any(|component| {
                    let part = component.as_os_str().to_string_lossy();
                    part.starts_with('.') && part != "." && part != ".."
                })
            {
                return Err(AppError::NotFound);
            }
        }
    }
    Ok(resolved)
}

async fn resolve_share_item(
    state: &Arc<AppState>,
    share: &Share,
    item: &crate::db::ShareItem,
) -> Result<pathresolver::ResolvedPath, AppError> {
    let (root_id, relative) = if let Some(root_id) = item.root_id {
        (root_id, item.relative_path.clone())
    } else {
        let roots = state
            .db
            .list_roots(share.creator_id)
            .await
            .map_err(AppError::internal)?;
        let path = Path::new(&item.real_path);
        let root = roots
            .into_iter()
            .filter(|root| !root.is_remote())
            .filter(|root| crate::platform::path_within(path, Path::new(&root.real_path)))
            .max_by_key(|root| root.real_path.len())
            .ok_or(AppError::NotFound)?;
        let relative = path
            .strip_prefix(&root.real_path)
            .ok()
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        (root.id, relative)
    };
    let resolved =
        crate::authz::resolve(state, share.creator_id, root_id, &relative, false).await?;
    if resolved.absolute.is_dir() {
        return Err(AppError::NotFound);
    }
    Ok(resolved)
}

async fn filter_public_share_entries(
    state: &Arc<AppState>,
    share: &Share,
    dir: &pathresolver::ResolvedPath,
    entries: Vec<fsops::Entry>,
) -> Vec<fsops::Entry> {
    let hidden_root = share_root_is_hidden(share);
    let share_root = match std::fs::canonicalize(&share.real_path) {
        Ok(path) => path,
        Err(_) => return Vec::new(),
    };
    let mut kept = Vec::with_capacity(entries.len());
    for mut entry in entries {
        if !hidden_root && entry.name.starts_with('.') {
            continue;
        }
        if entry.is_symlink {
            let child = join_share_path(&dir.relative, &entry.name);
            let Ok(resolved) =
                crate::authz::resolve(state, share.creator_id, dir.root.id, &child, false).await
            else {
                continue;
            };
            if !crate::platform::path_within(&resolved.absolute, &share_root) {
                continue;
            }
            if !hidden_root {
                let hidden_target = resolved
                    .absolute
                    .strip_prefix(&share_root)
                    .ok()
                    .is_some_and(|relative| {
                        relative.components().any(|component| {
                            component.as_os_str().to_string_lossy().starts_with('.')
                        })
                    });
                if hidden_target {
                    continue;
                }
            }
            entry.symlink_target = None;
        }
        kept.push(entry);
    }
    kept
}

fn share_json(share: &Share, name: &str, remote: bool, upstream_writable: bool) -> Value {
    json!({
        "id": share.id,
        "name": name,
        "remote": remote,
        "upstream_writable": upstream_writable,
        "real_path": share.real_path,
        "is_dir": share.is_dir,
        "has_password": share.password_hash.is_some(),
        "expires_at": share.expires_at,
        "expired": share.expires_at.is_some_and(|expires| expires <= unix_now()),
        "read_only": share.read_only,
        "revoked": share.revoked,
        "created_at": share.created_at,
        "visit_count": share.visit_count,
        "kind": share.kind,
        "item_count": share.item_count,
    })
}

async fn load_root(state: &Arc<AppState>, user_id: i64, root_id: i64) -> Result<Root, AppError> {
    state
        .db
        .find_root(root_id, user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)
}

async fn audit(state: &Arc<AppState>, user_id: i64, action: &str, path: &str, headers: &HeaderMap) {
    state
        .enqueue_audit(crate::db::AuditRecord {
            user_id: Some(user_id),
            action: action.to_owned(),
            path: Some(path.to_owned()),
            detail: None,
            ip: auth::client_ip(headers),
        })
        .await;
}

#[cfg(test)]
mod token_tests {
    use super::{derive_share_token, parse_derived_share_token, share_token_signature};

    #[test]
    fn derives_verifiable_tokens() {
        let token = derive_share_token("secret", 7, 0).expect("token");
        assert!(token.starts_with("sh2_7_0_"));
        let (id, nonce, signature) = parse_derived_share_token(&token).expect("parse");
        assert_eq!((id, nonce), (7, 0));
        assert_eq!(
            share_token_signature("secret", id, nonce).as_deref(),
            Some(signature)
        );
        assert_ne!(
            share_token_signature("secret", 7, 1).as_deref(),
            Some(signature)
        );
        assert_ne!(
            share_token_signature("other", 7, 0).as_deref(),
            Some(signature)
        );
    }

    #[test]
    fn rejects_legacy_and_malformed_tokens() {
        assert!(parse_derived_share_token("sh_abcdefghijkl").is_none());
        assert!(parse_derived_share_token("sh2_7_0_short").is_none());
        assert!(parse_derived_share_token("sh2_x_0_00").is_none());
        assert!(parse_derived_share_token("sh2_7_0_00_extra").is_none());
    }
}
