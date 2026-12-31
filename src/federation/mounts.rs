use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth;
use crate::db::User;
use crate::error::AppError;
use crate::federation::client::PeerClient;
use crate::federation::crypto;
use crate::federation::db::{FederationMount, FederationMountToken};
use crate::federation::ssrf;
use crate::state::AppState;

fn require_outbound(state: &Arc<AppState>, user: &User) -> Result<(), AppError> {
    if !state.settings().settings.federation.enabled_outbound || !user.feature_federation_mount {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

/// Read the split permissions from a grant JSON. Older peers only expose the
/// legacy `allow_chain_share`; map it to both new permissions for compatibility.
fn grant_permissions(grant: &Value) -> (bool, bool) {
    let legacy = grant
        .get("allow_chain_share")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let public_share = grant
        .get("allow_public_share")
        .and_then(Value::as_bool)
        .unwrap_or(legacy);
    let chain_grant = grant
        .get("allow_chain_grant")
        .and_then(Value::as_bool)
        .unwrap_or(legacy);
    (public_share, chain_grant)
}

async fn target_for(state: &Arc<AppState>, url: &str) -> Result<ssrf::ResolvedTarget, AppError> {
    let settings = state.settings();
    ssrf::resolve(
        url,
        settings.settings.federation.allow_loopback,
        settings.settings.federation.allow_plaintext_lan,
    )
    .await
    .map_err(|error| {
        // A DNS failure is a transport-level outage, not a bad request from
        // the caller's point of view. Other SSRF rejections stay 400.
        if error == ssrf::SsrfError::ResolveFailed {
            AppError::RemoteOffline
        } else {
            AppError::bad_request(error.message())
        }
    })
}

async fn client_for_url(
    state: &Arc<AppState>,
    mount: &FederationMount,
    url: &str,
) -> Result<PeerClient, AppError> {
    let key = crypto::mount_key(&state.db)
        .await
        .map_err(AppError::internal)?;
    let token =
        crypto::decrypt(&key, &mount.token_ciphertext).map_err(|_| AppError::TokenRevoked)?;
    let target = target_for(state, url).await?;
    PeerClient::new(
        url,
        &target.host,
        target.ip,
        target.port,
        Some(&token),
        state.settings().settings.federation.request_timeout_seconds,
    )
    .map_err(AppError::internal)
}

async fn client_for_mount(
    state: &Arc<AppState>,
    mount: &FederationMount,
) -> Result<PeerClient, AppError> {
    client_for_url(state, mount, &mount.base_url).await
}

/// Refresh the cached grant metadata (mode, label, chain flags) from the peer.
/// Mounts are created with a snapshot of the grant; the source can change its
/// permissions later, so every health pass updates the local cache.
async fn apply_grant_metadata(
    state: &Arc<AppState>,
    mount: &FederationMount,
    grant: &Value,
) -> Result<bool, AppError> {
    let mut changed = false;
    let label = grant.get("label").and_then(Value::as_str);
    if let Some(label) = label
        && label != mount.grant_label
    {
        state
            .db
            .federation_update_mount_grant(mount.id, mount.user_id, Some(label))
            .await
            .map_err(AppError::internal)?;
        changed = true;
    }
    if let Some(capabilities) = grant.get("capabilities") {
        let encoded = serde_json::to_string(capabilities).unwrap_or_else(|_| "[]".to_owned());
        if encoded != mount.capabilities {
            state
                .db
                .federation_update_mount_capabilities(mount.id, mount.user_id, &encoded)
                .await
                .map_err(AppError::internal)?;
            changed = true;
        }
    }
    let owner_name = grant
        .get("owner_name")
        .and_then(Value::as_str)
        .unwrap_or(&mount.owner_name);
    let avatar_version = grant
        .get("avatar_version")
        .and_then(Value::as_i64)
        .unwrap_or(mount.avatar_version);
    if owner_name != mount.owner_name || avatar_version != mount.avatar_version {
        state
            .db
            .federation_update_mount_owner(mount.id, owner_name, avatar_version)
            .await
            .map_err(AppError::internal)?;
        clear_avatar_cache(state);
        changed = true;
    }
    let mode = grant.get("mode").and_then(Value::as_str).unwrap_or("ro");
    if let Some(change) = state
        .db
        .federation_apply_upstream_mode(mount.id, mount.user_id, mode)
        .await
        .map_err(AppError::internal)?
    {
        notify_mode_downgrades(state, mount.user_id, &change);
        if change.mode_changed
            || !change.downgraded_grants.is_empty()
            || !change.downgraded_shares.is_empty()
        {
            crate::federation::proxy::invalidate_root(state, mount.root_id);
            changed = true;
        }
    }
    let (allow_public_share, allow_chain_grant) = grant_permissions(grant);
    let chain_depth = grant
        .get("chain_depth")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let chain_path = serde_json::to_string(
        grant
            .get("chain_path")
            .filter(|value| value.as_array().is_some_and(|items| !items.is_empty()))
            .unwrap_or(&json!([mount.peer_instance_id])),
    )
    .unwrap_or_else(|_| "[]".to_owned());
    let allow_chain_share = allow_public_share || allow_chain_grant;
    if mount.allow_public_share != allow_public_share
        || mount.allow_chain_grant != allow_chain_grant
        || mount.allow_chain_share != allow_chain_share
        || mount.chain_depth != chain_depth
        || mount.chain_path != chain_path
    {
        state
            .db
            .federation_update_mount_chain(
                mount.id,
                mount.user_id,
                allow_public_share,
                allow_chain_grant,
                chain_depth,
                &chain_path,
            )
            .await
            .map_err(AppError::internal)?;
        changed = true;
    }
    if !allow_public_share {
        revoke_mount_shares(state, mount.user_id, mount.root_id).await?;
    }
    if !allow_chain_grant {
        revoke_mount_grants(state, mount.user_id, mount.root_id).await?;
    }
    Ok(changed)
}

/// Refresh the cached grant metadata (mode, label, chain flags) from the peer.
/// Mounts are created with a snapshot of the grant; the source can change its
/// permissions later, so every health pass updates the local cache.
pub(crate) async fn refresh_mount_grant(
    state: &Arc<AppState>,
    mount: &FederationMount,
) -> Result<(), AppError> {
    let client = client_for_mount(state, mount).await?;
    let value = client.grants().await.map_err(|error| error.into_app())?;
    let Some(grant) = value
        .get("grants")
        .and_then(Value::as_array)
        .and_then(|grants| {
            grants
                .iter()
                .find(|grant| grant.get("id").and_then(Value::as_i64) == Some(mount.grant_id))
        })
    else {
        return Err(AppError::NotFound);
    };
    if apply_grant_metadata(state, mount, grant).await? {
        state.events.publish(
            "roots.changed",
            Some(mount.user_id),
            json!({ "user_id": mount.user_id, "root_id": mount.root_id }),
        );
    }
    Ok(())
}

/// Revoke all local downstream grants under a remote root.
pub(crate) async fn revoke_mount_grants(
    state: &Arc<AppState>,
    user_id: i64,
    root_id: i64,
) -> Result<(), AppError> {
    let revoked = state
        .db
        .federation_revoke_root_grants(user_id, root_id)
        .await
        .map_err(AppError::internal)?;
    for grant_id in &revoked {
        crate::federation::presence::notify_grant(
            state,
            user_id,
            *grant_id,
            "grant.revoked",
            json!({ "grant": grant_id }),
        );
    }
    if !revoked.is_empty() {
        state.events.publish(
            "roots.changed",
            Some(user_id),
            json!({ "user_id": user_id, "root_id": root_id }),
        );
    }
    Ok(())
}

/// Revoke all local public shares under a remote root.
pub(crate) async fn revoke_mount_shares(
    state: &Arc<AppState>,
    user_id: i64,
    root_id: i64,
) -> Result<(), AppError> {
    let revoked = state
        .db
        .federation_revoke_root_shares(user_id, root_id)
        .await
        .map_err(AppError::internal)?;
    for share_id in &revoked {
        state
            .events
            .publish("share.revoked", Some(user_id), json!({ "id": share_id }));
        state
            .events
            .publish_share("share.revoked", *share_id, json!({ "id": share_id }));
    }
    if !revoked.is_empty() {
        state.events.publish(
            "roots.changed",
            Some(user_id),
            json!({ "user_id": user_id, "root_id": root_id }),
        );
    }
    Ok(())
}

/// Publish a read-only downgrade to local grant peers and public share viewers.
pub(crate) fn notify_mode_downgrades(
    state: &Arc<AppState>,
    user_id: i64,
    change: &crate::federation::db::MountModeChange,
) {
    notify_grant_downgrades(state, user_id, &change.downgraded_grants);
    for share_id in &change.downgraded_shares {
        state
            .events
            .publish("share.updated", Some(user_id), json!({ "id": share_id }));
        state
            .events
            .publish_share("share.updated", *share_id, json!({ "id": share_id }));
    }
}

/// Tell downstream peers whether the upstream behind this root is reachable.
pub(crate) async fn notify_downstream_root_state(
    state: &Arc<AppState>,
    mount: &FederationMount,
    online: bool,
    code: Option<&str>,
    message: Option<&str>,
) {
    let Ok(grants) = state.db.federation_list_grants(mount.user_id).await else {
        return;
    };
    for grant in grants
        .iter()
        .filter(|grant| grant.root_id == mount.root_id && !grant.revoked)
    {
        crate::federation::presence::notify_grant(
            state,
            mount.user_id,
            grant.id,
            "upstream.state",
            json!({
                "online": online,
                "code": code,
                "message": message,
            }),
        );
    }
}

/// Tell peers that mounted one of our grants that it became read-only.
pub(crate) fn notify_grant_downgrades(state: &Arc<AppState>, user_id: i64, grant_ids: &[i64]) {
    for grant_id in grant_ids {
        crate::federation::presence::notify_grant(
            state,
            user_id,
            *grant_id,
            "grant.updated",
            json!({ "grant": grant_id, "mode": "ro" }),
        );
    }
}

pub async fn client_for_root(
    state: &Arc<AppState>,
    user_id: i64,
    root_id: i64,
) -> Result<(Arc<PeerClient>, FederationMount), AppError> {
    let mount = state
        .db
        .federation_mount_by_root(root_id, user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    if let Some(client) = state.federation_clients.lock().get(&root_id).cloned() {
        return Ok((client, mount));
    }
    let client = Arc::new(client_for_mount(state, &mount).await?);
    state
        .federation_clients
        .lock()
        .insert(root_id, Arc::clone(&client));
    Ok((client, mount))
}

/// Resolve a remote root for a write operation. A locally read-only mount is
/// authoritative even when the upstream grant still allows writes.
pub async fn client_for_write(
    state: &Arc<AppState>,
    user_id: i64,
    root_id: i64,
) -> Result<(Arc<PeerClient>, FederationMount), AppError> {
    let (client, mount) = client_for_root(state, user_id, root_id).await?;
    let root = state
        .db
        .find_root(root_id, user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    if mount.mode != "rw" || root.read_only {
        return Err(AppError::Forbidden);
    }
    Ok((client, mount))
}

/// Liveness state for `GET /api/v1/roots`.
///
/// The background health loop already checks every mount, so a recent success
/// is trusted without another round trip. Only stale or never-checked mounts
/// are probed here, with a timeout that respects the configured request
/// timeout (bounded so the roots endpoint cannot hang).
pub async fn remote_root_online(state: &Arc<AppState>, user_id: i64, root_id: i64) -> bool {
    let Ok(Some(mount)) = state.db.federation_mount_by_root(root_id, user_id).await else {
        return false;
    };
    if let Some(code) = mount.last_error_code.as_deref() {
        if is_auth_code(code) {
            let _ = remove_mount(state, user_id, &mount, Some(code)).await;
            return false;
        }
        // Only an upstream-offline state can recover without a new health
        // cycle; transport errors keep the fast false path.
        if code != "UPSTREAM_OFFLINE" {
            return false;
        }
    }
    let now = crate::db::unix_now();
    if mount.last_error_code.is_none()
        && mount
            .last_ok_at
            .is_some_and(|at| now.saturating_sub(at) <= 120)
    {
        return true;
    }
    let timeout = std::time::Duration::from_secs(
        state
            .settings()
            .settings
            .federation
            .request_timeout_seconds
            .clamp(3, 8),
    );
    let probe = async {
        let (client, mount) = client_for_root(state, user_id, root_id).await.ok()?;
        let grants = client.grants().await.ok()?;
        if let Some(error) = grant_root_error(&grants, mount.grant_id)
            && is_auth_code(&error)
        {
            let _ = remove_mount(state, user_id, &mount, Some(&error)).await;
            return Some(false);
        }
        if !has_grant(&grants, mount.grant_id) {
            let _ = remove_mount(state, user_id, &mount, Some("GRANT_REVOKED")).await;
            return Some(false);
        }
        Some(grant_usable(&grants, mount.grant_id))
    };
    tokio::time::timeout(timeout, probe)
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
}

#[derive(Debug, Deserialize)]
pub struct ProbeRequest {
    url: String,
}

pub async fn probe(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<ProbeRequest>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    require_outbound(&state, &current.user)?;
    if !state
        .public_rate
        .allow(&format!("federation-probe:{}", current.user.id), 10, 60)
    {
        return Err(AppError::TooManyRequests);
    }
    let url = ssrf::normalize_url(&request.url);
    let target = target_for(&state, &url).await?;
    let client = PeerClient::new(
        &url,
        &target.host,
        target.ip,
        target.port,
        None,
        state.settings().settings.federation.request_timeout_seconds,
    )
    .map_err(AppError::internal)?;
    let info = client.info().await.map_err(|error| error.into_app())?;
    Ok(Json(json!({
        "ok": true,
        "product": info.get("product").cloned().unwrap_or(Value::Null),
        "api": info.get("api").cloned().unwrap_or(Value::Null),
        "version": info.get("version").cloned().unwrap_or(Value::Null),
        "server_version": info.get("server_version").cloned().unwrap_or(Value::Null),
        "instance_id": info.get("instance_id").cloned().unwrap_or(Value::Null),
        "capabilities": info.get("capabilities").cloned().unwrap_or(json!([])),
        "resolved_ips": [target.ip.to_string()],
        "address_class": target.class,
        "plaintext": target.plaintext,
    })))
}

#[derive(Debug, Deserialize)]
pub struct PreviewRequest {
    url: String,
    token: String,
}

pub async fn preview(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<PreviewRequest>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    require_outbound(&state, &current.user)?;
    if !state
        .public_rate
        .allow(&format!("federation-preview:{}", current.user.id), 20, 60)
    {
        return Err(AppError::TooManyRequests);
    }
    let url = ssrf::normalize_url(&request.url);
    let target = target_for(&state, &url).await?;
    let client = PeerClient::new(
        &url,
        &target.host,
        target.ip,
        target.port,
        Some(&request.token),
        state.settings().settings.federation.request_timeout_seconds,
    )
    .map_err(AppError::internal)?;
    let grants = client.grants().await.map_err(|error| error.into_app())?;
    Ok(Json(json!({
        "grants": grants.get("grants").cloned().unwrap_or(json!([])),
    })))
}

#[derive(Debug, Deserialize)]
pub struct CreateMountRequest {
    url: Option<String>,
    urls: Option<Vec<String>>,
    token: String,
    grant_id: i64,
    alias: Option<String>,
}

fn requested_urls(url: Option<&str>, urls: Option<&[String]>) -> Result<Vec<String>, AppError> {
    let raw: Vec<&str> = urls
        .filter(|items| !items.is_empty())
        .map(|items| items.iter().map(String::as_str).collect())
        .or_else(|| url.map(|value| vec![value]))
        .unwrap_or_default();
    let mut result: Vec<String> = Vec::new();
    for item in raw {
        let normalized = ssrf::normalize_url(item);
        if normalized.is_empty() || result.iter().any(|existing| existing == &normalized) {
            continue;
        }
        result.push(normalized);
    }
    if result.is_empty() {
        return Err(AppError::bad_request("at least one address is required"));
    }
    if result.len() > 5 {
        return Err(AppError::bad_request("at most 5 addresses are supported"));
    }
    Ok(result)
}

fn endpoint_state(error_code: &str) -> &'static str {
    match error_code {
        "TOKEN_REVOKED" | "TOKEN_EXPIRED" | "UNAUTHORIZED" => "token_invalid",
        "GRANT_REVOKED" => "grant_revoked",
        "REMOTE_ROOT_UNSUPPORTED" => "unsupported",
        _ => "offline",
    }
}

async fn probe_endpoint(
    state: &Arc<AppState>,
    token: &str,
    url: &str,
) -> Result<(Value, Value), AppError> {
    let check = async {
        let target = target_for(state, url).await?;
        let client = PeerClient::new(
            url,
            &target.host,
            target.ip,
            target.port,
            Some(token),
            state.settings().settings.federation.request_timeout_seconds,
        )
        .map_err(AppError::internal)?;
        let info = client.info().await.map_err(|error| error.into_app())?;
        let grants = client.grants().await.map_err(|error| error.into_app())?;
        Ok::<_, AppError>((info, grants))
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), check)
        .await
        .map_err(|_| AppError::bad_request("peer check timed out"))?
}

fn grant_for(grants: &Value, grant_id: i64) -> Option<&Value> {
    grants
        .get("grants")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find(|item| item.get("id").and_then(Value::as_i64) == Some(grant_id))
        })
}

