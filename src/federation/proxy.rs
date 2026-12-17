use std::sync::Arc;

use futures_util::StreamExt;

use axum::Json;
use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use serde_json::{Value, json};

use crate::db::Root;
use crate::error::AppError;
use crate::federation::client::PeerSearch;
use crate::federation::mounts::{client_for_root, client_for_write};
use crate::state::AppState;

#[allow(clippy::too_many_arguments)]
pub async fn list(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    path: Option<&str>,
    cursor: Option<&str>,
    limit: Option<usize>,
    sort: Option<&str>,
    order: Option<&str>,
    force_fresh: bool,
) -> Result<Json<Value>, AppError> {
    let (client, mount) = client_for_root(state, user_id, root.id).await?;
    let bypass_cache = force_fresh || mount.chain_depth > 0;
    let path_text = path.unwrap_or("");
    let sort_text = sort.unwrap_or("name");
    let order_text = order.unwrap_or("asc");
    let limit_value = limit.unwrap_or(200);
    // Only the first page is cached. A cursor identifies a later slice of the
    // same directory, so serving a cached first page for it duplicates rows.
    let key = (
        root.id,
        path_text.to_owned(),
        sort_text.to_owned(),
        order_text.to_owned(),
        limit_value,
    );
    let revalidate = state
        .settings()
        .settings
        .federation
        .revalidate_seconds
        .max(1);
    let now = crate::db::unix_now();
    let cached = if !bypass_cache && cursor.is_none() {
        let cached = state.federation_cache.lock().get(&key).cloned();
        // An empty cached page is worse than no cache: it flashes an empty
        // folder until the background revalidation finishes.
        cached.filter(|(_, value)| {
            value
                .get("entries")
                .and_then(Value::as_array)
                .is_some_and(|entries| !entries.is_empty())
        })
    } else {
        None
    };
    if let Some((at, value)) = cached {
        if now.saturating_sub(at) < revalidate {
            sync_mode(state, &mount, &value).await;
            return Ok(render_list(root, &mount, &value, path_text));
        }
        let state_clone = Arc::clone(state);
        let client_clone = Arc::clone(&client);
        let grant = mount.grant_id;
        let key_clone = key.clone();
        let path_owned = key.1.clone();
        let sort_owned = key.2.clone();
        let order_owned = key.3.clone();
        tokio::spawn(async move {
            if let Ok(value) = client_clone
                .list(
                    grant,
                    &path_owned,
                    None,
                    limit_value,
                    &sort_owned,
                    &order_owned,
                )
                .await
            {
                store_cache(&state_clone, key_clone, value);
            } else {
                mark_stale(&state_clone, &key_clone);
            }
        });
        return Ok(render_list(root, &mount, &value, path_text));
    }
    let value = match client
        .list(
            mount.grant_id,
            path_text,
            cursor,
            limit_value,
            sort_text,
            order_text,
        )
        .await
    {
        Ok(value) => value,
        Err(error) => {
            mark_mount_error(state, &mount, &error).await;
            return Err(error.into_app());
        }
    };
    sync_mode(state, &mount, &value).await;
    if cursor.is_none() && !bypass_cache {
        store_cache(state, key, value.clone());
    }
    Ok(render_list(root, &mount, &value, path_text))
}

async fn sync_mode(
    state: &Arc<AppState>,
    mount: &crate::federation::db::FederationMount,
    value: &Value,
) {
    let Some(read_only) = value.get("read_only").and_then(Value::as_bool) else {
        return;
    };
    let mode = if read_only { "ro" } else { "rw" };
    if let Ok(Some(change)) = state
        .db
        .federation_apply_upstream_mode(mount.id, mount.user_id, mode)
        .await
    {
        crate::federation::mounts::notify_mode_downgrades(state, mount.user_id, &change);
        if change.mode_changed
            || !change.downgraded_grants.is_empty()
            || !change.downgraded_shares.is_empty()
        {
            invalidate_root(state, mount.root_id);
            state.events.publish(
                "roots.changed",
                Some(mount.user_id),
                serde_json::json!({ "user_id": mount.user_id, "root_id": mount.root_id }),
            );
        }
    }
}

fn cached_entry_count(value: &Value) -> usize {
    value
        .get("entries")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0)
}

fn store_cache(state: &Arc<AppState>, key: crate::state::FederationCacheKey, value: Value) {
    let max_entries = state.settings().settings.federation.cache_entries.max(100);
    let entries = cached_entry_count(&value);
    if entries > 2000 {
        return;
    }
    let mut cache = state.federation_cache.lock();
    cache.insert(key, (crate::db::unix_now(), value));
    let mut counts: Vec<(crate::state::FederationCacheKey, i64, usize)> = cache
        .iter()
        .map(|(key, (at, value))| (key.clone(), *at, cached_entry_count(value)))
        .collect();
    let mut total: usize = counts.iter().map(|(_, _, count)| *count).sum();
    if total <= max_entries {
        return;
    }
    // Prune oldest first using the entry counts already computed above; the
    // previous implementation re-summed the whole cache after every removal.
    counts.sort_by_key(|(_, at, _)| *at);
    for (key, _, count) in counts {
        if total <= max_entries {
            break;
        }
        if cache.remove(&key).is_some() {
            total = total.saturating_sub(count);
        }
    }
}