async fn update_endpoint_states(
    state: &Arc<AppState>,
    mount_id: i64,
    urls: &[String],
    working: &std::collections::HashMap<String, (Value, Value)>,
    errors: &std::collections::HashMap<String, (String, String)>,
) {
    for url in urls {
        if working.contains_key(url) {
            let _ = state
                .db
                .federation_update_endpoint_state(mount_id, url, "online", true, None, None)
                .await;
        } else if let Some((code, message)) = errors.get(url) {
            let _ = state
                .db
                .federation_update_endpoint_state(
                    mount_id,
                    url,
                    endpoint_state(code),
                    false,
                    Some(message),
                    Some(code),
                )
                .await;
        }
    }
}

async fn ensure_mount_limit(state: &Arc<AppState>, user_id: i64) -> Result<(), AppError> {
    let limit = state.settings().settings.federation.max_mounts_per_user as i64;
    if state
        .db
        .federation_count_mounts(user_id)
        .await
        .map_err(AppError::internal)?
        >= limit
    {
        return Err(AppError::TooManyRequests);
    }
    Ok(())
}

async fn remember_mount_token(state: &Arc<AppState>, mount_id: i64, token: &str, grants: &Value) {
    let token_key = auth::sha256_hex(token);
    let token_prefix: String = token.chars().take(10).collect();
    let token_name = grants
        .get("token_name")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(&token_prefix)
        .to_owned();
    let expires_at = grants.get("token_expires_at").and_then(Value::as_i64);
    if let Err(error) = state
        .db
        .federation_upsert_mount_token(mount_id, &token_key, &token_name, &token_prefix, expires_at)
        .await
    {
        tracing::warn!(mount = mount_id, %error, "failed to store remote token metadata");
    }
}

async fn mount_inner(
    state: &Arc<AppState>,
    user: &User,
    urls: &[String],
    token: &str,
    grant_id: i64,
    alias: Option<String>,
) -> Result<(i64, i64, String, String), AppError> {
    let own_instance = state
        .db
        .federation_instance_id()
        .await
        .map_err(AppError::internal)?;
    let mut working: std::collections::HashMap<String, (Value, Value)> =
        std::collections::HashMap::new();
    let mut errors: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    let mut peer_instance_id: Option<String> = None;
    for url in urls {
        match probe_endpoint(state, token, url).await {
            Ok((info, grants)) => {
                let instance = info
                    .get("instance_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if instance.is_empty() {
                    errors.insert(
                        url.clone(),
                        (
                            "OFFLINE".to_owned(),
                            "peer did not return an instance id".to_owned(),
                        ),
                    );
                    continue;
                }
                if instance == own_instance {
                    return Err(AppError::bad_request("cannot mount this instance"));
                }
                if let Some(expected) = peer_instance_id.as_deref()
                    && expected != instance
                {
                    return Err(AppError::bad_request(
                        "all addresses must point to the same FileHub instance",
                    ));
                }
                peer_instance_id = Some(instance);
                if grant_for(&grants, grant_id).is_none() {
                    errors.insert(
                        url.clone(),
                        (
                            "GRANT_REVOKED".to_owned(),
                            "grant is not available".to_owned(),
                        ),
                    );
                    continue;
                }
                working.insert(url.clone(), (info, grants));
            }
            Err(error) => {
                errors.insert(url.clone(), (error.code().to_owned(), error.to_string()));
            }
        }
    }
    let Some(primary_url) = urls.iter().find(|url| working.contains_key(*url)).cloned() else {
        let detail = errors
            .values()
            .next()
            .map(|(_, message)| message.clone())
            .unwrap_or_else(|| "no address is reachable".to_owned());
        return Err(AppError::bad_request(format!(
            "no remote address is reachable: {detail}"
        )));
    };
    let Some(peer_instance_id) = peer_instance_id else {
        return Err(AppError::bad_request(
            "could not identify the remote instance",
        ));
    };
    let (info, grants) = working
        .get(&primary_url)
        .cloned()
        .ok_or_else(|| AppError::internal(anyhow::anyhow!("primary endpoint vanished")))?;
    let grant = grant_for(&grants, grant_id).ok_or(AppError::NotFound)?;
    let label = grant
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or("Remote")
        .to_owned();
    let mode = grant
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("ro")
        .to_owned();
    let owner_name = grant
        .get("owner_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let avatar_version = grant
        .get("avatar_version")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let (allow_public_share, allow_chain_grant) = grant_permissions(grant);
    let chain_depth = grant
        .get("chain_depth")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let chain_path = serde_json::to_string(
        grant
            .get("chain_path")
            .filter(|value| value.as_array().is_some_and(|items| !items.is_empty()))
            .unwrap_or(&json!([peer_instance_id.clone()])),
    )
    .unwrap_or_else(|_| "[]".to_owned());
    let capabilities = grant
        .get("capabilities")
        .cloned()
        .unwrap_or_else(|| info.get("capabilities").cloned().unwrap_or(json!([])));
    let capabilities_json =
        serde_json::to_string(&capabilities).unwrap_or_else(|_| "[]".to_owned());
    let key = crypto::mount_key(&state.db)
        .await
        .map_err(AppError::internal)?;
    let ciphertext = crypto::encrypt(&key, token).map_err(AppError::internal)?;

    // Adding the same instance/grant through another address should update the
    // existing mount instead of creating a second root.
    if let Some(existing) = state
        .db
        .federation_find_mount_by_peer(user.id, &peer_instance_id, grant_id)
        .await
        .map_err(AppError::internal)?
    {
        let owner_changed =
            existing.owner_name != owner_name || existing.avatar_version != avatar_version;
        if owner_changed {
            let _ = state
                .db
                .federation_update_mount_owner(existing.id, &owner_name, avatar_version)
                .await;
            clear_avatar_cache(state);
        }
        let mut merged: Vec<String> = state
            .db
            .federation_list_endpoints(existing.id)
            .await
            .map_err(AppError::internal)?
            .into_iter()
            .map(|endpoint| endpoint.url)
            .collect();
        for url in urls {
            if !merged.contains(url) {
                merged.push(url.clone());
            }
        }
        state
            .db
            .federation_replace_endpoints(existing.id, &merged)
            .await
            .map_err(AppError::internal)?;
        update_endpoint_states(state, existing.id, urls, &working, &errors).await;
        let _ = state
            .db
            .federation_update_mount_token(existing.id, user.id, &ciphertext)
            .await;
        let _ = state
            .db
            .federation_update_mount_capabilities(existing.id, user.id, &capabilities_json)
            .await;
        let _ = state
            .db
            .federation_update_mount_chain(
                existing.id,
                user.id,
                allow_public_share,
                allow_chain_grant,
                chain_depth,
                &chain_path,
            )
            .await;
        if !allow_public_share {
            let _ = revoke_mount_shares(state, user.id, existing.root_id).await;
        }
        if !allow_chain_grant {
            let _ = revoke_mount_grants(state, user.id, existing.root_id).await;
        }
        let active = if working.contains_key(&existing.base_url) {
            existing.base_url.clone()
        } else {
            primary_url.clone()
        };
        let _ = state
            .db
            .federation_set_mount_active_url(existing.id, user.id, &active)
            .await;
        let _ = state
            .db
            .federation_update_mount_state(existing.id, true, None, None)
            .await;
        state.federation_clients.lock().remove(&existing.root_id);
        state.events.publish(
            "roots.changed",
            Some(user.id),
            json!({ "user_id": user.id }),
        );
        remember_mount_token(state, existing.id, token, &grants).await;
        let root = state
            .db
            .find_root(existing.root_id, user.id)
            .await
            .map_err(AppError::internal)?;
        return Ok((
            existing.id,
            existing.root_id,
            root.map(|root| root.alias).unwrap_or(existing.grant_label),
            existing.mode,
        ));
    }

    ensure_mount_limit(state, user.id).await?;
    let alias = alias.unwrap_or_else(|| label.clone());
    let existing_roots = state
        .db
        .list_roots(user.id)
        .await
        .map_err(AppError::internal)?;
    let mut unique = alias.clone();
    let mut suffix = 2;
    while existing_roots.iter().any(|root| root.alias == unique) {
        unique = format!("{alias} ({suffix})");
        suffix += 1;
    }
    let alias = unique;
    let sentinel = format!("/__filehub_remote__/{}", auth::random_token(12));
    let root_id = state
        .db
        .federation_add_remote_root(user.id, &alias, &sentinel, mode != "rw")
        .await
        .map_err(AppError::internal)?;
    let created = async {
        let mount_id = state
            .db
            .federation_create_chained_mount(
                user.id,
                root_id,
                &primary_url,
                grant_id,
                &label,
                &mode,
                info.get("server_version")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                &capabilities_json,
                &ciphertext,
                &owner_name,
                avatar_version,
                &peer_instance_id,
                allow_public_share,
                allow_chain_grant,
                chain_depth,
                &chain_path,
            )
            .await
            .map_err(AppError::internal)?;
        state
            .db
            .federation_bind_root(root_id, mount_id)
            .await
            .map_err(AppError::internal)?;
        Ok::<i64, AppError>(mount_id)
    }
    .await;
    let mount_id = match created {
        Ok(id) => id,
        Err(error) => {
            let _ = state.db.delete_root(root_id, user.id).await;
            return Err(error);
        }
    };
    remember_mount_token(state, mount_id, token, &grants).await;
    state
        .db
        .federation_replace_endpoints(mount_id, urls)
        .await
        .map_err(AppError::internal)?;
    update_endpoint_states(state, mount_id, urls, &working, &errors).await;
    let _ = state
        .db
        .federation_update_mount_state(mount_id, true, None, None)
        .await;
    state.federation_clients.lock().remove(&root_id);
    crate::federation::presence::ensure(state, mount_id);
    Ok((mount_id, root_id, alias, mode))
}

pub async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<CreateMountRequest>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    require_outbound(&state, &current.user)?;
    let urls = requested_urls(request.url.as_deref(), request.urls.as_deref())?;
    let (mount_id, root_id, alias, mode) = mount_inner(
        &state,
        &current.user,
        &urls,
        &request.token,
        request.grant_id,
        request.alias,
    )
    .await?;
    state.events.publish(
        "roots.changed",
        Some(current.user.id),
        json!({ "user_id": current.user.id }),
    );
    state.clear_data_path_cache();
    let mount = state
        .db
        .federation_mount(mount_id, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    Ok(Json(json!({
        "id": mount_id,
        "root_id": root_id,
        "alias": alias,
        "mode": mode,
        "grant_id": request.grant_id,
        "allow_chain_share": mount.allow_chain_share,
        "allow_public_share": mount.allow_public_share,
        "allow_chain_grant": mount.allow_chain_grant,
        "chain_depth": mount.chain_depth,
        "chain_path": serde_json::from_str::<Value>(&mount.chain_path)
            .unwrap_or_else(|_| json!([])),
    })))
}

pub async fn mount_grants(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    require_outbound(&state, &current.user)?;
    let mount = state
        .db
        .federation_mount(id, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    let client = client_for_mount(&state, &mount).await?;
    let value = client.grants().await.map_err(|error| error.into_app())?;
    let mounts = state
        .db
        .federation_list_mounts(current.user.id)
        .await
        .map_err(AppError::internal)?;
    let items: Vec<Value> = value
        .get("grants")
        .and_then(Value::as_array)
        .map(|grants| {
            grants
                .iter()
                .filter_map(|grant| {
                    let grant_id = grant.get("id").and_then(Value::as_i64)?;
                    let existing = mounts
                        .iter()
                        .find(|m| m.base_url == mount.base_url && m.grant_id == grant_id);
                    Some(json!({
                        "id": grant_id,
                        "label": grant.get("label").cloned().unwrap_or(Value::Null),
                        "mode": grant.get("mode").cloned().unwrap_or(Value::Null),
                        "mounted": existing.is_some(),
                        "mount_id": existing.map(|m| m.id),
                        "current": grant_id == mount.grant_id,
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Json(json!({
        "mount_id": mount.id,
        "base_url": mount.base_url,
        "grants": items,
    })))
}

pub async fn attach_grant(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((id, grant_id)): Path<(i64, i64)>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    require_outbound(&state, &current.user)?;
    ensure_mount_limit(&state, current.user.id).await?;
    let source = state
        .db
        .federation_mount(id, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    let mounts = state
        .db
        .federation_list_mounts(current.user.id)
        .await
        .map_err(AppError::internal)?;
    if mounts.iter().any(|m| {
        m.grant_id == grant_id
            && (m.base_url == source.base_url
                || (!m.peer_instance_id.is_empty()
                    && m.peer_instance_id == source.peer_instance_id))
    }) {
        return Err(AppError::Conflict(
            "this grant is already mounted".to_owned(),
        ));
    }
    let key = crypto::mount_key(&state.db)
        .await
        .map_err(AppError::internal)?;
    let token = crypto::decrypt(&key, &source.token_ciphertext)
        .map_err(|_| AppError::RemoteTokenInvalid)?;
    let (mount_id, root_id, alias, mode) = mount_inner(
        &state,
        &current.user,
        std::slice::from_ref(&source.base_url),
        &token,
        grant_id,
        None,
    )
    .await?;
    state.events.publish(
        "roots.changed",
        Some(current.user.id),
        json!({ "user_id": current.user.id }),
    );
    state.clear_data_path_cache();
    Ok(Json(json!({
        "id": mount_id,
        "root_id": root_id,
        "alias": alias,
        "mode": mode,
        "grant_id": grant_id,
    })))
}

pub(crate) async fn health_loop(state: Arc<AppState>) {
    loop {
        let mounts = match state.db.federation_all_mounts().await {
            Ok(mounts) => mounts,
            Err(error) => {
                tracing::warn!(%error, "federation health check could not list mounts");
                tokio::time::sleep(std::time::Duration::from_secs(20)).await;
                continue;
            }
        };
        // Every mount gets its own task and a hard per-mount budget. A dead
        // peer must not hold a shared slot while a healthy mount waits.
        let mut tasks = Vec::with_capacity(mounts.len());
        for mount in mounts {
            let state = Arc::clone(&state);
            tasks.push(tokio::spawn(async move {
                let id = mount.id;
                match tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    refresh_mount_health(&state, &mount),
                )
                .await
                {
                    Ok(Ok(_outcome)) => {}
                    Ok(Err(error)) => {
                        tracing::warn!(mount = id, %error, "federation health check failed");
                    }
                    Err(_) => {
                        tracing::warn!(mount = id, "federation health check timed out");
                        let previous = state.db.federation_mount_any(id).await.ok().flatten();
                        let _ = state
                            .db
                            .federation_update_mount_state(
                                id,
                                false,
                                Some("health check timed out"),
                                Some("TIMEOUT"),
                            )
                            .await;
                        if let Some(mount) = previous {
                            notify_downstream_root_state(
                                &state,
                                &mount,
                                false,
                                Some("TIMEOUT"),
                                Some("health check timed out"),
                            )
                            .await;
                            state.events.publish(
                                "roots.changed",
                                Some(mount.user_id),
                                json!({
                                    "user_id": mount.user_id,
                                    "root_id": mount.root_id,
                                    "online": false,
                                }),
                            );
                        }
                    }
                }
            }));
        }
        for task in tasks {
            let _ = task.await;
        }
        tokio::time::sleep(std::time::Duration::from_secs(20)).await;
    }
}

fn grant_root_offline(value: &Value, grant_id: i64) -> bool {
    value
        .get("grants")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                item.get("id").and_then(Value::as_i64) == Some(grant_id)
                    && item.get("root_online").and_then(Value::as_bool) == Some(false)
            })
        })
}

fn grant_root_error(value: &Value, grant_id: i64) -> Option<String> {
    grant_for(value, grant_id)
        .and_then(|grant| grant.get("root_error"))
        .and_then(Value::as_str)
        .filter(|error| !error.is_empty())
        .map(str::to_owned)
}

fn grant_usable(value: &Value, grant_id: i64) -> bool {
    has_grant(value, grant_id) && !grant_root_offline(value, grant_id)
}

fn has_grant(value: &Value, grant_id: i64) -> bool {
    value
        .get("grants")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item.get("id").and_then(Value::as_i64) == Some(grant_id))
        })
}

fn is_auth_code(code: &str) -> bool {
    matches!(
        code,
        "UNAUTHORIZED" | "TOKEN_REVOKED" | "TOKEN_EXPIRED" | "GRANT_REVOKED"
    )
}

struct EndpointCheck {
    url: String,
    grants: Option<Value>,
    code: String,
    message: String,
    latency_ms: i64,
}

async fn check_mount_endpoint(
    state: &Arc<AppState>,
    mount: &FederationMount,
    url: &str,
) -> EndpointCheck {
    let started = Instant::now();
    let client = match client_for_url(state, mount, url).await {
        Ok(client) => client,
        Err(error) => {
            return EndpointCheck {
                url: url.to_owned(),
                grants: None,
                code: error.code().to_owned(),
                message: error.to_string(),
                latency_ms: started.elapsed().as_millis() as i64,
            };
        }
    };
    match tokio::time::timeout(std::time::Duration::from_secs(10), client.grants()).await {
        Ok(Ok(value)) => {
            if has_grant(&value, mount.grant_id) {
                // A chained grant can carry the upstream's auth error. That is
                // a permanent revocation, not a transient outage: propagate it
                // so the downstream mount is removed immediately.
                if let Some(error) = grant_root_error(&value, mount.grant_id)
                    && is_auth_code(&error)
                {
                    return EndpointCheck {
                        url: url.to_owned(),
                        grants: None,
                        code: error,
                        message: "the upstream grant is revoked".to_owned(),
                        latency_ms: started.elapsed().as_millis() as i64,
                    };
                }
                // The peer still lists the grant, but a chained grant can be
                // unusable because its own upstream is offline. Trust the
                // peer's root state instead of marking the mount online and
                // immediately flipping it back on the next probe.
                if grant_root_offline(&value, mount.grant_id) {
                    return EndpointCheck {
                        url: url.to_owned(),
                        grants: None,
                        code: "UPSTREAM_OFFLINE".to_owned(),
                        message: "the upstream directory is offline".to_owned(),
                        latency_ms: started.elapsed().as_millis() as i64,
                    };
                }
                EndpointCheck {
                    url: url.to_owned(),
                    grants: Some(value),
                    code: String::new(),
                    message: String::new(),
                    latency_ms: started.elapsed().as_millis() as i64,
                }
            } else {
                EndpointCheck {
                    url: url.to_owned(),
                    grants: None,
                    code: "GRANT_REVOKED".to_owned(),
                    message: "grant is no longer available".to_owned(),
                    latency_ms: started.elapsed().as_millis() as i64,
                }
            }
        }
        Ok(Err(error)) => EndpointCheck {
            url: url.to_owned(),
            grants: None,
            code: error.code,
            message: error.message,
            latency_ms: started.elapsed().as_millis() as i64,
        },
        Err(_) => EndpointCheck {
            url: url.to_owned(),
            grants: None,
            code: "OFFLINE".to_owned(),
            message: "peer check timed out".to_owned(),
            latency_ms: 0,
        },
    }
}

struct HealthOutcome {
    online: bool,
    removed: bool,
    code: Option<String>,
    message: Option<String>,
    active_url: Option<String>,
    latency_ms: i64,
}

async fn refresh_mount_health(
    state: &Arc<AppState>,
    mount: &FederationMount,
) -> Result<HealthOutcome, AppError> {
    let mut urls: Vec<String> = state
        .db
        .federation_list_endpoints(mount.id)
        .await
        .map_err(AppError::internal)?
        .into_iter()
        .map(|endpoint| endpoint.url)
        .collect();
    if urls.is_empty() {
        urls.push(mount.base_url.clone());
        state
            .db
            .federation_replace_endpoints(mount.id, &urls)
            .await
            .map_err(AppError::internal)?;
    }

    let checks = futures_util::future::join_all(
        urls.iter()
            .map(|url| check_mount_endpoint(state, mount, url)),
    )
    .await;

    let mut working: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    let mut failures: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    for check in &checks {
        if let Some(grants) = &check.grants {
            working.insert(check.url.clone(), grants.clone());
        } else {
            failures.insert(
                check.url.clone(),
                (check.code.clone(), check.message.clone()),
            );
        }
    }
    let working_check = checks.iter().find(|check| check.grants.is_some());
    if let Some(active) = working_check {
        // The token authenticated but no longer lists this grant: it was
        // revoked, or the shared directory disappeared. Keeping the mount
        // online would make every browse fail with GRANT_REVOKED.
        if active
            .grants
            .as_ref()
            .and_then(|grants| grant_for(grants, mount.grant_id))
            .is_none()
        {
            // The token authenticated but the grant is gone: this is a
            // confirmed revocation, not a transient failure. Remove the mount
            // so the sidebar does not keep a directory that can never work.
            // Transient failures never reach this branch.
            let code = "GRANT_REVOKED";
            let message = "the shared grant is no longer available";
            let _ = remove_mount(state, mount.user_id, mount, Some(code)).await;
            return Ok(HealthOutcome {
                online: false,
                removed: true,
                code: Some(code.to_owned()),
                message: Some(message.to_owned()),
                active_url: None,
                latency_ms: active.latency_ms,
            });
        }
        let mut active_url = mount.base_url.clone();
        let mut active_changed = false;
        let mut grant_changed = false;
        for check in &checks {
            if check.grants.is_some() {
                state
                    .db
                    .federation_update_endpoint_state(
                        mount.id, &check.url, "online", true, None, None,
                    )
                    .await
                    .map_err(AppError::internal)?;
            } else {
                state
                    .db
                    .federation_update_endpoint_state(
                        mount.id,
                        &check.url,
                        endpoint_state(&check.code),
                        false,
                        Some(&check.message),
                        Some(&check.code),
                    )
                    .await
                    .map_err(AppError::internal)?;
            }
        }
        // Prefer the first healthy address in priority order. This also
        // provides failback when the LAN address recovers.
        if active.url != mount.base_url {
            active_url = active.url.clone();
            active_changed = true;
            state
                .db
                .federation_set_mount_active_url(mount.id, mount.user_id, &active_url)
                .await
                .map_err(AppError::internal)?;
            state.federation_clients.lock().remove(&mount.root_id);
        }
        if mount.peer_instance_id.is_empty()
            && let Ok(client) = client_for_url(state, mount, &active.url).await
            && let Ok(info) = client.info().await
            && let Some(instance) = info.get("instance_id").and_then(Value::as_str)
        {
            let _ = state
                .db
                .federation_set_mount_peer_instance(mount.id, instance)
                .await;
        }
        // The health pass already fetched the grant; apply mode, label,
        // owner, capability and chain-permission changes from the same snapshot
        // so downgrades and revocations propagate within one 20-second pass.
        if let Some(grants) = &active.grants
            && let Some(grant) = grant_for(grants, mount.grant_id)
        {
            match apply_grant_metadata(state, mount, grant).await {
                Ok(changed) => grant_changed = changed,
                Err(error) => {
                    tracing::warn!(
                        mount = mount.id,
                        %error,
                        "failed to apply refreshed grant metadata"
                    );
                }
            }
        }
        state
            .db
            .federation_update_mount_state(mount.id, true, None, None)
            .await
            .map_err(AppError::internal)?;
        let recovered = mount.last_error_code.is_some();
        if recovered {
            notify_downstream_root_state(state, mount, true, None, None).await;
        }
        if active_changed || grant_changed || recovered {
            state.events.publish(
                "roots.changed",
                Some(mount.user_id),
                json!({ "user_id": mount.user_id, "root_id": mount.root_id, "online": true }),
            );
        }
        return Ok(HealthOutcome {
            online: true,
            removed: false,
            code: None,
            message: None,
            active_url: Some(active_url),
            latency_ms: active.latency_ms,
        });
    }

    for check in &checks {
        state
            .db
            .federation_update_endpoint_state(
                mount.id,
                &check.url,
                endpoint_state(&check.code),
                false,
                Some(&check.message),
                Some(&check.code),
            )
            .await
            .map_err(AppError::internal)?;
    }
    let all_auth = !checks.is_empty() && checks.iter().all(|check| is_auth_code(&check.code));
    let first = checks.first();
    let code = first.map(|check| check.code.clone());
    let message = first.map(|check| check.message.clone());
    if all_auth {
        let reason = checks
            .iter()
            .find(|check| check.code == "GRANT_REVOKED")
            .map(|check| check.code.clone())
            .or_else(|| code.clone())
            .unwrap_or_else(|| "GRANT_REVOKED".to_owned());
        // Every address answered with an auth error: the peer confirmed the
        // token/grant is dead. Remove it; timeouts and transport errors take
        // the "mark offline" path below instead.
        let _ = remove_mount(state, mount.user_id, mount, Some(&reason)).await;
        return Ok(HealthOutcome {
            online: false,
            removed: true,
            code: Some(reason),
            message,
            active_url: None,
            latency_ms: first.map(|check| check.latency_ms).unwrap_or_default(),
        });
    }
    notify_downstream_root_state(state, mount, false, code.as_deref(), message.as_deref()).await;
    state
        .db
        .federation_update_mount_state(mount.id, false, message.as_deref(), code.as_deref())
        .await
        .map_err(AppError::internal)?;
    if mount.last_error_code.is_none() && mount.last_ok_at.is_some() {
        state.events.publish(
            "roots.changed",
            Some(mount.user_id),
            json!({ "user_id": mount.user_id, "root_id": mount.root_id, "online": false }),
        );
    }
    Ok(HealthOutcome {
        online: false,
        removed: false,
        code,
        message,
        active_url: None,
        latency_ms: first.map(|check| check.latency_ms).unwrap_or_default(),
    })
}

fn mount_avatar_key(mount: &FederationMount) -> String {
    let identity = format!(
        "{}:{}:{}:{}",
        mount.peer_instance_id, mount.grant_id, mount.owner_name, mount.avatar_version
    );
    auth::sha256_hex(&identity)[..32].to_owned()
}

pub(crate) fn clear_avatar_cache(state: &Arc<AppState>) {
    let dir = state
        .settings()
        .settings
        .cache_dir
        .join("federation-avatars");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let _ = std::fs::remove_file(entry.path());
    }
}