fn mark_stale(state: &Arc<AppState>, key: &crate::state::FederationCacheKey) {
    let mut cache = state.federation_cache.lock();
    if let Some((_, value)) = cache.get_mut(key)
        && let Some(object) = value.as_object_mut()
    {
        object.insert("stale".to_owned(), json!(true));
    }
}

fn render_list(
    root: &Root,
    mount: &crate::federation::db::FederationMount,
    value: &Value,
    path: &str,
) -> Json<Value> {
    let mut entries = value.get("entries").cloned().unwrap_or(json!([]));
    if let Some(array) = entries.as_array_mut() {
        array.retain(|entry| {
            entry.get("is_symlink").and_then(Value::as_bool) != Some(true)
                || entry.get("symlink_state").and_then(Value::as_str) == Some("ok")
        });
        for entry in array {
            if let Some(object) = entry.as_object_mut() {
                object.entry("is_symlink").or_insert(json!(false));
                object.entry("created_at").or_insert(json!(0));
                if object.get("is_symlink").and_then(Value::as_bool) != Some(true) {
                    object.entry("symlink_state").or_insert(Value::Null);
                    object.entry("symlink_target").or_insert(Value::Null);
                }
            }
        }
    }
    let total = value
        .get("total")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| {
            entries
                .as_array()
                .map(|items| items.len() as u64)
                .unwrap_or(0)
        });
    let read_only = mount.mode != "rw"
        || root.read_only
        || value
            .get("read_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    if read_only && let Some(array) = entries.as_array_mut() {
        for entry in array {
            if let Some(object) = entry.as_object_mut() {
                object.insert("writable".to_owned(), json!(false));
                object.insert("can_delete".to_owned(), json!(false));
            }
        }
    }
    Json(json!({
        "root": {
            "id": root.id,
            "alias": root.alias,
            "read_only": read_only,
            "kind": root.kind,
            "mount_id": root.mount_id,
        },
        "path": path,
        "entries": entries,
        "next_cursor": value.get("next_cursor").cloned().unwrap_or(Value::Null),
        "stale": value.get("stale").and_then(Value::as_bool).unwrap_or(false),
        "total": total,
        "read_only": read_only,
        "read_only_reason": if read_only { json!("policy") } else { Value::Null },
        "root_id": root.id,
        "root_alias": root.alias,
    }))
}

pub(crate) fn invalidate_root(state: &Arc<AppState>, root_id: i64) {
    state
        .federation_cache
        .lock()
        .retain(|key, _| key.0 != root_id);
    state
        .federation_dir_sizes
        .lock()
        .retain(|key, _| key.0 != root_id);
}

pub async fn stat(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    path: &str,
) -> Result<Json<Value>, AppError> {
    let (client, mount) = client_for_root(state, user_id, root.id).await?;
    let mut value = client
        .stat(mount.grant_id, path)
        .await
        .map_err(|error| error.into_app())?;
    if mount.mode != "rw" || root.read_only {
        value["read_only"] = json!(true);
        value["writable"] = json!(false);
        value["can_delete"] = json!(false);
    }
    Ok(Json(value))
}

pub async fn zip_stream(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    paths: &[String],
    name: Option<&str>,
) -> Result<Response, AppError> {
    let (client, mount) = client_for_root(state, user_id, root.id).await?;
    let capabilities: Vec<String> = serde_json::from_str(&mount.capabilities).unwrap_or_default();
    if !capabilities.iter().any(|value| value == "zip-stream") {
        return Err(AppError::RemoteUnsupported);
    }
    let limit = state.settings().settings.federation.stream_concurrency;
    let semaphore = state.federation_stream_semaphore(mount.id, limit);
    let permit = semaphore
        .try_acquire_owned()
        .map_err(|_| AppError::TooManyRequests)?;
    let response = match client.zip(mount.grant_id, paths, name).await {
        Ok(response) => response,
        Err(error) => {
            mark_mount_error(state, &mount, &error).await;
            return Err(error.into_app());
        }
    };
    let status =
        StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut builder = Response::builder().status(status);
    for header_name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_DISPOSITION,
        header::CACHE_CONTROL,
    ] {
        if let Some(value) = response.headers().get(&header_name) {
            builder = builder.header(header_name, value);
        }
    }
    let stream = response.bytes_stream().map(move |item| {
        let _permit = &permit;
        item
    });
    builder
        .body(Body::from_stream(stream))
        .map_err(|error| AppError::internal(anyhow::anyhow!(error)))
}

pub async fn download(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    path: &str,
    inline: bool,
    headers: &HeaderMap,
) -> Result<Response, AppError> {
    let (client, mount) = client_for_root(state, user_id, root.id).await?;
    let limit = state.settings().settings.federation.stream_concurrency;
    let semaphore = state.federation_stream_semaphore(mount.id, limit);
    let permit = semaphore
        .try_acquire_owned()
        .map_err(|_| AppError::TooManyRequests)?;
    let response = match client.download(mount.grant_id, path, inline, headers).await {
        Ok(response) => response,
        Err(error) => {
            mark_mount_error(state, &mount, &error).await;
            return Err(error.into_app());
        }
    };
    let status =
        StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut builder = Response::builder().status(status);
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ETAG,
        header::ACCEPT_RANGES,
        header::CONTENT_DISPOSITION,
        header::LAST_MODIFIED,
        header::CACHE_CONTROL,
    ] {
        if let Some(value) = response.headers().get(&name) {
            builder = builder.header(name, value);
        }
    }
    let stream = response.bytes_stream().map(move |item| {
        let _permit = &permit;
        item
    });
    builder
        .body(Body::from_stream(stream))
        .map_err(|error| AppError::internal(anyhow::anyhow!(error)))
}

pub(crate) async fn mark_mount_error(
    state: &Arc<AppState>,
    mount: &crate::federation::db::FederationMount,
    error: &crate::federation::client::PeerError,
) {
    let code = match error.code.as_str() {
        "TOKEN_REVOKED" | "TOKEN_EXPIRED" => "TOKEN_REVOKED",
        "GRANT_REVOKED" => "GRANT_REVOKED",
        // A single failed request (timeout, reset, busy peer) must not flip the
        // whole mount offline: doing that hid every remote root from the list
        // after one slow directory scan. The health loop owns online state.
        "PEER_UNREACHABLE" => return,
        _ => return,
    };
    let _ = state
        .db
        .federation_update_mount_state(mount.id, false, Some(&error.message), Some(code))
        .await;
}

pub(crate) async fn audit_remote(
    state: &Arc<AppState>,
    user_id: i64,
    action: &str,
    path: Option<&str>,
    detail: Option<String>,
) {
    state
        .enqueue_audit(crate::db::AuditRecord {
            user_id: Some(user_id),
            action: action.to_owned(),
            path: path.map(str::to_owned),
            detail,
            ip: None,
        })
        .await;
}

fn join_path(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

pub async fn mkdir(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    path: &str,
    name: &str,
) -> Result<Json<Value>, AppError> {
    let (client, mount) = client_for_write(state, user_id, root.id).await?;
    let target = join_path(path, name);
    let value = client
        .write(
            "POST",
            "/mkdir",
            &json!({ "grant": mount.grant_id, "path": target }),
        )
        .await
        .map_err(|error| error.into_app())?;
    invalidate_root(state, root.id);
    audit_remote(state, user_id, "mkdir", Some(&target), None).await;
    Ok(Json(value))
}

pub async fn touch(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    path: &str,
    name: &str,
) -> Result<Json<Value>, AppError> {
    let (client, mount) = client_for_write(state, user_id, root.id).await?;
    let target = join_path(path, name);
    let value = client
        .write(
            "POST",
            "/touch",
            &json!({ "grant": mount.grant_id, "path": target }),
        )
        .await
        .map_err(|error| error.into_app())?;
    invalidate_root(state, root.id);
    audit_remote(state, user_id, "touch", Some(&target), None).await;
    Ok(Json(value))
}

pub async fn rename(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    path: &str,
    name: &str,
) -> Result<Json<Value>, AppError> {
    let (client, mount) = client_for_write(state, user_id, root.id).await?;
    let value = client
        .write(
            "POST",
            "/rename",
            &json!({ "grant": mount.grant_id, "path": path, "name": name }),
        )
        .await
        .map_err(|error| error.into_app())?;
    invalidate_root(state, root.id);
    audit_remote(state, user_id, "rename", Some(path), None).await;
    Ok(Json(value))
}

pub async fn delete_many(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    paths: &[String],
) -> Result<Value, AppError> {
    let (client, mount) = client_for_write(state, user_id, root.id).await?;
    let value = client
        .write(
            "POST",
            "/delete",
            &json!({ "grant": mount.grant_id, "paths": paths }),
        )
        .await
        .map_err(|error| error.into_app())?;
    invalidate_root(state, root.id);
    audit_remote(
        state,
        user_id,
        "delete",
        None,
        Some(format!("items={}", paths.len())),
    )
    .await;
    Ok(value)
}

#[allow(clippy::too_many_arguments)]
pub async fn copy(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    paths: &[String],
    dest: &str,
    overwrite: bool,
    preserve_mtime: bool,
) -> Result<Json<Value>, AppError> {
    let (client, mount) = client_for_write(state, user_id, root.id).await?;
    let value = client
        .write(
            "POST",
            "/copy",
            &json!({
                "grant": mount.grant_id,
                "paths": paths,
                "dest": dest,
                "overwrite": overwrite,
                "preserve_mtime": preserve_mtime,
            }),
        )
        .await
        .map_err(|error| error.into_app())?;
    invalidate_root(state, root.id);
    audit_remote(state, user_id, "copy", Some(dest), None).await;
    Ok(Json(value))
}

#[allow(clippy::too_many_arguments)]
pub async fn move_items(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    paths: &[String],
    dest: &str,
    overwrite: bool,
    preserve_mtime: bool,
) -> Result<Json<Value>, AppError> {
    let (client, mount) = client_for_write(state, user_id, root.id).await?;
    let value = client
        .write(
            "POST",
            "/move",
            &json!({
                "grant": mount.grant_id,
                "paths": paths,
                "dest": dest,
                "overwrite": overwrite,
                "preserve_mtime": preserve_mtime,
            }),
        )
        .await
        .map_err(|error| error.into_app())?;
    invalidate_root(state, root.id);
    audit_remote(state, user_id, "move", Some(dest), None).await;
    Ok(Json(value))
}

pub async fn set_mtime(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    path: &str,
    mtime: i64,
) -> Result<Json<Value>, AppError> {
    let (client, mount) = client_for_write(state, user_id, root.id).await?;
    let value = client
        .set_mtime(mount.grant_id, path, mtime)
        .await
        .map_err(|error| error.into_app())?;
    Ok(Json(value))
}

#[allow(clippy::too_many_arguments)]
pub async fn create_upload(
    state: &Arc<AppState>,
    user_id: i64,
    token_id: Option<i64>,
    root: &Root,
    dir: &str,
    local_dir: &str,
    filename: &str,
    total_size: i64,
    chunk_size: i64,
    if_match: Option<&str>,
    if_none_match: Option<&str>,
    mtime: Option<i64>,
) -> Result<Json<Value>, AppError> {
    let (client, mount) = client_for_write(state, user_id, root.id).await?;
    let value = client
        .create_upload(
            mount.grant_id,
            dir,
            filename,
            total_size,
            chunk_size,
            if_match,
            if_none_match,
            mtime,
        )
        .await
        .map_err(|error| error.into_app())?;
    let peer_id = value
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::internal(anyhow::anyhow!("peer did not return an upload id")))?
        .to_owned();
    let chunk_size = value
        .get("chunk_size")
        .and_then(Value::as_i64)
        .unwrap_or(chunk_size);
    let chunks = (total_size + chunk_size - 1) / chunk_size;
    let local_id = format!("up_{}", crate::auth::random_token(16));
    let now = crate::db::unix_now();
    let ttl = state.settings().settings.uploads.session_ttl_hours as i64;
    let upload = crate::db::UploadSession {
        id: local_id.clone(),
        user_id,
        root_id: root.id,
        dir_path: local_dir.to_owned(),
        filename: filename.to_owned(),
        total_size,
        chunk_size,
        received: 0,
        chunk_bitmap: vec![0; ((chunks + 7) / 8) as usize],
        temp_path: String::new(),
        sha256: None,
        verify: "auto".to_owned(),
        hash_status: None,
        hash_error: None,
        verified_at: None,
        expires_at: now + ttl.saturating_mul(3600),
        created_at: now,
        updated_at: now,
        remote_upload_id: Some(peer_id),
        if_match: None,
        if_none_match: None,
        token_id,
        mtime,
    };
    state
        .db
        .insert_upload(&upload)
        .await
        .map_err(AppError::internal)?;
    Ok(Json(json!({
        "upload_id": local_id,
        "chunk_size": chunk_size,
        "chunks": chunks,
        "expires_at": upload.expires_at,
    })))
}