fn directory_size(path: &std::path::Path) -> u64 {
    let mut total = 0_u64;
    let mut stack = vec![path.to_path_buf()];
    let mut visited = 0_usize;
    while let Some(dir) = stack.pop() {
        visited += 1;
        if visited > 100_000 {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_dir() {
                stack.push(entry.path());
            } else {
                total = total.saturating_add(metadata.len());
            }
        }
    }
    total
}

fn capability_refresh_seen() -> &'static Mutex<HashMap<i64, i64>> {
    static SEEN: OnceLock<Mutex<HashMap<i64, i64>>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(HashMap::new()))
}

fn grant_refresh_seen() -> &'static Mutex<HashMap<i64, i64>> {
    static SEEN: OnceLock<Mutex<HashMap<i64, i64>>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Refresh one mount's grant metadata in the background.
///
/// The settings page used to call `GET /remote/mounts?refresh=true` and wait
/// for every mount, with an 8s timeout each: one unreachable peer froze the
/// whole page for seconds. Callers now get the cached row immediately and the
/// refresh lands in the database for the next read.
fn schedule_grant_refresh(state: &Arc<AppState>, mount: &FederationMount) {
    let now = crate::db::unix_now();
    {
        let mut seen = grant_refresh_seen()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if now.saturating_sub(seen.get(&mount.id).copied().unwrap_or(0)) < 10 {
            return;
        }
        seen.insert(mount.id, now);
    }
    let state = Arc::clone(state);
    let mount = mount.clone();
    tokio::spawn(async move {
        match tokio::time::timeout(Duration::from_secs(10), refresh_mount_grant(&state, &mount))
            .await
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::debug!(mount = mount.id, %error, "failed to refresh grant metadata")
            }
            Err(_) => tracing::debug!(mount = mount.id, "refreshing grant metadata timed out"),
        }
    });
}