#[allow(clippy::too_many_arguments)]
pub async fn create_stream_upload(
    state: &Arc<AppState>,
    user_id: i64,
    token_id: Option<i64>,
    root: &Root,
    dir: &str,
    local_dir: &str,
    filename: &str,
    total_size: i64,
    if_match: Option<&str>,
    if_none_match: Option<&str>,
    mtime: Option<i64>,
) -> Result<Json<Value>, AppError> {
    let (client, mount) = client_for_write(state, user_id, root.id).await?;
    let value = client
        .create_stream_upload(
            mount.grant_id,
            dir,
            filename,
            total_size,
            if_match,
            if_none_match,
            mtime,
        )
        .await
        .map_err(|error| error.into_app())?;
    let peer_id = value
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::internal(anyhow::anyhow!("peer did not return an upload id")))?
        .to_owned();
    let local_id = format!("up_{}", crate::auth::random_token(16));
    let now = crate::db::unix_now();
    let ttl = state.settings().settings.uploads.session_ttl_hours as i64;
    let upload = crate::db::UploadSession {
        id: local_id.clone(),
        user_id,
        root_id: root.id,
        dir_path: local_dir.to_owned(),
        filename: filename.to_owned(),
        total_size,
        chunk_size: 0,
        received: 0,
        chunk_bitmap: Vec::new(),
        temp_path: String::new(),
        sha256: None,
        verify: "auto".to_owned(),
        hash_status: None,
        hash_error: None,
        verified_at: None,
        expires_at: now + ttl.saturating_mul(3600),
        created_at: now,
        updated_at: now,
        remote_upload_id: Some(peer_id),
        if_match: None,
        if_none_match: None,
        token_id,
        mtime,
    };
    state
        .db
        .insert_upload(&upload)
        .await
        .map_err(AppError::internal)?;
    Ok(Json(json!({
        "upload_id": local_id,
        "streaming": true,
        "offset": 0,
        "expires_at": upload.expires_at,
    })))
}

pub async fn patch_stream_upload(
    state: &Arc<AppState>,
    user_id: i64,
    upload: &crate::db::UploadSession,
    offset: u64,
    body: Body,
) -> Result<u64, AppError> {
    let (client, _mount) = client_for_root(state, user_id, upload.root_id).await?;
    let peer_id = upload
        .remote_upload_id
        .as_deref()
        .ok_or_else(|| AppError::internal(anyhow::anyhow!("streaming upload has no peer id")))?;
    let stream = body
        .into_data_stream()
        .map(|item| item.map_err(std::io::Error::other));
    client
        .patch_stream(peer_id, offset, stream)
        .await
        .map_err(|error| error.into_app())
}

pub async fn head_stream_upload(
    state: &Arc<AppState>,
    user_id: i64,
    upload: &crate::db::UploadSession,
) -> Result<(u64, u64), AppError> {
    let (client, _mount) = client_for_root(state, user_id, upload.root_id).await?;
    let peer_id = upload
        .remote_upload_id
        .as_deref()
        .ok_or_else(|| AppError::internal(anyhow::anyhow!("streaming upload has no peer id")))?;
    client
        .head_stream_upload(peer_id)
        .await
        .map_err(|error| error.into_app())
}

pub async fn upload_chunk(
    state: &Arc<AppState>,
    user_id: i64,
    upload: &crate::db::UploadSession,
    index: u32,
    body: &[u8],
) -> Result<Json<Value>, AppError> {
    let peer_id = upload
        .remote_upload_id
        .as_deref()
        .ok_or_else(|| AppError::internal(anyhow::anyhow!("missing remote upload id")))?;
    let (client, _mount) = client_for_write(state, user_id, upload.root_id).await?;
    client
        .put_chunk(peer_id, index, body.to_vec())
        .await
        .map_err(|error| error.into_app())?;
    let (received, _) = state
        .db
        .mark_upload_chunk(&upload.id, user_id, index as i64)
        .await
        .map_err(AppError::internal)?;
    Ok(Json(json!({
        "upload_id": upload.id,
        "received": received,
        "complete": received == upload.total_size,
    })))
}

pub async fn complete_upload(
    state: &Arc<AppState>,
    user_id: i64,
    upload: &crate::db::UploadSession,
) -> Result<Json<Value>, AppError> {
    let peer_id = upload
        .remote_upload_id
        .as_deref()
        .ok_or_else(|| AppError::internal(anyhow::anyhow!("missing remote upload id")))?;
    let (client, _mount) = client_for_write(state, user_id, upload.root_id).await?;
    let value = client
        .complete_upload(peer_id)
        .await
        .map_err(|error| error.into_app())?;
    state
        .db
        .delete_upload(&upload.id, user_id)
        .await
        .map_err(AppError::internal)?;
    invalidate_root(state, upload.root_id);
    audit_remote(
        state,
        user_id,
        "upload",
        Some(&upload.filename),
        Some(format!("bytes={}", upload.total_size)),
    )
    .await;
    Ok(Json(value))
}

pub async fn upload_status(
    state: &Arc<AppState>,
    user_id: i64,
    upload: &crate::db::UploadSession,
) -> Result<Json<Value>, AppError> {
    let peer_id = upload
        .remote_upload_id
        .as_deref()
        .ok_or_else(|| AppError::internal(anyhow::anyhow!("upload has no peer session")))?;
    let (client, _mount) = client_for_root(state, user_id, upload.root_id).await?;
    let value = client
        .upload_status(peer_id)
        .await
        .map_err(|error| error.into_app())?;
    let received_chunks: Vec<i64> = value
        .get("received_chunks")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    let chunks = (upload.total_size + upload.chunk_size - 1) / upload.chunk_size;
    let mut union = std::collections::BTreeSet::new();
    for index in 0..chunks {
        if upload
            .chunk_bitmap
            .get((index / 8) as usize)
            .is_some_and(|value| value & (1_u8 << (index % 8)) != 0)
        {
            union.insert(index);
        }
    }
    for index in &received_chunks {
        if *index >= 0 && *index < chunks {
            union.insert(*index);
        }
    }
    let merged_chunks: Vec<i64> = union.iter().copied().collect();
    let received = merged_chunks
        .iter()
        .map(|index| {
            upload
                .chunk_size
                .min(upload.total_size - index * upload.chunk_size)
        })
        .sum::<i64>();
    Ok(Json(json!({
        "upload_id": upload.id,
        "total_size": upload.total_size,
        "chunk_size": upload.chunk_size,
        "received": received,
        "received_chunks": merged_chunks,
        "expires_at": upload.expires_at,
    })))
}

pub async fn cancel_upload(
    state: &Arc<AppState>,
    user_id: i64,
    upload: &crate::db::UploadSession,
) -> Result<(), AppError> {
    if let Some(peer_id) = upload.remote_upload_id.as_deref()
        && let Ok((client, _mount)) = client_for_root(state, user_id, upload.root_id).await
    {
        let _ = client.cancel_upload(peer_id).await;
    }
    state
        .db
        .delete_upload(&upload.id, user_id)
        .await
        .map_err(AppError::internal)?;
    Ok(())
}

pub async fn thumb_warm(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    paths: &[String],
    width: u32,
) -> Result<Json<Value>, AppError> {
    let (client, mount) = client_for_root(state, user_id, root.id).await?;
    let value = client
        .thumb_warm(mount.grant_id, paths, width)
        .await
        .map_err(|error| error.into_app())?;
    Ok(Json(value))
}