fn schedule_capability_refresh(state: &Arc<AppState>, mount: &FederationMount) {
    let now = crate::db::unix_now();
    {
        let mut seen = capability_refresh_seen()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if now - seen.get(&mount.id).copied().unwrap_or(0) < 300 {
            return;
        }
        seen.insert(mount.id, now);
    }
    refresh_capabilities_now(state, mount);
}

/// Fetch the peer capability list without the periodic throttle. Used when the
/// peer tells us its capabilities changed.
pub(crate) fn refresh_capabilities_now(state: &Arc<AppState>, mount: &FederationMount) {
    let state = Arc::clone(state);
    let mount = mount.clone();
    tokio::spawn(async move {
        let Ok(client) = client_for_mount(&state, &mount).await else {
            return;
        };
        let Ok(info) = client.info().await else {
            return;
        };
        let capabilities = client
            .grants()
            .await
            .ok()
            .and_then(|value| {
                value
                    .get("grants")
                    .and_then(Value::as_array)
                    .and_then(|grants| {
                        grants.iter().find(|grant| {
                            grant.get("id").and_then(Value::as_i64) == Some(mount.grant_id)
                        })
                    })
                    .and_then(|grant| grant.get("capabilities").cloned())
            })
            .unwrap_or_else(|| {
                info.get("capabilities")
                    .cloned()
                    .unwrap_or_else(|| json!([]))
            });
        let encoded = serde_json::to_string(&capabilities).unwrap_or_else(|_| "[]".to_owned());
        let _ = state
            .db
            .federation_update_mount_capabilities(mount.id, mount.user_id, &encoded)
            .await;
        state.events.publish(
            "roots.changed",
            Some(mount.user_id),
            json!({ "user_id": mount.user_id, "root_id": mount.root_id }),
        );
    });
}