pub async fn audio_info(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    path: &str,
) -> Result<Json<Value>, AppError> {
    let (client, mount) = client_for_root(state, user_id, root.id).await?;
    let value = client
        .audio_info(mount.grant_id, path)
        .await
        .map_err(|error| error.into_app())?;
    Ok(Json(value))
}

pub async fn archive_zip(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    dir: String,
    paths: Vec<String>,
    name: String,
) -> Result<Value, AppError> {
    let (client, mount) = client_for_write(state, user_id, root.id).await?;
    let value = match client
        .archive_zip(mount.grant_id, &dir, &paths, &name)
        .await
    {
        Ok(value) => value,
        Err(error) => {
            mark_mount_error(state, &mount, &error).await;
            return Err(error.into_app());
        }
    };
    invalidate_root(state, root.id);
    audit_remote(state, user_id, "archive-zip", Some(&dir), None).await;
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(&name)
        .to_owned();
    Ok(json!({
        "job_id": null,
        "status": "completed",
        "created": true,
        "name": name,
    }))
}

pub async fn unzip(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    path: &str,
    target: Option<&str>,
) -> Result<Json<Value>, AppError> {
    let (client, mount) = client_for_write(state, user_id, root.id).await?;
    let value = client
        .unzip(mount.grant_id, path, target)
        .await
        .map_err(|error| error.into_app())?;
    invalidate_root(state, root.id);
    audit_remote(state, user_id, "unzip", Some(path), None).await;
    let name = value
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or(path)
        .to_owned();
    Ok(Json(json!({
        "job_id": null,
        "status": "completed",
        "name": name,
        "entries": value.get("entries").cloned().unwrap_or(Value::Null),
    })))
}

fn thumb_cache_path(state: &Arc<AppState>, mount_id: i64, key: &str) -> std::path::PathBuf {
    state
        .settings()
        .settings
        .cache_dir
        .join("federation-thumbs")
        .join(mount_id.to_string())
        .join(&key[..2])
        .join(format!("{key}.jpg"))
}

pub async fn thumb(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    path: &str,
    width: u32,
    edge: u32,
    fit: &str,
) -> Result<Response, AppError> {
    let (client, mount) = client_for_root(state, user_id, root.id).await?;
    let cache_key =
        crate::auth::sha256_hex(&format!("{}:{}:{}:{}:{}", mount.id, path, width, edge, fit));
    let cache_path = thumb_cache_path(state, mount.id, &cache_key);
    if let Ok(metadata) = tokio::fs::metadata(&cache_path).await
        && metadata
            .modified()
            .ok()
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age.as_secs() < 3600)
        && let Ok(bytes) = tokio::fs::read(&cache_path).await
    {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "image/jpeg")
            .header(header::CACHE_CONTROL, "private, max-age=3600")
            .body(Body::from(bytes))
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)));
    }
    let response = client
        .thumb(
            mount.grant_id,
            path,
            width,
            edge,
            fit,
            state.settings().settings.federation.thumb_timeout_seconds,
        )
        .await
        .map_err(|error| error.into_app())?;
    let status =
        StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    if !status.is_success() {
        let mut builder = Response::builder().status(status);
        for name in [header::CONTENT_TYPE, header::CACHE_CONTROL] {
            if let Some(value) = response.headers().get(&name) {
                builder = builder.header(name, value);
            }
        }
        return builder
            .body(Body::from_stream(response.bytes_stream()))
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
    if bytes.len() <= 8 * 1024 * 1024 {
        if let Some(parent) = cache_path.parent() {
            let _ = crate::platform::create_private_dir_all(parent);
        }
        let _ = crate::platform::write_private_file(&cache_path, &bytes);
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/jpeg")
        .header(header::CACHE_CONTROL, "private, max-age=3600")
        .body(Body::from(bytes))
        .map_err(|error| AppError::internal(anyhow::anyhow!(error)))
}

pub async fn search(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    params: PeerSearch<'_>,
    base: &str,
) -> Result<Json<Value>, AppError> {
    let (client, mount) = client_for_root(state, user_id, root.id).await?;
    let base = base.trim_matches(['/', '\\']);
    let requested_path = params.path.map(normalize_search_path);
    let had_path = requested_path.is_some();
    let upstream_path = match (&requested_path, base.is_empty()) {
        (Some(path), true) => path.clone(),
        (Some(path), false) if path.is_empty() => base.to_owned(),
        (Some(path), false) => format!("{base}/{path}"),
        (None, _) => String::new(),
    };
    let mut upstream = params;
    if had_path {
        upstream.path = Some(upstream_path.as_str());
    }
    let value = client
        .search(
            mount.grant_id,
            upstream,
            state.settings().settings.federation.search_timeout_seconds,
        )
        .await
        .map_err(|error| error.into_app())?;

    let applied = value
        .get("applied_path")
        .and_then(Value::as_str)
        .map(normalize_search_path);
    let scope_unsupported = had_path && applied.as_deref() != Some(upstream_path.as_str());
    let indexed = value
        .get("indexed")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let index_state = value
        .get("index_state")
        .and_then(Value::as_str)
        .unwrap_or(if indexed { "ready" } else { "missing" })
        .to_owned();
    let degraded_query = value
        .get("degraded_query")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut entries = Vec::new();
    if !scope_unsupported {
        for item in value
            .get("results")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let raw = item.get("path").and_then(Value::as_str).unwrap_or("");
            let path = if base.is_empty() {
                raw.to_owned()
            } else {
                let Some(rest) = raw.strip_prefix(base) else {
                    continue;
                };
                let Some(rest) = rest.strip_prefix('/') else {
                    continue;
                };
                rest.to_owned()
            };
            if path.is_empty() {
                continue;
            }
            entries.push(json!({
                "name": item.get("name").cloned().unwrap_or(Value::Null),
                "path": path,
                "is_dir": item.get("is_dir").cloned().unwrap_or(json!(false)),
                "size": item.get("size").cloned().unwrap_or(json!(0)),
                "modified": item.get("modified").cloned().unwrap_or(json!(0)),
                "created": item.get("created").cloned().unwrap_or(Value::Null),
                "mime_type": item.get("mime_type").cloned().unwrap_or(Value::Null),
                "has_preview": item.get("has_preview").cloned().unwrap_or(json!(false)),
                "rank": item.get("rank").cloned().unwrap_or(Value::Null),
                "rootId": root.id,
                "root_id": root.id,
            }));
        }
    }

    Ok(Json(json!({
        "entries": entries,
        "indexed": indexed,
        "index_state": index_state,
        "applied_path": requested_path,
        "scope_unsupported": scope_unsupported,
        "degraded_query": degraded_query,
        "next_cursor": if scope_unsupported {
            Value::Null
        } else {
            value.get("next_cursor").cloned().unwrap_or(Value::Null)
        },
    })))
}

fn normalize_search_path(path: &str) -> String {
    path.replace('\\', "/")
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>()
        .join("/")
}

struct RemoteZipEntry {
    name: String,
    remote_path: Option<String>,
    is_dir: bool,
}

fn zip_entry_name(name: &str) -> Result<(), AppError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(AppError::invalid_path("invalid archive entry name"));
    }
    Ok(())
}

async fn collect_remote_zip(
    client: &crate::federation::client::PeerClient,
    grant: i64,
    selected: &[String],
    max_bytes: u64,
    max_files: usize,
) -> Result<(Vec<RemoteZipEntry>, u64, usize), AppError> {
    let mut entries: Vec<RemoteZipEntry> = Vec::new();
    let mut total_bytes = 0_u64;
    let mut file_count = 0_usize;
    for path in selected {
        if path.is_empty() {
            return Err(AppError::invalid_path("cannot archive the root directory"));
        }
        let stat = client
            .stat(grant, path)
            .await
            .map_err(|error| error.into_app())?;
        let is_dir = stat.get("is_dir").and_then(Value::as_bool) == Some(true);
        if !is_dir {
            let size = stat.get("size").and_then(Value::as_u64).unwrap_or(0);
            total_bytes = total_bytes.saturating_add(size);
            if total_bytes > max_bytes {
                return Err(AppError::too_large(
                    "file exceeds the configured size limit",
                ));
            }
            file_count += 1;
            if file_count > max_files {
                return Err(AppError::too_large("zip exceeds the configured file limit"));
            }
            let name = path.rsplit('/').next().unwrap_or(path.as_str()).to_owned();
            entries.push(RemoteZipEntry {
                name,
                remote_path: Some(path.clone()),
                is_dir: false,
            });
            continue;
        }
        let prefix = path.rsplit('/').next().unwrap_or(path.as_str()).to_owned();
        let mut stack = vec![(path.clone(), prefix, 0_usize)];
        while let Some((directory, prefix, depth)) = stack.pop() {
            if depth > 64 {
                return Err(AppError::bad_request("directory tree is too deep"));
            }
            if entries.len() > max_files.saturating_mul(4).saturating_add(1000) {
                return Err(AppError::too_large("zip contains too many entries"));
            }
            entries.push(RemoteZipEntry {
                name: prefix.clone(),
                remote_path: None,
                is_dir: true,
            });
            let mut cursor: Option<String> = None;
            loop {
                let page = client
                    .list(grant, &directory, cursor.as_deref(), 1000, "name", "asc")
                    .await
                    .map_err(|error| error.into_app())?;
                let items = page
                    .get("entries")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for item in items {
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    zip_entry_name(&name)?;
                    let child_prefix = format!("{prefix}/{name}");
                    let child_path = if directory.is_empty() {
                        name
                    } else {
                        format!("{directory}/{name}")
                    };
                    if item.get("is_dir").and_then(Value::as_bool) == Some(true) {
                        stack.push((child_path, child_prefix, depth + 1));
                    } else {
                        let size = item.get("size").and_then(Value::as_u64).unwrap_or(0);
                        total_bytes = total_bytes.saturating_add(size);
                        if total_bytes > max_bytes {
                            return Err(AppError::too_large(
                                "file exceeds the configured size limit",
                            ));
                        }
                        file_count += 1;
                        if file_count > max_files {
                            return Err(AppError::too_large(
                                "zip exceeds the configured file limit",
                            ));
                        }
                        entries.push(RemoteZipEntry {
                            name: child_prefix,
                            remote_path: Some(child_path),
                            is_dir: false,
                        });
                    }
                }
                cursor = page
                    .get("next_cursor")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if cursor.is_none() {
                    break;
                }
            }
        }
    }
    Ok((entries, total_bytes, file_count))
}