fn build_mount_token_meta(mount: &FederationMount, raw: &str) -> FederationMountToken {
    let token_key = if raw.is_empty() {
        format!("mount-{}", mount.id)
    } else {
        auth::sha256_hex(raw)
    };
    let token_prefix: String = raw.chars().take(10).collect();
    let token_name = if token_prefix.is_empty() {
        format!("令牌 {}", mount.id)
    } else {
        token_prefix.clone()
    };
    FederationMountToken {
        mount_id: mount.id,
        token_key,
        token_name,
        token_prefix,
        expires_at: None,
    }
}

#[derive(Debug, Deserialize)]
pub struct MountListQuery {
    refresh: Option<bool>,
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<MountListQuery>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    let mounts = state
        .db
        .federation_list_mounts(current.user.id)
        .await
        .map_err(AppError::internal)?;
    if query.refresh.unwrap_or(false) {
        for mount in &mounts {
            schedule_grant_refresh(&state, mount);
        }
    }
    let roots: std::collections::HashMap<i64, crate::db::Root> = state
        .db
        .list_roots(current.user.id)
        .await
        .map_err(AppError::internal)?
        .into_iter()
        .map(|root| (root.id, root))
        .collect();
    let mut tokens = state
        .db
        .federation_list_mount_tokens(current.user.id)
        .await
        .map_err(AppError::internal)?;
    let missing: Vec<FederationMount> = mounts
        .iter()
        .filter(|mount| !tokens.contains_key(&mount.id))
        .cloned()
        .collect();
    if !missing.is_empty() {
        let key = crypto::mount_key(&state.db)
            .await
            .map_err(AppError::internal)?;
        for mount in missing {
            let raw = crypto::decrypt(&key, &mount.token_ciphertext).unwrap_or_default();
            let meta = build_mount_token_meta(&mount, &raw);
            let _ = state
                .db
                .federation_upsert_mount_token(
                    mount.id,
                    &meta.token_key,
                    &meta.token_name,
                    &meta.token_prefix,
                    meta.expires_at,
                )
                .await;
            tokens.insert(mount.id, meta);
        }
    }
    let endpoints_by_mount = state
        .db
        .federation_list_endpoints_for_user(current.user.id)
        .await
        .map_err(AppError::internal)?;
    let cache_dir = state.settings().settings.cache_dir.clone();
    let thumb_dirs: Vec<std::path::PathBuf> = mounts
        .iter()
        .map(|mount| {
            cache_dir
                .join("federation-thumbs")
                .join(mount.id.to_string())
        })
        .collect();
    let thumb_sizes = tokio::task::spawn_blocking(move || {
        thumb_dirs
            .into_iter()
            .map(|dir| directory_size(&dir))
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|error| {
        AppError::internal(anyhow::anyhow!("thumbnail cache scan task failed: {error}"))
    })?;
    let mut items = Vec::with_capacity(mounts.len());
    for (mount, thumb_cache_bytes) in mounts.into_iter().zip(thumb_sizes) {
        schedule_capability_refresh(&state, &mount);
        let root = roots.get(&mount.root_id);
        let token_meta = tokens
            .get(&mount.id)
            .cloned()
            .unwrap_or_else(|| build_mount_token_meta(&mount, ""));
        let state_name = match mount.last_error_code.as_deref() {
            Some("TOKEN_REVOKED" | "TOKEN_EXPIRED") => "token_invalid",
            Some("GRANT_REVOKED") => "grant_revoked",
            Some("REMOTE_ROOT_UNSUPPORTED") => "unsupported",
            Some("UPSTREAM_OFFLINE") => "upstream_offline",
            Some(_) => "offline",
            None if mount.last_error.is_some() => "offline",
            None => "online",
        };
        let endpoints = endpoints_by_mount
            .get(&mount.id)
            .cloned()
            .unwrap_or_default();
        let addresses: Vec<Value> = endpoints
            .iter()
            .map(|endpoint| {
                json!({
                    "url": endpoint.url,
                    "state": endpoint.state,
                    "last_ok_at": endpoint.last_ok_at,
                    "last_error": endpoint.last_error,
                    "last_error_code": endpoint.last_error_code,
                    "active": endpoint.url == mount.base_url,
                })
            })
            .collect();
        items.push(json!({
            "id": mount.id,
            "root_id": mount.root_id,
            "alias": root.map(|root| root.alias.clone()).unwrap_or_default(),
            "base_url": mount.base_url,
            "addresses": addresses,
            "grant_id": mount.grant_id,
            "grant_label": mount.grant_label,
            "mode": mount.mode,
            "owner_name": mount.owner_name,
            "avatar_version": mount.avatar_version,
            "avatar_key": mount_avatar_key(&mount),
            "token_key": token_meta.token_key,
            "token_name": token_meta.token_name,
            "token_prefix": token_meta.token_prefix,
            "token_expires_at": token_meta.expires_at,
            "peer_version": mount.peer_version,
            "capabilities": serde_json::from_str::<Value>(&mount.capabilities)
                .unwrap_or_else(|_| json!([])),
            "thumb_cache_bytes": thumb_cache_bytes,
            "state": state_name,
            "last_ok_at": mount.last_ok_at,
            "last_error": mount.last_error,
            "last_error_code": mount.last_error_code,
            "allow_chain_share": mount.allow_chain_share,
            "allow_public_share": mount.allow_public_share,
            "allow_chain_grant": mount.allow_chain_grant,
            "chain_depth": mount.chain_depth,
            "chain_path": serde_json::from_str::<Value>(&mount.chain_path)
                .unwrap_or_else(|_| json!([])),
            "created_at": mount.created_at,
        }));
    }
    Ok(Json(json!({ "mounts": items })))
}

pub(crate) async fn remove_mount(
    state: &Arc<AppState>,
    user_id: i64,
    mount: &FederationMount,
    reason: Option<&str>,
) -> Result<bool, AppError> {
    if let Ok(client) = client_for_mount(state, mount).await
        && let Ok(uploads) = state.db.uploads_for_root(user_id, mount.root_id).await
    {
        for upload in uploads {
            if let Some(peer_id) = upload.remote_upload_id.as_deref() {
                let _ = client.cancel_upload(peer_id).await;
            }
            let _ = state.db.delete_upload(&upload.id, user_id).await;
        }
    }
    let limit = state
        .settings()
        .settings
        .federation
        .stream_concurrency
        .max(1) as u32;
    let stream_semaphore = state.federation_streams.lock().get(&mount.id).cloned();
    if let Some(semaphore) = stream_semaphore {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Ok(permit) = semaphore.clone().try_acquire_many_owned(limit) {
                drop(permit);
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
    if let Ok(grants) = state.db.federation_list_grants(user_id).await {
        for grant in grants
            .iter()
            .filter(|grant| grant.root_id == mount.root_id && !grant.revoked)
        {
            crate::federation::presence::notify_grant(
                state,
                user_id,
                grant.id,
                "grant.revoked",
                json!({ "grant": grant.id }),
            );
        }
    }
    crate::federation::presence::stop(state, mount.id);
    let revoked_shares = state
        .db
        .federation_delete_mount(mount.id, user_id)
        .await
        .map_err(AppError::internal)?;
    let Some(revoked_shares) = revoked_shares else {
        return Ok(false);
    };
    for share_id in revoked_shares {
        state
            .events
            .publish("share.revoked", Some(user_id), json!({ "id": share_id }));
        state
            .events
            .publish_share("share.revoked", share_id, json!({ "id": share_id }));
    }
    state.federation_clients.lock().remove(&mount.root_id);
    state.federation_streams.lock().remove(&mount.id);
    state
        .federation_cache
        .lock()
        .retain(|key, _| key.0 != mount.root_id);
    state
        .federation_dir_sizes
        .lock()
        .retain(|key, _| key.0 != mount.root_id);
    let thumb_dir = state
        .settings()
        .settings
        .cache_dir
        .join("federation-thumbs")
        .join(mount.id.to_string());
    let _ = tokio::fs::remove_dir_all(thumb_dir).await;
    clear_avatar_cache(state);
    state.events.publish(
        "roots.changed",
        Some(user_id),
        json!({ "user_id": user_id }),
    );
    if let Some(reason) = reason {
        state.events.publish(
            "remote.unmounted",
            Some(user_id),
            json!({
                "user_id": user_id,
                "root_id": mount.root_id,
                "mount_id": mount.id,
                "alias": mount.grant_label,
                "reason": reason,
            }),
        );
    }
    Ok(true)
}

#[derive(Debug, Deserialize)]
pub struct UpdateAddressesRequest {
    urls: Vec<String>,
}

pub async fn update_addresses(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<UpdateAddressesRequest>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    require_outbound(&state, &current.user)?;
    let mount = state
        .db
        .federation_mount(id, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    let urls = requested_urls(None, Some(&request.urls))?;
    let key = crypto::mount_key(&state.db)
        .await
        .map_err(AppError::internal)?;
    let token =
        crypto::decrypt(&key, &mount.token_ciphertext).map_err(|_| AppError::TokenRevoked)?;
    let own_instance = state
        .db
        .federation_instance_id()
        .await
        .map_err(AppError::internal)?;
    let mut working: std::collections::HashMap<String, (Value, Value)> =
        std::collections::HashMap::new();
    let mut errors: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    let mut instance: Option<String> = if mount.peer_instance_id.is_empty() {
        None
    } else {
        Some(mount.peer_instance_id.clone())
    };
    for url in &urls {
        match probe_endpoint(&state, &token, url).await {
            Ok((info, grants)) => {
                let found = info
                    .get("instance_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if found.is_empty() || found == own_instance {
                    errors.insert(
                        url.clone(),
                        (
                            "BAD_REQUEST".to_owned(),
                            "address does not identify a remote FileHub instance".to_owned(),
                        ),
                    );
                    continue;
                }
                if let Some(expected) = instance.as_deref()
                    && expected != found
                {
                    return Err(AppError::bad_request(
                        "all addresses must point to the same FileHub instance",
                    ));
                }
                instance = Some(found);
                if grant_for(&grants, mount.grant_id).is_none() {
                    errors.insert(
                        url.clone(),
                        (
                            "GRANT_REVOKED".to_owned(),
                            "grant is not available".to_owned(),
                        ),
                    );
                    continue;
                }
                working.insert(url.clone(), (info, grants));
            }
            Err(error) => {
                errors.insert(url.clone(), (error.code().to_owned(), error.to_string()));
            }
        }
    }
    let Some(active) = urls.iter().find(|url| working.contains_key(*url)).cloned() else {
        let detail = errors
            .values()
            .next()
            .map(|(_, message)| message.clone())
            .unwrap_or_else(|| "no address is reachable".to_owned());
        return Err(AppError::bad_request(format!(
            "no remote address is reachable: {detail}"
        )));
    };
    if let Some(instance) = instance
        && mount.peer_instance_id.is_empty()
    {
        let _ = state
            .db
            .federation_set_mount_peer_instance(mount.id, &instance)
            .await;
    }
    state
        .db
        .federation_replace_endpoints(mount.id, &urls)
        .await
        .map_err(AppError::internal)?;
    update_endpoint_states(&state, mount.id, &urls, &working, &errors).await;
    state
        .db
        .federation_set_mount_active_url(mount.id, current.user.id, &active)
        .await
        .map_err(AppError::internal)?;
    state
        .db
        .federation_update_mount_state(mount.id, true, None, None)
        .await
        .map_err(AppError::internal)?;
    state.federation_clients.lock().remove(&mount.root_id);
    state.events.publish(
        "roots.changed",
        Some(current.user.id),
        json!({ "user_id": current.user.id }),
    );
    state.clear_data_path_cache();
    Ok(Json(json!({ "ok": true, "active_url": active })))
}

pub async fn avatar(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    let mount = state
        .db
        .federation_mount(id, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    if mount.avatar_version <= 0 {
        return Err(AppError::NotFound);
    }
    let cache_dir = state
        .settings()
        .settings
        .cache_dir
        .join("federation-avatars");
    let avatar_key = mount_avatar_key(&mount);
    let cache_path = cache_dir.join(format!("{avatar_key}.jpg"));
    if let Ok(bytes) = tokio::fs::read(&cache_path).await {
        return Response::builder()
            .status(StatusCode::OK)
            .header(axum::http::header::CONTENT_TYPE, "image/jpeg")
            .header(axum::http::header::CACHE_CONTROL, "private, no-store")
            .body(axum::body::Body::from(bytes))
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)));
    }
    let client = client_for_mount(&state, &mount).await?;
    let response = client
        .avatar(mount.grant_id)
        .await
        .map_err(|error| error.into_app())?;
    let bytes = response
        .bytes()
        .await
        .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
    if bytes.len() > 2 * 1024 * 1024 {
        return Err(AppError::NotFound);
    }
    let _ = crate::platform::create_private_dir_all(&cache_dir);
    let _ = crate::platform::write_private_file(&cache_path, &bytes);
    Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, "image/jpeg")
        .header(axum::http::header::CACHE_CONTROL, "private, no-store")
        .body(axum::body::Body::from(bytes))
        .map_err(|error| AppError::internal(anyhow::anyhow!(error)))
}

pub async fn delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    let mount = state
        .db
        .federation_mount(id, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    let deleted = remove_mount(&state, current.user.id, &mount, None).await?;
    if !deleted {
        return Err(AppError::NotFound);
    }
    state.clear_data_path_cache();
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub async fn test(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    let mount = state
        .db
        .federation_mount(id, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    let outcome = refresh_mount_health(&state, &mount).await?;
    let mut server_version = Value::Null;
    if outcome.online
        && let Some(active_url) = outcome.active_url.as_deref()
        && let Ok(client) = client_for_url(&state, &mount, active_url).await
        && let Ok(info) = client.info().await
    {
        server_version = info.get("server_version").cloned().unwrap_or(Value::Null);
        if let Some(version) = server_version
            .as_str()
            .map(str::trim)
            .filter(|version| !version.is_empty())
        {
            let _ = state
                .db
                .federation_update_mount_peer_version(current.user.id, &mount.base_url, version)
                .await;
        }
        let capabilities = info
            .get("capabilities")
            .cloned()
            .unwrap_or_else(|| json!([]));
        let _ = state
            .db
            .federation_update_mount_capabilities(
                id,
                current.user.id,
                &serde_json::to_string(&capabilities).unwrap_or_else(|_| "[]".to_owned()),
            )
            .await;
    }
    let mut ok = outcome.online;
    let mut latency_ms = if outcome.online {
        outcome.latency_ms
    } else {
        0
    };
    let mut code = outcome.code.clone();
    let mut message = outcome.message.clone();
    if outcome.online {
        let _ = refresh_mount_grant(&state, &mount).await;
        crate::federation::presence::ensure(&state, id);
        let refreshed = state
            .db
            .federation_mount(id, current.user.id)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| mount.clone());
        if refreshed.chain_depth > 0 {
            let started = Instant::now();
            let probe = match client_for_mount(&state, &refreshed).await {
                Ok(client) => Some(client.stat(refreshed.grant_id, "").await),
                Err(_) => None,
            };
            match probe {
                Some(Ok(_)) => latency_ms = started.elapsed().as_millis() as i64,
                Some(Err(error)) => {
                    ok = false;
                    code = Some(error.code.clone());
                    message = Some(error.message.clone());
                    let _ = state
                        .db
                        .federation_update_mount_state(
                            id,
                            false,
                            Some(&error.message),
                            Some(&error.code),
                        )
                        .await;
                    state.events.publish(
                        "roots.changed",
                        Some(current.user.id),
                        json!({
                            "user_id": current.user.id,
                            "root_id": refreshed.root_id,
                            "online": false,
                        }),
                    );
                }
                None => {
                    ok = false;
                    code = Some("OFFLINE".to_owned());
                    message = Some("peer client unavailable".to_owned());
                }
            }
        }
    }
    state.clear_data_path_cache();
    Ok(Json(json!({
        "ok": ok,
        "removed": outcome.removed,
        "latency_ms": latency_ms,
        "code": code,
        "message": message,
        "active_url": outcome.active_url,
        "server_version": server_version,
    })))
}

#[derive(Debug, Deserialize)]
pub struct ReauthRequest {
    token: String,
}

pub async fn reauth(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<ReauthRequest>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    let mount = state
        .db
        .federation_mount(id, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    let mut urls: Vec<String> = state
        .db
        .federation_list_endpoints(mount.id)
        .await
        .map_err(AppError::internal)?
        .into_iter()
        .map(|endpoint| endpoint.url)
        .collect();
    if urls.is_empty() {
        urls.push(mount.base_url.clone());
    }
    let mut last_error: Option<AppError> = None;
    let mut verified = false;
    for url in urls {
        let target = match target_for(&state, &url).await {
            Ok(target) => target,
            Err(error) => {
                last_error = Some(error);
                continue;
            }
        };
        let client = match PeerClient::new(
            &url,
            &target.host,
            target.ip,
            target.port,
            Some(&request.token),
            state.settings().settings.federation.request_timeout_seconds,
        ) {
            Ok(client) => client,
            Err(error) => {
                last_error = Some(AppError::internal(error));
                continue;
            }
        };
        match client.grants().await {
            Ok(_) => {
                verified = true;
                break;
            }
            Err(error) => last_error = Some(error.into_app()),
        }
    }
    if !verified {
        return Err(last_error.unwrap_or(AppError::TokenRevoked));
    }
    let key = crypto::mount_key(&state.db)
        .await
        .map_err(AppError::internal)?;
    let ciphertext = crypto::encrypt(&key, &request.token).map_err(AppError::internal)?;
    state
        .db
        .federation_update_mount_token(id, current.user.id, &ciphertext)
        .await
        .map_err(AppError::internal)?;
    state.federation_clients.lock().remove(&mount.root_id);
    crate::federation::presence::ensure(&state, id);
    state.clear_data_path_cache();
    Ok(Json(json!({ "ok": true })))
}

pub async fn activity(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    let rows = state
        .db
        .federation_activity(current.user.id, 50)
        .await
        .map_err(AppError::internal)?;
    let activity: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "op": row.op,
                "path": row.path,
                "status": row.status,
                "bytes": row.bytes,
                "created_at": row.created_at,
            })
        })
        .collect();
    Ok(Json(json!({ "activity": activity })))
}