pub(crate) async fn spool_download(
    client: &crate::federation::client::PeerClient,
    grant: i64,
    remote: &str,
    target: &std::path::Path,
    max_bytes: u64,
) -> Result<u64, AppError> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;

    let response = client
        .download(grant, remote, false, &HeaderMap::new())
        .await
        .map_err(|error| error.into_app())?;
    if response
        .content_length()
        .is_some_and(|size| size > max_bytes)
    {
        return Err(AppError::too_large(
            "file exceeds the configured size limit",
        ));
    }
    let mut file = tokio::fs::File::create(target)
        .await
        .map_err(crate::fsops::io_error)?;
    let mut stream = response.bytes_stream();
    let mut written = 0_u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            AppError::internal(anyhow::anyhow!("peer download failed: {error}"))
        })?;
        written = written.saturating_add(chunk.len() as u64);
        if written > max_bytes {
            let _ = tokio::fs::remove_file(target).await;
            return Err(AppError::too_large(
                "file exceeds the configured size limit",
            ));
        }
        file.write_all(&chunk)
            .await
            .map_err(crate::fsops::io_error)?;
    }
    file.flush().await.map_err(crate::fsops::io_error)?;
    Ok(written)
}

pub async fn zip_files(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    paths: Vec<String>,
    filename: &str,
) -> Result<Response, AppError> {
    use tokio_util::io::{ReaderStream, SyncIoBridge};

    let (client, mount) = client_for_root(state, user_id, root.id).await?;
    let limit = state.settings().settings.federation.stream_concurrency;
    let semaphore = state.federation_stream_semaphore(mount.id, limit);
    let stream_permit = semaphore
        .try_acquire_owned()
        .map_err(|_| AppError::TooManyRequests)?;
    // Reserve the archive slot before collecting or spooling anything so a
    // saturated ZIP lane cannot trigger a full remote download first.
    let permit = state
        .zip_semaphore()
        .try_acquire_owned()
        .map_err(|_| AppError::TooManyRequests)?;
    let settings = state.settings();
    let max_bytes = settings.settings.downloads.zip_max_bytes;
    let max_files = settings.settings.downloads.zip_max_files;
    let (entries, total_bytes, file_count) =
        collect_remote_zip(&client, mount.grant_id, &paths, max_bytes, max_files).await?;
    if file_count == 0 {
        return Err(AppError::bad_request("selection contains no files"));
    }

    let spool = settings
        .settings
        .cache_dir
        .join("zip-spool")
        .join(crate::auth::random_token(8));
    if let Err(error) = crate::platform::create_private_dir_all(&spool) {
        return Err(crate::fsops::io_error(error));
    }
    let mut downloaded: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut directories: Vec<String> = Vec::new();
    let mut spool_error = None;
    for entry in &entries {
        if entry.is_dir {
            directories.push(entry.name.clone());
            continue;
        }
        let Some(remote) = entry.remote_path.as_deref() else {
            continue;
        };
        let destination = spool.join(format!("{}", downloaded.len()));
        if let Err(error) =
            spool_download(&client, mount.grant_id, remote, &destination, max_bytes).await
        {
            spool_error = Some(error);
            break;
        }
        downloaded.push((entry.name.clone(), destination));
    }
    if let Some(error) = spool_error {
        let _ = tokio::fs::remove_dir_all(&spool).await;
        return Err(error);
    }

    let count = downloaded.len();
    let (reader, writer) = tokio::io::duplex(64 * 1024);
    let spool_cleanup = spool.clone();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let _stream_permit = stream_permit;
        let mut zip = zip::ZipWriter::new_stream(SyncIoBridge::new(writer));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for name in directories {
            if let Err(error) = zip.add_directory(format!("{name}/"), options) {
                tracing::warn!(%error, "remote zip directory entry failed");
                break;
            }
        }
        for (name, path) in downloaded {
            if let Err(error) = zip.start_file(name, options) {
                tracing::warn!(%error, path = %path.display(), "remote zip entry failed");
                let _ = std::fs::remove_file(&path);
                continue;
            }
            match std::fs::File::open(&path) {
                Ok(mut file) => {
                    if let Err(error) = std::io::copy(&mut file, &mut zip) {
                        tracing::warn!(%error, path = %path.display(), "remote zip write failed");
                        let _ = std::fs::remove_file(&path);
                        break;
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "remote zip spool file disappeared");
                }
            }
            let _ = std::fs::remove_file(&path);
        }
        if let Err(error) = zip.finish() {
            tracing::warn!(%error, "remote zip finish failed");
        }
        let _ = std::fs::remove_dir_all(&spool_cleanup);
        tracing::debug!(
            files = count,
            bytes = total_bytes,
            "remote zip stream finished"
        );
    });

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/zip")
        .header(
            header::CONTENT_DISPOSITION,
            format!(
                "attachment; filename*=UTF-8''{}",
                percent_encoding::utf8_percent_encode(filename, percent_encoding::NON_ALPHANUMERIC)
            ),
        )
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(ReaderStream::with_capacity(
            reader,
            256 * 1024,
        )))
        .map_err(|error| AppError::internal(anyhow::anyhow!(error)))
}