#[derive(Debug, Deserialize)]
pub struct ThumbWarmRequest {
    root: i64,
    paths: Vec<String>,
    width: Option<u32>,
}

pub async fn thumb_warm(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<ThumbWarmRequest>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    let root = state
        .db
        .find_root(request.root, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    if !root.is_remote() {
        return Err(AppError::bad_request("root is not a remote mount"));
    }
    let settings = state.settings();
    if !settings.settings.federation.enabled_outbound || !current.user.feature_federation_mount {
        return Err(AppError::Forbidden);
    }
    if !settings.settings.federation.thumb_warm {
        return Ok(Json(json!({
            "queued": 0,
            "cached": 0,
            "skipped": 0,
            "disabled": true,
        })));
    }
    if request.paths.is_empty() || request.paths.len() > 500 {
        return Err(AppError::bad_request("paths must contain 1-500 items"));
    }
    let width = request.width.unwrap_or(256).clamp(16, 1024);
    crate::federation::proxy::thumb_warm(&state, current.user.id, &root, &request.paths, width)
        .await
}

#[derive(Debug, Deserialize)]
pub struct RenameMountRequest {
    alias: String,
}

#[derive(Debug, Deserialize)]
pub struct MountModeRequest {
    mode: String,
}

pub async fn update_mode(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<MountModeRequest>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    require_outbound(&state, &current.user)?;
    if !matches!(request.mode.as_str(), "ro" | "rw") {
        return Err(AppError::bad_request("mode must be ro or rw"));
    }
    let mount = state
        .db
        .federation_mount(id, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    // The remote grant is authoritative. A locally read-only mount may be
    // upgraded only when the peer still exposes the grant as read-write.
    if request.mode == "rw" && mount.mode != "rw" {
        let client = client_for_mount(&state, &mount).await?;
        let grants = client.grants().await.map_err(|error| error.into_app())?;
        let grant = grant_for(&grants, mount.grant_id).ok_or(AppError::RemoteGrantRevoked)?;
        if grant.get("mode").and_then(Value::as_str) != Some("rw") {
            return Err(AppError::bad_request(
                "remote grant is read-only; cannot switch to read-write",
            ));
        }
    }
    let changed = state
        .db
        .federation_set_mount_mode(id, current.user.id, &request.mode)
        .await
        .map_err(AppError::internal)?;
    if !changed {
        return Err(AppError::NotFound);
    }
    if request.mode == "ro" {
        let change = state
            .db
            .federation_downgrade_root(current.user.id, mount.root_id)
            .await
            .map_err(AppError::internal)?;
        notify_mode_downgrades(&state, current.user.id, &change);
        crate::federation::proxy::invalidate_root(&state, mount.root_id);
    }
    state.events.publish(
        "roots.changed",
        Some(current.user.id),
        json!({ "user_id": current.user.id, "root_id": mount.root_id }),
    );
    state.clear_data_path_cache();
    Ok(Json(json!({ "id": id, "mode": request.mode })))
}

#[derive(Debug, Deserialize)]
pub struct RenameTokenRequest {
    name: String,
}

pub async fn rename_token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<RenameTokenRequest>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    require_outbound(&state, &current.user)?;
    let name = request.name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(AppError::bad_request("name must contain 1-64 characters"));
    }
    let changed = state
        .db
        .federation_rename_mount_token(id, current.user.id, name)
        .await
        .map_err(AppError::internal)?;
    if !changed {
        return Err(AppError::NotFound);
    }
    Ok(Json(json!({ "id": id, "name": name })))
}

pub async fn rename(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<RenameMountRequest>,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    require_outbound(&state, &current.user)?;
    let alias = request.alias.trim();
    if alias.is_empty() || alias.chars().count() > 64 {
        return Err(AppError::bad_request("alias must contain 1-64 characters"));
    }
    let changed = state
        .db
        .federation_update_mount_alias(id, current.user.id, alias)
        .await
        .map_err(AppError::internal)?;
    if !changed {
        return Err(AppError::NotFound);
    }
    state.events.publish(
        "roots.changed",
        Some(current.user.id),
        json!({ "user_id": current.user.id }),
    );
    Ok(Json(json!({ "id": id, "alias": alias })))
}
