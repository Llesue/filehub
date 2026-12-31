use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

use crate::auth;
use crate::db::{IndexCursor, Root, unix_now};
use crate::error::AppError;
use crate::federation::client::PeerSearch;
use crate::federation::data::DataLink;
use crate::federation::db::{FederationGrant, FederationToken};
use crate::fsops;
use crate::pathresolver;
use crate::search::{parse_search_spec, root_path_bounds};
use crate::state::AppState;

pub const REPOSITORY: &str = "https://github.com/Llesue/filehub";
/// Upper bound for a single remote directory-size walk.
const DIR_SIZE_MAX_ENTRIES: u64 = 50_000;
const DIR_SIZE_BUDGET: Duration = Duration::from_secs(8);
pub const CAPABILITIES: &[&str] = &[
    "list",
    "stat",
    "download",
    "thumb",
    "thumb-warm",
    "dir-size",
    "search",
    "search-path",
    "search-terms",
    "mkdir",
    "touch",
    "rename",
    "copy",
    "move",
    "delete",
    "uploads",
    "stream-upload",
    "unzip",
    "archive-zip",
    "audio-info",
    "chained-sharing",
    "zip-stream",
    "data-ws",
    "webrtc",
    "delegate",
    "direct-session",
    "probe-upload-rx",
];

struct PeerAuth {
    token: FederationToken,
    grants: Vec<FederationGrant>,
}

impl PeerAuth {
    async fn grant(&self, state: &Arc<AppState>, id: i64) -> Result<&FederationGrant, AppError> {
        if let Some(grant) = self.grants.iter().find(|grant| grant.id == id) {
            return Ok(grant);
        }
        if state
            .db
            .federation_grant_revoked(id, self.token.user_id)
            .await
            .map_err(AppError::internal)?
        {
            return Err(AppError::GrantRevoked);
        }
        Err(AppError::Forbidden)
    }
}

async fn authenticate(state: &Arc<AppState>, headers: &HeaderMap) -> Result<PeerAuth, AppError> {
    let raw = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    if !raw.starts_with("fhfed_") {
        return Err(AppError::Unauthorized);
    }
    let hash = auth::sha256_hex(raw);
    let token = state
        .db
        .federation_find_token(&hash)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::Unauthorized)?;
    if token.revoked {
        return Err(AppError::TokenRevoked);
    }
    if token
        .expires_at
        .is_some_and(|expires| expires <= unix_now())
    {
        return Err(AppError::TokenExpired);
    }
    let mut parent_mode_is_ro = false;
    if let (Some(parent_token), Some(parent_grant)) =
        (token.delegated_from_token, token.delegated_from_grant)
    {
        // A delegated token dies with the token that introduced it or with
        // the grant it was derived from, even before its own TTL. It must
        // also immediately follow parent mode and chained-sharing changes.
        let parent_alive = state
            .db
            .federation_token_alive(parent_token)
            .await
            .unwrap_or(false);
        let parent = state
            .db
            .federation_grant(parent_grant)
            .await
            .map_err(AppError::internal)?;
        let Some(parent) = parent else {
            return Err(AppError::TokenRevoked);
        };
        if !parent_alive || parent.revoked || !parent.allow_chain_share {
            return Err(AppError::TokenRevoked);
        }
        parent_mode_is_ro = parent.mode != "rw";
    }
    if !state
        .public_rate
        .allow(&format!("federation:{}", token.id), 12_000, 60)
    {
        return Err(AppError::TooManyRequests);
    }
    if !state.settings().settings.federation.enabled_inbound {
        return Err(AppError::Forbidden);
    }
    let user = state
        .db
        .find_user_by_id(token.user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::Unauthorized)?;
    if user.disabled {
        return Err(AppError::Unauthorized);
    }
    if !user.feature_federation_share {
        return Err(AppError::Forbidden);
    }
    let mut grants = state
        .db
        .federation_token_grants(token.id)
        .await
        .map_err(AppError::internal)?;
    if parent_mode_is_ro {
        for grant in &mut grants {
            if grant.mode == "rw" {
                grant.mode = "ro".to_owned();
            }
        }
    }
    let _ = state.db.federation_touch_token(token.id).await;
    Ok(PeerAuth { token, grants })
}

/// Live presence socket. The mounting side holds this open and treats a
/// disconnect as "peer offline", which is faster than the health loop.
#[derive(Debug, Deserialize)]
pub struct PresenceQuery {
    grant: Option<i64>,
}

async fn presence(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PresenceQuery>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<Response, AppError> {
    let auth = authenticate(&state, &headers).await?;
    if let Some(grant) = query.grant
        && !auth
            .grants
            .iter()
            .any(|item| item.id == grant && !item.revoked)
    {
        return Err(AppError::Forbidden);
    }
    let token_id = auth.token.id;
    let user_id = auth.token.user_id;
    let token_prefix = auth.token.prefix.clone();
    let grant_id = query.grant;
    let instance_id = state
        .db
        .federation_instance_id()
        .await
        .map_err(AppError::internal)?;
    tracing::info!(
        token = token_id,
        user = user_id,
        grant = grant_id,
        "presence client connected"
    );
    let (tx, rx) = tokio::sync::mpsc::channel(32);
    let connection = crate::federation::presence::register(&state, token_id, user_id, grant_id, tx);
    let owner = state
        .db
        .find_user_by_id(user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::Unauthorized)?;
    let preferences = state
        .db
        .get_user_preferences(user_id)
        .await
        .map_err(AppError::internal)?;
    let welcome = json!({
        "type": "welcome",
        "instance_id": instance_id,
        "server_version": env!("CARGO_PKG_VERSION"),
        "token_prefix": token_prefix,
        "token_name": auth.token.name,
        "owner_name": owner.username,
        "avatar_version": preferences.avatar_version,
    });
    Ok(upgrade.on_upgrade(move |socket| async move {
        presence_session(
            Arc::clone(&state),
            PresenceIdentity {
                token_id,
                user_id,
                grant_id,
                token_prefix,
            },
            socket,
            rx,
            welcome,
        )
        .await;
        crate::federation::presence::unregister(&state, connection);
        tracing::info!(
            token = token_id,
            grant = grant_id,
            "presence client disconnected"
        );
    }))
}

async fn send_frame(socket: &mut WebSocket, message: Message) -> bool {
    tokio::time::timeout(Duration::from_secs(5), socket.send(message))
        .await
        .is_ok_and(|result| result.is_ok())
}

struct PresenceIdentity {
    token_id: i64,
    user_id: i64,
    grant_id: Option<i64>,
    token_prefix: String,
}

async fn presence_session(
    state: Arc<AppState>,
    identity: PresenceIdentity,
    mut socket: WebSocket,
    mut events: tokio::sync::mpsc::Receiver<Value>,
    welcome: Value,
) {
    let PresenceIdentity {
        token_id,
        user_id,
        grant_id,
        token_prefix,
    } = identity;
    if !send_frame(&mut socket, Message::Text(welcome.to_string().into())).await {
        return;
    }
    let mut ticker = tokio::time::interval(Duration::from_secs(15));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_seen = Instant::now();
    let shutdown = state.shutdown.clone();
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => {
                let _ = send_frame(&mut socket, Message::Close(None)).await;
                break;
            }
            event = events.recv() => {
                let Some(event) = event else { break };
                let close = matches!(
                    event.get("type").and_then(Value::as_str),
                    Some("shutdown" | "token.revoked" | "token.rotated" | "grant.revoked")
                );
                if !send_frame(&mut socket, Message::Text(event.to_string().into())).await {
                    break;
                }
                if close {
                    let _ = send_frame(&mut socket, Message::Close(None)).await;
                    break;
                }
            }
            _ = ticker.tick() => {
                if last_seen.elapsed() >= Duration::from_secs(45) {
                    break;
                }
                let token_alive = state.db.federation_token_alive(token_id).await.unwrap_or(false);
                let current_prefix = state
                    .db
                    .federation_token_prefix(token_id)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                let inbound = state.settings().settings.federation.enabled_inbound;
                let user_ok = state
                    .db
                    .find_user_by_id(user_id)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|user| !user.disabled && user.feature_federation_share);
                let grant_revoked = match grant_id {
                    Some(grant) => state
                        .db
                        .federation_grant_revoked(grant, user_id)
                        .await
                        .unwrap_or(true),
                    None => false,
                };
                if !token_alive || !inbound || !user_ok {
                    let _ = send_frame(
                        &mut socket,
                        Message::Text(
                            json!({"type": "token.revoked", "token": token_id}).to_string().into(),
                        ),
                    )
                    .await;
                    let _ = send_frame(&mut socket, Message::Close(None)).await;
                    break;
                }
                if current_prefix != token_prefix {
                    let _ = send_frame(
                        &mut socket,
                        Message::Text(
                            json!({"type": "token.rotated", "token": token_id}).to_string().into(),
                        ),
                    )
                    .await;
                    let _ = send_frame(&mut socket, Message::Close(None)).await;
                    break;
                }
                if grant_revoked {
                    let _ = send_frame(
                        &mut socket,
                        Message::Text(
                            json!({"type": "grant.revoked", "grant": grant_id}).to_string().into(),
                        ),
                    )
                    .await;
                    let _ = send_frame(&mut socket, Message::Close(None)).await;
                    break;
                }
                let ping = json!({
                    "type": "ping",
                    "token_prefix": token_prefix,
                });
                if !send_frame(&mut socket, Message::Text(ping.to_string().into())).await {
                    break;
                }
            }
            message = socket.recv() => {
                match message {
                    Some(Ok(Message::Text(_)))
                    | Some(Ok(Message::Ping(_)))
                    | Some(Ok(Message::Pong(_))) => last_seen = Instant::now(),
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct DataQuery {
    grant: i64,
    #[serde(default)]
    mode: Option<String>,
}

async fn data_socket(
    State(state): State<Arc<AppState>>,
    Query(query): Query<DataQuery>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<Response, AppError> {
    let auth = authenticate(&state, &headers).await?;
    if !auth
        .grants
        .iter()
        .any(|grant| grant.id == query.grant && !grant.revoked)
    {
        return Err(AppError::Forbidden);
    }
    let user_id = auth.token.user_id;
    let token_id = auth.token.id;
    let permit = state
        .federation_inbound_semaphore
        .clone()
        .try_acquire_owned()
        .map_err(|_| AppError::TooManyRequests)?;
    Ok(upgrade.on_upgrade(move |socket| async move {
        let _permit = permit;
        data_session(state, socket, headers, query.grant, user_id, token_id).await;
    }))
}

async fn data_session(
    state: Arc<AppState>,
    socket: WebSocket,
    headers: HeaderMap,
    grant: i64,
    user_id: i64,
    token_id: i64,
) {
    tracing::info!(grant, user = user_id, "peer data websocket connected");
    let mut link = crate::federation::data::ServerWsLink::new(socket);
    serve_data(state, &mut link, headers, grant, user_id, token_id).await;
}

struct RtcAnswerConfig {
    stun: Vec<String>,
    bind_addrs: Option<Vec<String>>,
    prefer_public: bool,
}

async fn rtc_socket(
    State(state): State<Arc<AppState>>,
    Query(query): Query<DataQuery>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<Response, AppError> {
    let auth = authenticate(&state, &headers).await?;
    if !auth
        .grants
        .iter()
        .any(|grant| grant.id == query.grant && !grant.revoked)
    {
        return Err(AppError::Forbidden);
    }
    let user_id = auth.token.user_id;
    let token_id = auth.token.id;
    let stun = state.settings().settings.federation.stun_servers.clone();
    let enabled = state.settings().settings.federation.webrtc;
    let mode = query.mode.clone();
    let (mut stun, bind_addrs, prefer_public) = match mode.as_deref() {
        Some("public") => {
            let bind = crate::federation::webrtc::default_bind_addr().map(|addr| vec![addr]);
            if bind.is_none() {
                tracing::warn!("webrtc public mode requested without a default-route address");
            }
            (stun, bind, true)
        }
        Some("overlay") => (Vec::new(), None, false),
        _ => (stun, None, false),
    };
    if prefer_public && !stun.is_empty() {
        stun = crate::stun::select_first_cached(&stun, crate::stun::PROBE_TIMEOUT)
            .await
            .map(|server| vec![server])
            .unwrap_or_default();
        if stun.is_empty() {
            tracing::warn!(
                "no STUN server responded; public webrtc answer has no srflx candidates"
            );
        }
    }
    let answer = RtcAnswerConfig {
        stun,
        bind_addrs,
        prefer_public,
    };
    let permit = state
        .federation_inbound_semaphore
        .clone()
        .try_acquire_owned()
        .map_err(|_| AppError::TooManyRequests)?;
    Ok(upgrade.on_upgrade(move |socket| async move {
        let _permit = permit;
        let mut link = crate::federation::data::ServerWsLink::new(socket);
        if !enabled {
            let _ = link
                .send_text(json!({"type":"error","code":"REMOTE_UNSUPPORTED","message":"webrtc is disabled"}).to_string())
                .await;
            return;
        }
        rtc_session(
            state,
            &mut link,
            headers,
            query.grant,
            user_id,
            token_id,
            answer,
        )
        .await;
    }))
}

async fn rtc_session(
    state: Arc<AppState>,
    signal: &mut dyn crate::federation::data::DataLink,
    headers: HeaderMap,
    grant: i64,
    user_id: i64,
    token_id: i64,
    answer: RtcAnswerConfig,
) {
    let RtcAnswerConfig {
        stun,
        bind_addrs,
        prefer_public,
    } = answer;
    let mut peer =
        match crate::federation::webrtc::RtcPeer::new(&stun, bind_addrs.as_deref(), prefer_public)
            .await
        {
            Ok(peer) => peer,
            Err(error) => {
                data_error(signal, &error).await;
                return;
            }
        };
    let offer = loop {
        let message = match tokio::time::timeout(Duration::from_secs(15), signal.recv()).await {
            Ok(message) => message,
            Err(_) => return,
        };
        match message {
            crate::federation::data::LinkMessage::Text(text) => {
                let value = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
                if value.get("type").and_then(Value::as_str) == Some("offer") {
                    break value.get("sdp").cloned().unwrap_or(Value::Null);
                }
                if value.get("type").and_then(Value::as_str) == Some("error") {
                    return;
                }
            }
            crate::federation::data::LinkMessage::Binary(_) => continue,
            crate::federation::data::LinkMessage::Closed => return,
        }
    };
    let answer = match peer.accept_offer(&offer).await {
        Ok(answer) => answer,
        Err(error) => {
            data_error(signal, &error).await;
            return;
        }
    };
    if signal
        .send_text(json!({ "type": "answer", "sdp": answer }).to_string())
        .await
        .is_err()
    {
        return;
    }
    let mut data = match peer.next_channel().await {
        Ok(mut link) => {
            if link.wait_open().await.is_err() {
                return;
            }
            link
        }
        Err(error) => {
            tracing::warn!(%error, "webrtc data channel did not open");
            return;
        }
    };
    tracing::info!(grant, user = user_id, "peer webrtc data channel connected");
    serve_data(state, &mut data, headers, grant, user_id, token_id).await;
    peer.close().await;
}

async fn data_error(link: &mut dyn crate::federation::data::DataLink, error: &AppError) {
    let _ = link
        .send_text(
            json!({
                "type": "error",
                "code": error.code(),
                "message": error.to_string(),
            })
            .to_string(),
        )
        .await;
}

/// Run the data protocol on any message link (WebSocket or WebRTC data
/// channel). The caller owns authentication and closes the link afterwards.
pub async fn serve_data(
    state: Arc<AppState>,
    link: &mut dyn crate::federation::data::DataLink,
    headers: HeaderMap,
    grant: i64,
    user_id: i64,
    token_id: i64,
) {
    let mut active_upload: Option<String> = None;
    let mut last_auth_check = std::time::Instant::now();
    loop {
        if last_auth_check.elapsed() >= Duration::from_secs(30) {
            let alive = state
                .db
                .federation_token_alive(token_id)
                .await
                .unwrap_or(false);
            let revoked = state
                .db
                .federation_grant_revoked(grant, user_id)
                .await
                .unwrap_or(true);
            if !alive || revoked {
                tracing::info!(grant, user = user_id, "data session authorization ended");
                break;
            }
            last_auth_check = std::time::Instant::now();
        }
        let message = match tokio::time::timeout(Duration::from_secs(60), link.recv()).await {
            Ok(crate::federation::data::LinkMessage::Text(text)) => text,
            Ok(crate::federation::data::LinkMessage::Binary(_)) => continue,
            Ok(crate::federation::data::LinkMessage::Closed) | Err(_) => break,
        };
        let Ok(value) = serde_json::from_str::<Value>(&message) else {
            let _ = link
                .send_text(
                    json!({"type":"error","code":"BAD_REQUEST","message":"invalid data frame"})
                        .to_string(),
                )
                .await;
            break;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("read") => {
                if let Err(error) = data_read(&state, link, &headers, grant, &value).await {
                    data_error(link, &error).await;
                    break;
                }
                continue;
            }
            Some("write") => {
                if let Err(error) = data_write(
                    &state,
                    link,
                    &headers,
                    grant,
                    user_id,
                    token_id,
                    &value,
                    &mut active_upload,
                )
                .await
                {
                    data_error(link, &error).await;
                    break;
                }
                continue;
            }
            Some("probe_download") => {
                let bytes = value
                    .get("bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .min(PROBE_MAX_BYTES);
                if let Err(error) = data_probe_download(link, bytes).await {
                    data_error(link, &error).await;
                    break;
                }
                continue;
            }
            Some("probe_upload") => {
                let bytes = value
                    .get("bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .min(PROBE_MAX_BYTES);
                let warmup = value
                    .get("warmup")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .min(PROBE_MAX_BYTES);
                let window = value
                    .get("window")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .min(PROBE_MAX_BYTES);
                let rx = value.get("rx").and_then(Value::as_bool).unwrap_or(false);
                if let Err(error) = data_probe_upload(link, bytes, warmup, window, rx).await {
                    data_error(link, &error).await;
                    break;
                }
                continue;
            }
            Some("ping") => {
                if link
                    .send_text("{\"type\":\"pong\"}".to_owned())
                    .await
                    .is_err()
                {
                    break;
                }
            }
            _ => {
                let _ = link
                    .send_text(
                        json!({"type":"error","code":"BAD_REQUEST","message":"unknown data frame"})
                            .to_string(),
                    )
                    .await;
                break;
            }
        }
    }
    if let Some(id) = active_upload {
        let _ = cancel_upload(State(state), headers, AxumPath(id)).await;
    }
}

async fn data_read(
    state: &Arc<AppState>,
    link: &mut dyn crate::federation::data::DataLink,
    headers: &HeaderMap,
    grant: i64,
    value: &Value,
) -> Result<(), AppError> {
    let path = value
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::bad_request("missing data path"))?;
    let offset = value.get("offset").and_then(Value::as_u64).unwrap_or(0);
    let mut request_headers = headers.clone();
    if offset > 0 {
        request_headers.insert(
            header::RANGE,
            axum::http::HeaderValue::from_str(&format!("bytes={offset}-"))
                .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?,
        );
    }
    let response = download(
        State(Arc::clone(state)),
        request_headers,
        Query(DownloadQuery {
            grant,
            path: Some(path.to_owned()),
            inline: Some("0".to_owned()),
        }),
    )
    .await?;
    let status = response.status();
    if !status.is_success() {
        return Err(AppError::internal(anyhow::anyhow!(
            "peer download failed with {status}"
        )));
    }
    let mut size = response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let mut body = response.into_body().into_data_stream();
    let mut pending: Option<axum::body::Bytes> = None;
    if offset > 0 && status == StatusCode::OK {
        // The peer ignored Range. Drain the prefix so the stream starts at the
        // requested offset, and report only the remaining bytes.
        let mut remaining = offset;
        while remaining > 0 {
            let Some(chunk) = body.next().await else {
                return Err(AppError::internal(anyhow::anyhow!(
                    "download ended before resume offset"
                )));
            };
            let chunk = chunk.map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
            if (chunk.len() as u64) <= remaining {
                remaining -= chunk.len() as u64;
            } else {
                let extra = chunk.slice(remaining as usize..);
                remaining = 0;
                pending = Some(extra);
            }
        }
        size = size.map(|size| size.saturating_sub(offset));
    }
    link.send_text(
        json!({ "type": "open", "size": size.map(Value::from).unwrap_or(Value::Null) }).to_string(),
    )
    .await?;
    if let Some(chunk) = pending {
        for part in chunk.chunks(CHUNK) {
            let sent = tokio::time::timeout(
                Duration::from_secs(60),
                link.send_binary(axum::body::Bytes::copy_from_slice(part)),
            )
            .await;
            if !matches!(sent, Ok(Ok(()))) {
                return Ok(());
            }
        }
    }
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
        for part in chunk.chunks(CHUNK) {
            let sent = tokio::time::timeout(
                Duration::from_secs(60),
                link.send_binary(axum::body::Bytes::copy_from_slice(part)),
            )
            .await;
            if !matches!(sent, Ok(Ok(()))) {
                return Ok(());
            }
        }
    }
    let _ = tokio::time::timeout(
        Duration::from_secs(10),
        link.send_text("{\"type\":\"end\"}".to_owned()),
    )
    .await;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn data_write(
    state: &Arc<AppState>,
    link: &mut dyn crate::federation::data::DataLink,
    headers: &HeaderMap,
    grant: i64,
    user_id: i64,
    token_id: i64,
    value: &Value,
    active_upload: &mut Option<String>,
) -> Result<(), AppError> {
    let dir = value
        .get("dir")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let filename = value
        .get("filename")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::bad_request("missing data filename"))?
        .to_owned();
    let total_size = value
        .get("total_size")
        .and_then(Value::as_i64)
        .ok_or_else(|| AppError::bad_request("missing data size"))?;
    let mtime = value.get("mtime").and_then(Value::as_i64);
    let mut request_headers = headers.clone();
    request_headers.insert(
        IDEMPOTENCY_HEADER,
        axum::http::HeaderValue::from_str(&format!("fh_{}", auth::random_token(16)))
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?,
    );
    let requested_id = value.get("upload_id").and_then(Value::as_str);
    let requested_offset = value.get("offset").and_then(Value::as_i64).unwrap_or(0);
    if requested_offset < 0 || requested_offset > total_size {
        return Err(AppError::bad_request("invalid upload offset"));
    }

    let (upload_id, start_offset) = if let Some(upload_id) = requested_id {
        let upload = state
            .db
            .find_upload(upload_id, user_id)
            .await
            .map_err(AppError::internal)?
            .ok_or(AppError::NotFound)?;
        if upload.token_id != Some(token_id)
            || upload.total_size != total_size
            || upload.filename != filename
            || upload.dir_path != dir
            || upload.remote_upload_id.is_some()
        {
            return Err(AppError::NotFound);
        }
        let temp = std::path::PathBuf::from(&upload.temp_path);
        let current = tokio::fs::metadata(&temp)
            .await
            .map(|metadata| metadata.len() as i64)
            .unwrap_or(0);
        if current > total_size {
            return Err(AppError::bad_request("upload is larger than declared"));
        }
        (upload_id.to_owned(), current)
    } else {
        let response = create_upload(
            State(Arc::clone(state)),
            request_headers.clone(),
            Json(CreateUploadRequest {
                grant,
                dir: Some(dir.clone()),
                filename: filename.clone(),
                total_size,
                chunk_size: None,
                mtime,
                if_match: None,
                if_none_match: None,
                stream: Some(true),
            }),
        )
        .await?;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
        if !status.is_success() {
            return Err(AppError::internal(anyhow::anyhow!(
                "peer upload creation failed"
            )));
        }
        let created: Value = serde_json::from_slice(&body)
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
        if created.get("streaming").and_then(Value::as_bool) != Some(true) {
            return Err(AppError::RemoteUnsupported);
        }
        let upload_id = created
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| AppError::internal(anyhow::anyhow!("peer returned no upload id")))?
            .to_owned();
        (upload_id, 0_i64)
    };
    let upload = state
        .db
        .find_upload(&upload_id, user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    *active_upload = Some(upload_id.clone());
    tokio::time::timeout(
        Duration::from_secs(30),
        link.send_text(
            json!({ "type": "ready", "offset": start_offset, "id": upload_id }).to_string(),
        ),
    )
    .await
    .map_err(|_| AppError::RemoteTimeout)??;
    let temp = std::path::PathBuf::from(&upload.temp_path);
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .truncate(start_offset == 0)
        .open(&temp)
        .await
        .map_err(fsops::io_error)?;
    if start_offset > 0 {
        file.seek(std::io::SeekFrom::Start(start_offset as u64))
            .await
            .map_err(fsops::io_error)?;
    }
    let mut written = start_offset;
    loop {
        let message = match tokio::time::timeout(Duration::from_secs(60), link.recv()).await {
            Ok(message) => message,
            Err(_) => return Err(AppError::RemoteTimeout),
        };
        match message {
            crate::federation::data::LinkMessage::Binary(chunk) => {
                if chunk.len() > 2 * 1024 * 1024 {
                    return Err(AppError::bad_request("peer data chunk is too large"));
                }
                written = written.saturating_add(chunk.len() as i64);
                if written > total_size {
                    return Err(AppError::bad_request("upload exceeds declared size"));
                }
                use tokio::io::AsyncWriteExt;
                file.write_all(&chunk).await.map_err(fsops::io_error)?;
                let _ = state
                    .db
                    .set_upload_received(&upload_id, user_id, written)
                    .await;
            }
            crate::federation::data::LinkMessage::Text(text) => {
                let control: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                if control.get("type").and_then(Value::as_str) == Some("end") {
                    break;
                }
            }
            crate::federation::data::LinkMessage::Closed => {
                // Keep the partial upload session alive so the client can
                // resume it over the WebSocket tunnel. The TTL owns cleanup.
                *active_upload = None;
                return Ok(());
            }
        }
    }
    use tokio::io::AsyncWriteExt;
    file.flush().await.map_err(fsops::io_error)?;
    file.sync_all().await.map_err(fsops::io_error)?;
    drop(file);
    if written != total_size {
        return Err(AppError::bad_request("peer upload ended early"));
    }
    let result = complete_upload(
        State(Arc::clone(state)),
        request_headers,
        AxumPath(upload_id.clone()),
    )
    .await?;
    let _ = link
        .send_text(
            json!({
                "type": "complete",
                "path": result.0.get("path").cloned().unwrap_or(Value::Null),
            })
            .to_string(),
        )
        .await;
    *active_upload = None;
    Ok(())
}

async fn data_probe_download(
    link: &mut dyn crate::federation::data::DataLink,
    bytes: u64,
) -> Result<(), AppError> {
    let mut remaining = bytes;
    while remaining > 0 {
        let take = remaining.min(CHUNK as u64) as usize;
        let chunk = if take == CHUNK {
            axum::body::Bytes::from_static(&PROBE_ZERO)
        } else {
            axum::body::Bytes::copy_from_slice(&PROBE_ZERO[..take])
        };
        tokio::time::timeout(Duration::from_secs(60), link.send_binary(chunk))
            .await
            .map_err(|_| AppError::RemoteTimeout)??;
        remaining -= take as u64;
    }
    tokio::time::timeout(
        Duration::from_secs(30),
        link.send_text(json!({ "type": "probe_done", "bytes": bytes }).to_string()),
    )
    .await
    .map_err(|_| AppError::RemoteTimeout)??;
    Ok(())
}

async fn data_probe_upload(
    link: &mut dyn crate::federation::data::DataLink,
    bytes: u64,
    warmup: u64,
    window: u64,
    rx: bool,
) -> Result<(), AppError> {
    if rx {
        if window == 0 || warmup.saturating_add(window.saturating_mul(2)) > bytes {
            return Err(AppError::bad_request("invalid upload probe windows"));
        }
        let mut pending: Option<Bytes> = None;
        let mut remaining = warmup;
        while remaining > 0 {
            let take = probe_take(link, &mut pending, remaining.min(CHUNK as u64) as usize).await?;
            remaining -= take as u64;
        }
        let mut rates = [0.0_f64; 2];
        for rate in &mut rates {
            let started = Instant::now();
            let mut got = 0_u64;
            while got < window {
                let take = probe_take(
                    link,
                    &mut pending,
                    (window - got).min(CHUNK as u64) as usize,
                )
                .await?;
                got += take as u64;
            }
            let seconds = started.elapsed().as_secs_f64().max(0.001);
            *rate = (window as f64 / 1_048_576.0) / seconds;
        }
        link.send_text(json!({ "type": "probe_result", "rates": rates }).to_string())
            .await?;
        return Ok(());
    }

    let mut remaining = bytes;
    while remaining > 0 {
        match tokio::time::timeout(Duration::from_secs(30), link.recv()).await {
            Ok(crate::federation::data::LinkMessage::Binary(data)) => {
                remaining = remaining.saturating_sub(data.len() as u64);
            }
            Ok(crate::federation::data::LinkMessage::Text(text)) => {
                let value = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
                if value.get("type").and_then(Value::as_str) == Some("error") {
                    return Err(AppError::RemoteOffline);
                }
            }
            Ok(crate::federation::data::LinkMessage::Closed) | Err(_) => {
                return Err(AppError::RemoteOffline);
            }
        }
    }
    link.send_text(json!({ "type": "probe_done", "bytes": bytes }).to_string())
        .await?;
    Ok(())
}

async fn probe_take(
    link: &mut dyn crate::federation::data::DataLink,
    pending: &mut Option<Bytes>,
    want: usize,
) -> Result<usize, AppError> {
    if want == 0 {
        return Ok(0);
    }
    if let Some(data) = pending.take() {
        let take = want.min(data.len());
        if take < data.len() {
            *pending = Some(data.slice(take..));
        }
        return Ok(take);
    }
    loop {
        match tokio::time::timeout(Duration::from_secs(30), link.recv()).await {
            Ok(crate::federation::data::LinkMessage::Binary(data)) => {
                let take = want.min(data.len());
                if take < data.len() {
                    *pending = Some(data.slice(take..));
                }
                return Ok(take);
            }
            Ok(crate::federation::data::LinkMessage::Text(text)) => {
                let value = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
                if value.get("type").and_then(Value::as_str) == Some("error") {
                    return Err(AppError::RemoteOffline);
                }
            }
            Ok(crate::federation::data::LinkMessage::Closed) | Err(_) => {
                return Err(AppError::RemoteOffline);
            }
        }
    }
}

const CHUNK: usize = 64 * 1024;
const PROBE_MAX_BYTES: u64 = 64 * 1024 * 1024;
static PROBE_ZERO: [u8; CHUNK] = [0_u8; CHUNK];

const IDEMPOTENCY_HEADER: &str = "idempotency-key";

fn idempotency_key(headers: &HeaderMap) -> Result<String, AppError> {
    let value = headers
        .get(IDEMPOTENCY_HEADER)
        .ok_or_else(|| AppError::bad_request("Idempotency-Key is required"))?;
    let raw = value
        .to_str()
        .map_err(|_| AppError::bad_request("invalid Idempotency-Key"))?;
    if raw.is_empty() || raw.len() > 128 {
        return Err(AppError::bad_request(
            "Idempotency-Key must contain 1-128 bytes",
        ));
    }
    Ok(raw.to_owned())
}

fn request_hash<T: serde::Serialize>(value: &T) -> Result<String, AppError> {
    let encoded =
        serde_json::to_string(value).map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
    Ok(auth::sha256_hex(&encoded))
}

/// Run a write operation at most once per (token, key). The key is reserved
/// before the operation starts, so a concurrent duplicate gets a conflict
/// instead of running twice. Failed operations release the key so the client
/// can retry.
async fn idempotent<F, Fut>(
    state: &Arc<AppState>,
    token_id: i64,
    headers: &HeaderMap,
    method: &str,
    path: Option<&str>,
    body_hash: &str,
    operation: F,
) -> Result<Response, AppError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Response, AppError>>,
{
    let key = idempotency_key(headers)?;
    let started = match state
        .db
        .federation_idempotency_begin(token_id, &key, method, path, body_hash, unix_now())
        .await
        .map_err(AppError::internal)?
    {
        crate::db::IdempotencyStart::New => true,
        crate::db::IdempotencyStart::InProgress => {
            return Err(AppError::Conflict(
                "an identical idempotent request is still running".to_owned(),
            ));
        }
        crate::db::IdempotencyStart::Mismatch => {
            return Err(AppError::Conflict(
                "Idempotency-Key was reused with a different request".to_owned(),
            ));
        }
        crate::db::IdempotencyStart::Replay { status, body } => {
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
            return Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(body))
                .map_err(|error| AppError::internal(anyhow::anyhow!(error)));
        }
    };
    debug_assert!(started);

    let response = match operation().await {
        Ok(response) => response,
        Err(error) => {
            let _ = state
                .db
                .federation_idempotency_release(token_id, &key)
                .await;
            return Err(error);
        }
    };
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 256 * 1024)
        .await
        .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
    let text = String::from_utf8_lossy(&bytes);
    let _ = state
        .db
        .federation_idempotency_finish(token_id, &key, parts.status.as_u16(), &text)
        .await;
    Ok(Response::from_parts(parts, axum::body::Body::from(bytes)))
}

async fn resolve_grant(
    state: &Arc<AppState>,
    grant: &FederationGrant,
    path: &str,
    require_write: bool,
) -> Result<pathresolver::ResolvedPath, AppError> {
    let root = state
        .db
        .find_root(grant.root_id, grant.user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::GrantRevoked)?;
    if root.is_remote() {
        return Err(AppError::GrantRevoked);
    }
    let grant_path = std::path::Path::new(&grant.real_path);
    if !grant_path.exists() {
        return Err(AppError::NotFound);
    }
    if !grant_path.is_dir() {
        // Delegated direct sessions for a public share may be rooted at a
        // single file. Only the empty relative path is valid in that case.
        let relative = normalize_relative(path)?;
        if !relative.is_empty() {
            return Err(AppError::invalid_path(
                "path escapes the delegated file grant",
            ));
        }
        let canonical = std::fs::canonicalize(grant_path).map_err(crate::fsops::io_error)?;
        let root_path = std::fs::canonicalize(&root.real_path).map_err(crate::fsops::io_error)?;
        if !crate::platform::path_within(&canonical, &root_path) {
            return Err(AppError::invalid_path("grant target escapes the root"));
        }
        if require_write && (root.read_only || grant.mode != "rw") {
            return Err(AppError::Forbidden);
        }
        let read_only = root.read_only || grant.mode != "rw";
        return Ok(crate::pathresolver::ResolvedPath {
            access_read_only: read_only,
            entry_read_only: read_only,
            root,
            relative: String::new(),
            absolute: canonical.clone(),
            entry_path: canonical,
            leaf_symlink: false,
            used_trusted: false,
        });
    }
    if require_write && (root.read_only || grant.mode != "rw") {
        return Err(AppError::Forbidden);
    }
    let synthetic = Root {
        id: root.id,
        user_id: root.user_id,
        real_path: grant.real_path.clone(),
        alias: root.alias,
        read_only: root.read_only,
        sort_order: 0,
        kind: "local".to_owned(),
        mount_id: None,
    };
    pathresolver::resolve(synthetic, path, require_write).await
}

struct RemoteGrant {
    root: Root,
    /// Grant path relative to the remote root.
    base: String,
}

fn grant_base(grant_path: &str, root_path: &str) -> Option<String> {
    let root = root_path.trim_end_matches(['/', '\\']);
    let grant = grant_path.trim_end_matches(['/', '\\']);
    if grant == root {
        return Some(String::new());
    }
    grant
        .strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/').or_else(|| rest.strip_prefix('\\')))
        .map(str::to_owned)
}

fn normalize_relative(path: &str) -> Result<String, AppError> {
    if path.len() > 4096 || path.contains('\0') || path.contains('\\') || path.starts_with('/') {
        return Err(AppError::invalid_path("invalid path"));
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(AppError::invalid_path("path traversal is not allowed")),
            _ => parts.push(part),
        }
    }
    Ok(parts.join("/"))
}

fn remote_path(remote: &RemoteGrant, path: &str) -> Result<String, AppError> {
    let path = normalize_relative(path)?;
    Ok(match (remote.base.is_empty(), path.is_empty()) {
        (true, _) => path,
        (false, true) => remote.base.clone(),
        (false, false) => format!("{}/{}", remote.base, path),
    })
}

fn strip_base(base: &str, path: &str) -> String {
    if base.is_empty() {
        return path.to_owned();
    }
    path.strip_prefix(base)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(path)
        .to_owned()
}

async fn remote_grant(
    state: &Arc<AppState>,
    grant: &FederationGrant,
    require_write: bool,
) -> Result<Option<RemoteGrant>, AppError> {
    let root = state
        .db
        .find_root(grant.root_id, grant.user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::GrantRevoked)?;
    if !root.is_remote() {
        return Ok(None);
    }
    if require_write && (root.read_only || grant.mode != "rw") {
        return Err(AppError::Forbidden);
    }
    let base = grant_base(&grant.real_path, &root.real_path).ok_or(AppError::GrantRevoked)?;
    Ok(Some(RemoteGrant { root, base }))
}

pub async fn info(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let ip = auth::client_ip(&headers).unwrap_or_else(|| "unknown".to_owned());
    if !state
        .public_rate
        .allow(&format!("federation-info:{ip}"), 30, 60)
    {
        return Err(AppError::TooManyRequests);
    }
    let instance_id = state
        .db
        .federation_instance_id()
        .await
        .map_err(AppError::internal)?;
    Ok(Json(json!({
        "product": "filehub",
        "api": "federation",
        "version": 1,
        "server_version": env!("CARGO_PKG_VERSION"),
        "instance_id": instance_id,
        "capabilities": CAPABILITIES,
        "chunk_size_max": 64 * 1024 * 1024,
        "path_max": 4096,
        "repository": REPOSITORY,
    })))
}

pub(crate) fn log_read(
    state: &Arc<AppState>,
    user_id: i64,
    token_id: i64,
    grant_id: i64,
    op: &str,
) {
    let mut counts = state.federation_read_counts.lock();
    *counts
        .entry((user_id, token_id, grant_id, op.to_owned()))
        .or_insert(0) += 1;
}

pub(crate) async fn read_flush_loop(state: Arc<AppState>) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(300)).await;
        let entries: Vec<((i64, i64, i64, String), i64)> = {
            let mut counts = state.federation_read_counts.lock();
            counts.drain().collect()
        };
        for ((user_id, token_id, grant_id, op), count) in entries {
            let _ = state
                .db
                .federation_log(
                    user_id,
                    token_id,
                    Some(grant_id),
                    &format!("read:{op}"),
                    None,
                    200,
                    count,
                    0,
                    None,
                )
                .await;
        }
    }
}

pub fn router() -> axum::Router<Arc<AppState>> {
    use axum::routing::{get, post, put};
    axum::Router::new()
        .route("/info", get(info))
        .route("/presence", get(presence))
        .route("/data", get(data_socket))
        .route("/rtc", get(rtc_socket))
        .route("/delegate", post(delegate))
        .route("/direct-session", post(direct_session))
        .route("/grants", get(grants))
        .route("/avatar", get(avatar))
        .route("/list", get(list))
        .route("/stat", get(stat))
        .route("/download", get(download))
        .route("/thumb", get(thumb))
        .route("/dir-size", get(dir_size))
        .route("/search", get(search))
        .route("/uploads", post(create_upload))
        .route(
            "/uploads/{id}",
            get(upload_status)
                .delete(cancel_upload)
                .head(head_upload)
                .patch(patch_upload),
        )
        .route("/uploads/{id}/chunks/{index}", put(upload_chunk))
        .route("/uploads/{id}/complete", post(complete_upload))
        .route("/mkdir", post(mkdir))
        .route("/touch", post(touch))
        .route("/set-mtime", post(set_mtime))
        .route("/rename", post(rename))
        .route("/copy", post(copy))
        .route("/move", post(move_items))
        .route("/delete", post(delete))
        .route("/unzip", post(unzip))
        .route("/archive-zip", post(archive_zip))
        .route("/zip", post(zip))
        .route("/audio-info", get(audio_info))
        .route("/thumb-warm", post(thumb_warm))
        .layer(axum::middleware::map_response(
            |mut response: Response| async move {
                response.headers_mut().insert(
                    "x-filehub-federation",
                    header::HeaderValue::from_static("1"),
                );
                response
            },
        ))
        .layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024))
        .layer(axum::middleware::map_response(
            |response: Response| async move {
                let is_json = response
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|value| value.starts_with("application/json"));
                if !is_json {
                    return response;
                }
                let (parts, body) = response.into_parts();
                match axum::body::to_bytes(body, 8 * 1024 * 1024).await {
                    Ok(bytes) => Response::from_parts(parts, Body::from(bytes)),
                    Err(_) => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({
                            "error": {
                                "code": "TOO_LARGE",
                                "message": "response exceeds the size limit"
                            }
                        })),
                    )
                        .into_response(),
                }
            },
        ))
}

#[derive(Debug, Deserialize)]
pub struct ThumbQuery {
    grant: i64,
    path: Option<String>,
    w: Option<u32>,
    edge: Option<u32>,
    fit: Option<String>,
}

pub async fn thumb(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ThumbQuery>,
) -> Result<Response, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let grant = auth.grant(&state, query.grant).await?;
    log_read(&state, auth.token.user_id, auth.token.id, grant.id, "thumb");
    let path = query.path.unwrap_or_default();
    let fit = crate::thumbs::Fit::from_query(query.fit.as_deref());
    let preview_edge = state.settings().settings.thumbnails.preview_edge;
    let edge = query
        .edge
        .unwrap_or_else(|| query.w.unwrap_or(256))
        .clamp(16, preview_edge);
    if let Some(remote) = remote_grant(&state, grant, false).await? {
        let remote_path = remote_path(&remote, &path)?;
        return crate::federation::proxy::thumb(
            &state,
            grant.user_id,
            &remote.root,
            &remote_path,
            edge,
            edge,
            fit.as_str(),
        )
        .await;
    }
    let resolved = resolve_grant(&state, grant, &path, false).await?;
    crate::thumbs::thumbnail_response(
        &state,
        resolved.absolute.clone(),
        edge,
        edge,
        fit,
        0,
        grant.user_id,
        &headers,
        Some(crate::thumbs::ThumbScope {
            root_id: Some(grant.root_id),
            share_id: None,
            item_id: None,
            path: resolved.relative.clone(),
        }),
        true,
    )
    .await
}

#[derive(Debug, Deserialize)]
pub struct AvatarQuery {
    grant: i64,
}

pub async fn avatar(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<AvatarQuery>,
) -> Result<Response, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let grant = auth.grant(&state, query.grant).await?;
    let root = state
        .db
        .find_root(grant.root_id, grant.user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::GrantRevoked)?;
    // A chained grant must show the origin's avatar, not this middle instance's
    // avatar. Proxy the request upstream with our own mount grant.
    if root.is_remote() {
        let (client, mount) =
            crate::federation::mounts::client_for_root(&state, grant.user_id, root.id).await?;
        let response = client
            .avatar(mount.grant_id)
            .await
            .map_err(|error| error.into_app())?;
        if !response.status().is_success() {
            return Err(AppError::NotFound);
        }
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("image/jpeg")
            .to_owned();
        let bytes = response
            .bytes()
            .await
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::CACHE_CONTROL, "private, max-age=300")
            .body(axum::body::Body::from(bytes))
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)));
    }
    let preferences = state
        .db
        .get_user_preferences(auth.token.user_id)
        .await
        .map_err(AppError::internal)?;
    if preferences.avatar_version <= 0 {
        return Err(AppError::NotFound);
    }
    let Some(path) = preferences.avatar_path else {
        return Err(AppError::NotFound);
    };
    let bytes = tokio::fs::read(path)
        .await
        .map_err(crate::fsops::io_error)?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/jpeg")
        .header(header::CACHE_CONTROL, "private, max-age=300")
        .body(axum::body::Body::from(bytes))
        .map_err(|error| AppError::internal(anyhow::anyhow!(error)))
}

#[derive(Debug, Deserialize)]
pub struct DelegateRequest {
    grant: i64,
    path: Option<String>,
    peer_instance: String,
    ttl_seconds: Option<i64>,
    mode: Option<String>,
}

/// Mint a short-lived sub-grant and token for the instance that a chained
/// peer introduced. The new grant is restricted to `path`, inherits the
/// parent mode (the requested mode can only narrow it), and dies with the
/// parent token/grant.
async fn issue_delegated(
    state: &Arc<AppState>,
    auth: &PeerAuth,
    grant: &FederationGrant,
    path: &str,
    peer_instance: &str,
    ttl_seconds: Option<i64>,
    mode: Option<&str>,
) -> Result<Value, AppError> {
    if !grant.allow_chain_share {
        return Err(AppError::ChainSharingDisabled);
    }
    let peer_instance = peer_instance.trim();
    if peer_instance.is_empty() || peer_instance.len() > 128 {
        return Err(AppError::bad_request("invalid peer instance id"));
    }
    let own_instance = state
        .db
        .federation_instance_id()
        .await
        .map_err(AppError::internal)?;
    if peer_instance == own_instance {
        return Err(AppError::ChainLoop);
    }
    let root = state
        .db
        .find_root(grant.root_id, grant.user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::GrantRevoked)?;
    if root.is_remote() {
        return Err(AppError::RemoteUnsupported);
    }
    let path = normalize_relative(path)?;
    let read_only = grant.mode != "rw" || mode == Some("ro");
    let resolved = resolve_grant(state, grant, &path, !read_only).await?;
    let mut chain = serde_json::from_str::<Vec<String>>(&grant.chain_path).unwrap_or_default();
    if chain.iter().any(|id| id == peer_instance) {
        return Err(AppError::ChainLoop);
    }
    chain.push(peer_instance.to_owned());
    let depth = grant.chain_depth.saturating_add(1);
    let max = state.settings().settings.federation.max_chain_depth as i64;
    if depth > 32 || (max > 0 && depth > max) {
        return Err(AppError::ChainDepthExceeded);
    }
    let chain_json = serde_json::to_string(&chain).map_err(AppError::internal)?;
    let mode = if read_only { "ro" } else { "rw" };
    let label: String = format!("direct:{peer_instance}")
        .chars()
        .take(100)
        .collect();
    let grant_id = state
        .db
        .federation_create_chained_grant(
            grant.user_id,
            grant.root_id,
            &resolved.absolute.to_string_lossy(),
            &label,
            mode,
            false,
            false,
            depth,
            &chain_json,
        )
        .await
        .map_err(|error| {
            tracing::warn!(%error, "failed to create delegated grant");
            AppError::internal(error)
        })?;
    let ttl = ttl_seconds.unwrap_or(3600).clamp(60, 7200);
    let expires_at = unix_now().saturating_add(ttl);
    let raw = format!("fhfed_{}", auth::random_token(32));
    let hash = auth::sha256_hex(&raw);
    let prefix: String = raw.chars().take(10).collect();
    let token_id = state
        .db
        .federation_create_delegated_token(
            grant.user_id,
            &label,
            &hash,
            &prefix,
            expires_at,
            grant_id,
            auth.token.id,
            grant.id,
        )
        .await
        .map_err(|error| {
            tracing::warn!(%error, "failed to create delegated token");
            AppError::internal(error)
        })?;
    let _ = state.db.federation_prune_delegated().await;
    tracing::info!(
        parent_grant = grant.id,
        grant = grant_id,
        token = token_id,
        peer = %peer_instance,
        "delegated direct grant issued"
    );
    Ok(json!({
        "token": raw,
        "grant": grant_id,
        "expires_at": expires_at,
        "mode": mode,
    }))
}

/// Mint a short-lived sub-grant and token for the instance that a chained
/// peer introduced. The new grant is restricted to `path`, inherits the
/// parent mode (the requested mode can only narrow it), and dies with the
/// parent token/grant.
async fn delegate(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<DelegateRequest>,
) -> Result<Json<Value>, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let grant = auth.grant(&state, request.grant).await?.clone();
    let value = issue_delegated(
        &state,
        &auth,
        &grant,
        request.path.as_deref().unwrap_or_default(),
        &request.peer_instance,
        request.ttl_seconds,
        request.mode.as_deref(),
    )
    .await?;
    Ok(Json(value))
}

#[derive(Debug, Deserialize)]
pub struct DirectSessionRequest {
    grant: i64,
    peer_instance: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    mode: Option<String>,
}

/// Resolve a direct session through an arbitrary number of middle hops.
///
/// A middle instance cannot mint the token itself if its own root is remote;
/// it forwards the request to the next hop. The origin eventually mints a
/// token scoped to the grant it was given, so the browser/downstream never
/// receives a token broader than its original mount.
async fn direct_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<DirectSessionRequest>,
) -> Result<Json<Value>, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let grant = auth.grant(&state, request.grant).await?.clone();
    if !grant.allow_chain_share {
        return Err(AppError::ChainSharingDisabled);
    }
    let root = state
        .db
        .find_root(grant.root_id, grant.user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::GrantRevoked)?;
    if !root.is_remote() {
        // The grant handed to the middle instance is already scoped to the
        // mounted subtree, so the delegated grant must use the grant root as
        // its root rather than resolving the mount path a second time.
        let mut value = issue_delegated(
            &state,
            &auth,
            &grant,
            request.path.as_deref().unwrap_or_default(),
            &request.peer_instance,
            Some(3600),
            Some(request.mode.as_deref().unwrap_or(&grant.mode)),
        )
        .await?;
        let url = request_origin_url(&headers)
            .ok_or_else(|| AppError::bad_request("missing origin host"))?;
        value["url"] = Value::String(url);
        value["prefix"] = Value::String(String::new());
        return Ok(Json(value));
    }
    let mount = state
        .db
        .federation_mount_by_root(root.id, grant.user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::GrantRevoked)?;
    if !mount.allow_chain_share {
        return Err(AppError::ChainSharingDisabled);
    }
    let (client, _) =
        crate::federation::mounts::client_for_root(&state, grant.user_id, root.id).await?;
    let value = match client
        .direct_session(
            mount.grant_id,
            request.peer_instance.trim(),
            request.path.as_deref(),
            request.mode.as_deref(),
        )
        .await
    {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(
                code = %error.code,
                message = %error.message,
                "upstream direct-session failed"
            );
            return Err(error.into_app());
        }
    };
    Ok(Json(json!({
        "url": value.get("url").cloned().unwrap_or(Value::Null),
        "token": value.get("token").cloned().unwrap_or(Value::Null),
        "grant": value.get("grant").cloned().unwrap_or(Value::Null),
        "expires_at": value.get("expires_at").cloned().unwrap_or(Value::Null),
        "prefix": value.get("prefix").cloned().unwrap_or(Value::String(String::new())),
    })))
}

fn request_origin_url(headers: &HeaderMap) -> Option<String> {
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))?
        .to_str()
        .ok()?
        .trim();
    if host.is_empty() || host.contains('/') || host.contains(' ') || host.contains('\\') {
        return None;
    }
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| *value == "http" || *value == "https")
        .unwrap_or("http");
    Some(format!("{proto}://{host}"))
}

pub async fn grants(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let owner = state
        .db
        .find_user_by_id(auth.token.user_id)
        .await
        .map_err(AppError::internal)?;
    let preferences = state
        .db
        .get_user_preferences(auth.token.user_id)
        .await
        .map_err(AppError::internal)?;
    let roots = state
        .db
        .list_roots(auth.token.user_id)
        .await
        .map_err(AppError::internal)?;
    let mut items = Vec::new();
    for grant in auth.grants.iter().filter(|grant| {
        roots
            .iter()
            .find(|root| root.id == grant.root_id)
            .is_some_and(|root| root.is_remote() || std::path::Path::new(&grant.real_path).is_dir())
    }) {
        let root = roots.iter().find(|root| root.id == grant.root_id);
        let mut capabilities: Vec<String> = CAPABILITIES
            .iter()
            .map(|value| (*value).to_owned())
            .collect();
        let mut root_online = true;
        let mut root_error: Option<String> = None;
        let mut owner_name = owner
            .as_ref()
            .map(|user| user.username.clone())
            .unwrap_or_default();
        let mut avatar_version = preferences.avatar_version;
        if let Some(root) = root
            && root.is_remote()
        {
            match state
                .db
                .federation_mount_by_root(root.id, auth.token.user_id)
                .await
            {
                Ok(Some(mount)) => {
                    let upstream: Vec<String> =
                        serde_json::from_str(&mount.capabilities).unwrap_or_default();
                    if !upstream.is_empty() {
                        capabilities.retain(|value| upstream.contains(value));
                    }
                    root_online = mount.last_error_code.is_none();
                    root_error = mount.last_error_code;
                    // A chained grant belongs to the origin directory, not to
                    // this middle instance. Expose the origin owner metadata
                    // that was cached when the mount was created.
                    owner_name = mount.owner_name;
                    avatar_version = mount.avatar_version;
                }
                _ => {
                    root_online = false;
                    root_error = Some("MOUNT_MISSING".to_owned());
                }
            }
        }
        let effective_mode = if grant.mode == "rw" && !root.is_none_or(|root| root.read_only) {
            "rw"
        } else {
            "ro"
        };
        items.push(json!({
            "id": grant.id,
            "label": grant.label,
            "mode": effective_mode,
            "root_online": root_online,
            "root_error": root_error,
            "owner_name": owner_name,
            "avatar_version": avatar_version,
            "allow_chain_share": grant.allow_chain_share,
            "allow_public_share": grant.allow_public_share,
            "allow_chain_grant": grant.allow_chain_grant,
            "chain_depth": grant.chain_depth,
            "chain_path": serde_json::from_str::<Vec<String>>(&grant.chain_path)
                .unwrap_or_default(),
            "capabilities": capabilities,
        }));
    }
    Ok(Json(json!({
        "token_name": auth.token.name,
        "token_prefix": auth.token.prefix,
        "token_expires_at": auth.token.expires_at,
        "grants": items,
    })))
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    grant: i64,
    path: Option<String>,
    cursor: Option<String>,
    limit: Option<usize>,
    sort: Option<String>,
    order: Option<String>,
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let grant = auth.grant(&state, query.grant).await?;
    log_read(&state, auth.token.user_id, auth.token.id, grant.id, "list");
    let path = query.path.unwrap_or_default();
    if let Some(remote) = remote_grant(&state, grant, false).await? {
        let remote_path = remote_path(&remote, &path)?;
        let Json(mut value) = crate::federation::proxy::list(
            &state,
            grant.user_id,
            &remote.root,
            Some(remote_path.as_str()),
            query.cursor.as_deref(),
            query.limit,
            query.sort.as_deref(),
            query.order.as_deref(),
            true,
        )
        .await?;
        value["path"] = json!(path);
        return Ok(Json(value));
    }
    let resolved = resolve_grant(&state, grant, &path, false).await?;
    let sort = query.sort.unwrap_or_else(|| "name".to_owned());
    let order = query.order.unwrap_or_else(|| "asc".to_owned());
    if !matches!(sort.as_str(), "name" | "modified" | "size") {
        return Err(AppError::bad_request("invalid sort"));
    }
    if !matches!(order.as_str(), "asc" | "desc") {
        return Err(AppError::bad_request("invalid order"));
    }
    let limit = query.limit.unwrap_or(500).clamp(1, 2000);
    let offset = query
        .cursor
        .as_deref()
        .map(decode_cursor)
        .transpose()?
        .unwrap_or(0);
    let listing_base = resolved.absolute.clone();
    let entries = tokio::task::spawn_blocking(move || fsops::list_dir(&resolved, &sort, &order))
        .await
        .map_err(|error| AppError::internal(anyhow::Error::from(error)))??;
    let preferences = state
        .db
        .get_user_preferences(grant.user_id)
        .await
        .map_err(AppError::internal)?;
    let mut entries = if preferences.show_hidden {
        entries
    } else {
        entries.into_iter().filter(|entry| !entry.hidden).collect()
    };
    entries.retain(|entry| !entry.is_symlink || entry.symlink_state.as_deref() == Some("ok"));
    let video_enabled = {
        let settings = state.settings();
        settings.settings.thumbnails.enabled
            && settings.settings.thumbnails.video
            && state.ffmpeg.is_some()
    };
    let total = entries.len();
    let page_entries: Vec<_> = entries.drain(..).skip(offset).take(limit).collect();
    let panorama_paths: Vec<(String, std::path::PathBuf)> = page_entries
        .iter()
        .filter(|entry| !entry.is_dir && entry.mime_type.starts_with("image/"))
        .map(|entry| (entry.name.clone(), listing_base.join(&entry.name)))
        .collect();
    let panorama_flags = tokio::task::spawn_blocking(move || {
        panorama_paths
            .into_iter()
            .filter_map(|(name, path)| crate::properties::is_panorama_path(&path).then_some(name))
            .collect::<std::collections::HashSet<_>>()
    })
    .await
    .unwrap_or_default();
    let page: Vec<Value> = page_entries
        .into_iter()
        .map(|entry| {
            let panorama = panorama_flags.contains(&entry.name);
            json!({
                "name": entry.name,
                "hidden": entry.hidden,
                "is_dir": entry.is_dir,
                "is_symlink": entry.is_symlink,
                "symlink_state": entry.symlink_state,
                "symlink_target": entry.symlink_target,
                "size": entry.size,
                "modified": entry.modified,
                "mime_type": entry.mime_type,
                "has_preview": !entry.is_dir && crate::thumbs::can_preview(&entry.name, video_enabled),
                "readable": entry.readable,
                "writable": entry.writable,
                "can_delete": entry.can_delete,
                "hardlink_count": entry.hardlink_count,
                "panorama": panorama,
            })
        })
        .collect();
    let next_cursor = (offset.saturating_add(limit) < total).then(|| encode_cursor(offset + limit));
    Ok(Json(json!({
        "path": path,
        "read_only": grant.mode != "rw",
        "entries": page,
        "next_cursor": next_cursor,
        "total": total,
    })))
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    grant: i64,
    q: String,
    limit: Option<usize>,
    cursor: Option<String>,
    kind: Option<String>,
    min_size: Option<u64>,
    max_size: Option<u64>,
    modified_after: Option<i64>,
    modified_before: Option<i64>,
    is_dir: Option<bool>,
    path: Option<String>,
}

pub async fn search(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<SearchQuery>,
) -> Result<Json<Value>, AppError> {
    let auth = authenticate(&state, &headers).await?;
    if !state
        .public_rate
        .allow(&format!("federation:search:{}", auth.token.id), 30, 60)
    {
        return Err(AppError::TooManyRequests);
    }
    let grant = auth.grant(&state, query.grant).await?;
    log_read(
        &state,
        auth.token.user_id,
        auth.token.id,
        grant.id,
        "search",
    );
    let text = query.q.trim();
    let spec = parse_search_spec(text)?;
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let requested_path = query.path.clone().unwrap_or_default();

    if let Some(remote) = remote_grant(&state, grant, false).await? {
        let Json(value) = crate::federation::proxy::search(
            &state,
            grant.user_id,
            &remote.root,
            PeerSearch {
                query: text,
                limit,
                cursor: query.cursor.as_deref(),
                path: query.path.as_deref(),
                kind: query.kind.as_deref(),
                min_size: query.min_size,
                max_size: query.max_size,
                modified_after: query.modified_after,
                modified_before: query.modified_before,
                is_dir: query.is_dir,
            },
            &remote.base,
        )
        .await?;
        return Ok(Json(json!({
            "indexed": value.get("indexed").cloned().unwrap_or(json!(true)),
            "index_state": value.get("index_state").cloned().unwrap_or(json!("ready")),
            "applied_path": value.get("applied_path").cloned().unwrap_or(Value::Null),
            "scope_unsupported": value.get("scope_unsupported").cloned().unwrap_or(json!(false)),
            "degraded_query": value.get("degraded_query").cloned().unwrap_or(json!(false)),
            "results": value.get("entries").cloned().unwrap_or_else(|| json!([])),
            "next_cursor": value.get("next_cursor").cloned().unwrap_or(Value::Null),
        })));
    }

    let resolved = resolve_grant(&state, grant, &requested_path, false).await?;
    let absolute = resolved.absolute.to_string_lossy().to_string();
    let applied_path = resolved.relative.clone();
    let (mime_prefix, mut is_dir) = match query.kind.as_deref() {
        Some("image") => (Some("image/%".to_owned()), None),
        Some("video") => (Some("video/%".to_owned()), None),
        Some("audio") => (Some("audio/%".to_owned()), None),
        Some("text") => (Some("text/%".to_owned()), None),
        Some("pdf") => (Some("application/pdf".to_owned()), None),
        Some("dir") => (None, Some(true)),
        Some("file") => (None, Some(false)),
        Some(other) if !other.is_empty() => {
            return Err(AppError::bad_request("invalid search kind"));
        }
        _ => (None, None),
    };
    is_dir = query.is_dir.or(is_dir);
    let filters = crate::db::IndexSearchFilters {
        min_size: query.min_size,
        max_size: query.max_size,
        modified_after: query.modified_after,
        modified_before: query.modified_before,
        is_dir,
        mime_prefix,
    };

    let (index_state, indexed) = if state
        .jobs
        .active_job_for_path(crate::jobs::JobKind::Index, &absolute)
        .is_some()
    {
        ("indexing", false)
    } else {
        match state
            .db
            .index_status(&absolute)
            .await
            .map_err(AppError::internal)?
        {
            Some((status, _, _, _, partial)) => match status.as_str() {
                "ready" if partial => ("partial", true),
                "ready" => ("ready", true),
                "stale" if partial => ("partial", true),
                "stale" => ("stale", true),
                "indexing" => ("indexing", false),
                "error" => ("error", false),
                _ => ("missing", false),
            },
            None => ("missing", false),
        }
    };

    if !indexed {
        return Ok(Json(json!({
            "indexed": false,
            "index_state": index_state,
            "applied_path": applied_path,
            "degraded_query": false,
            "results": [],
            "next_cursor": Value::Null,
        })));
    }

    let cursor = query
        .cursor
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(decode_search_cursor)
        .transpose()?;
    let preferences = state
        .db
        .get_user_preferences(grant.user_id)
        .await
        .map_err(AppError::internal)?;
    let (entries, next) = state
        .db
        .search_entries_all(
            spec,
            root_path_bounds(&absolute),
            preferences.show_hidden,
            limit as i64,
            cursor,
            filters,
        )
        .await
        .map_err(AppError::internal)?;
    let base = grant.real_path.trim_end_matches(['/', '\\']);
    let results: Vec<Value> = entries
        .into_iter()
        .filter_map(|entry| {
            let relative = entry.real_path.strip_prefix(base)?;
            let path = relative.trim_start_matches(['/', '\\']).replace('\\', "/");
            (!path.is_empty()).then(|| {
                json!({
                    "path": path,
                    "name": entry.name,
                    "is_dir": entry.is_dir,
                    "size": entry.size,
                    "modified": entry.mtime,
                    "mime_type": entry.mime_type,
                    "has_preview": entry.has_preview,
                    "rank": entry.rank,
                })
            })
        })
        .collect();
    let next_cursor = next.map(encode_search_cursor);
    Ok(Json(json!({
        "indexed": true,
        "index_state": index_state,
        "applied_path": applied_path,
        "degraded_query": false,
        "results": results,
        "next_cursor": next_cursor,
    })))
}

#[derive(Debug, Deserialize)]
pub struct DirSizeQuery {
    grant: i64,
    path: Option<String>,
}

pub async fn dir_size(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<DirSizeQuery>,
) -> Result<Json<Value>, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let grant = auth.grant(&state, query.grant).await?;
    log_read(
        &state,
        auth.token.user_id,
        auth.token.id,
        grant.id,
        "dir-size",
    );
    let path = query.path.unwrap_or_default();
    if remote_grant(&state, grant, false).await?.is_some() {
        return Err(AppError::RemoteUnsupported);
    }
    let resolved = resolve_grant(&state, grant, &path, false).await?;
    let absolute = resolved.absolute.clone();
    // Bound the walk: a shared directory can contain millions of files, and an
    // unbounded scan blocks the blocking pool while the peer's disk is busy.
    // Callers get `truncated` and can show a partial size instead of timing out.
    let cancel = tokio_util::sync::CancellationToken::new();
    let usage = tokio::task::spawn_blocking(move || {
        fsops::dir_size_scan(
            &absolute,
            &[],
            &cancel,
            true,
            DIR_SIZE_BUDGET,
            DIR_SIZE_MAX_ENTRIES,
            &mut |_: &std::path::Path, _: u64, _: u64, _: u64, _: i64, _: bool| {},
        )
    })
    .await
    .map_err(|error| AppError::internal(anyhow::Error::from(error)))??;
    Ok(Json(json!({
        "bytes": usage.total,
        "actual_bytes": usage.actual,
        "hardlink_files": usage.hardlink_files,
        "files": usage.directories,
        "truncated": usage.partial,
    })))
}

#[derive(Debug, Deserialize)]
pub struct StatQuery {
    grant: i64,
    path: Option<String>,
}

pub async fn stat(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<StatQuery>,
) -> Result<Json<Value>, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let grant = auth.grant(&state, query.grant).await?;
    log_read(&state, auth.token.user_id, auth.token.id, grant.id, "stat");
    let path = query.path.unwrap_or_default();
    if let Some(remote) = remote_grant(&state, grant, false).await? {
        let remote_path = remote_path(&remote, &path)?;
        let Json(mut value) =
            crate::federation::proxy::stat(&state, grant.user_id, &remote.root, &remote_path)
                .await?;
        let upstream_read_only = value
            .get("read_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let upstream_writable = value
            .get("writable")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        value["path"] = json!(path);
        value["read_only"] = json!(grant.mode != "rw" || upstream_read_only);
        let writable = grant.mode == "rw" && upstream_writable;
        value["writable"] = json!(writable);
        if !writable {
            value["can_delete"] = json!(false);
        }
        return Ok(Json(value));
    }
    let resolved = resolve_grant(&state, grant, &path, false).await?;
    let is_dir = resolved.absolute.is_dir();
    if is_dir {
        let metadata = tokio::fs::metadata(&resolved.absolute)
            .await
            .map_err(fsops::io_error)?;
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or_default();
        let (readable, writable) = tokio::task::spawn_blocking({
            let path = resolved.absolute.clone();
            move || fsops::entry_access(&path, true)
        })
        .await
        .map_err(|error| AppError::internal(anyhow::Error::from(error)))?;
        return Ok(Json(json!({
            "path": path,
            "is_dir": true,
            "size": 0,
            "modified": modified,
            "etag": "",
            "readable": readable,
            "writable": writable && grant.mode == "rw",
            "read_only": grant.mode != "rw" || !writable,
        })));
    }
    let absolute = resolved.absolute.clone();
    let info = tokio::task::spawn_blocking(move || fsops::file_info(&absolute))
        .await
        .map_err(|error| AppError::internal(anyhow::Error::from(error)))??;
    let (readable, writable) = tokio::task::spawn_blocking({
        let path = resolved.absolute.clone();
        move || fsops::entry_access(&path, false)
    })
    .await
    .map_err(|error| AppError::internal(anyhow::Error::from(error)))?;
    Ok(Json(json!({
        "path": path,
        "is_dir": is_dir,
        "size": info.size,
        "modified": info.modified,
        "etag": info.etag,
        "mime_type": mime_guess::from_path(&resolved.absolute)
            .first_or_octet_stream()
            .to_string(),
        "readable": readable,
        "writable": writable && grant.mode == "rw",
        "read_only": grant.mode != "rw" || !writable,
    })))
}

#[derive(Debug, Deserialize)]
pub struct DownloadQuery {
    grant: i64,
    path: Option<String>,
    inline: Option<String>,
}

pub async fn download(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<DownloadQuery>,
) -> Result<Response, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let grant = auth.grant(&state, query.grant).await?;
    let path = query.path.unwrap_or_default();
    let inline = query
        .inline
        .as_deref()
        .is_some_and(|value| matches!(value, "1" | "true" | "yes" | "on"));
    if let Some(remote) = remote_grant(&state, grant, false).await? {
        let remote_path = remote_path(&remote, &path)?;
        return crate::federation::proxy::download(
            &state,
            grant.user_id,
            &remote.root,
            &remote_path,
            inline,
            &headers,
        )
        .await;
    }
    let resolved = resolve_grant(&state, grant, &path, false).await?;
    let size = tokio::fs::metadata(&resolved.absolute)
        .await
        .map(|metadata| metadata.len() as i64)
        .unwrap_or_default();
    let started = Instant::now();
    let response = crate::files::serve_file(
        &headers,
        Some(std::path::Path::new(&resolved.root.real_path)),
        &resolved.absolute,
        inline,
    )
    .await;
    let _ = state
        .db
        .federation_log(
            auth.token.user_id,
            auth.token.id,
            Some(grant.id),
            "download",
            Some(path.as_str()),
            if response.is_ok() { 200 } else { 500 },
            size,
            started.elapsed().as_millis() as i64,
            auth::client_ip(&headers).as_deref(),
        )
        .await;
    response
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct MkdirRequest {
    grant: i64,
    path: String,
}

pub async fn mkdir(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<MkdirRequest>,
) -> Result<Response, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let grant = auth.grant(&state, request.grant).await?.clone();
    let token_id = auth.token.id;
    let user_id = auth.token.user_id;
    let idempotency_path = request.path.clone();
    idempotent(
        &state,
        token_id,
        &headers,
        "mkdir",
        Some(&idempotency_path),
        &request_hash(&request)?,
        || async {
            if let Some(remote) = remote_grant(&state, &grant, true).await? {
                let full = remote_path(&remote, &request.path)?;
                let (parent, name) = full.rsplit_once('/').unwrap_or(("", full.as_str()));
                let started = Instant::now();
                let result = crate::federation::proxy::mkdir(
                    &state,
                    grant.user_id,
                    &remote.root,
                    parent,
                    name,
                )
                .await;
                log_op(
                    &state,
                    user_id,
                    token_id,
                    grant.id,
                    "mkdir",
                    Some(&request.path),
                    result.is_ok(),
                    started,
                )
                .await;
                let _ = result?;
                return Ok(
                    (StatusCode::CREATED, Json(json!({ "path": request.path }))).into_response()
                );
            }
            let resolved = resolve_grant(&state, &grant, &request.path, true).await?;
            let absolute = resolved.entry_path.clone();
            let relative = request.path.clone();
            let started = Instant::now();
            let result = tokio::task::spawn_blocking(move || fsops::create_directory(&absolute))
                .await
                .map_err(|error| AppError::internal(anyhow::Error::from(error)))?;
            log_op(
                &state,
                user_id,
                token_id,
                grant.id,
                "mkdir",
                Some(&relative),
                result.is_ok(),
                started,
            )
            .await;
            let created = result?;
            if !created {
                return Err(AppError::Conflict("directory already exists".to_owned()));
            }
            Ok((StatusCode::CREATED, Json(json!({ "path": relative }))).into_response())
        },
    )
    .await
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct TouchRequest {
    grant: i64,
    path: String,
}

pub async fn touch(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<TouchRequest>,
) -> Result<Response, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let grant = auth.grant(&state, request.grant).await?.clone();
    let token_id = auth.token.id;
    let user_id = auth.token.user_id;
    let idempotency_path = request.path.clone();
    idempotent(
        &state,
        token_id,
        &headers,
        "touch",
        Some(&idempotency_path),
        &request_hash(&request)?,
        || async {
            if let Some(remote) = remote_grant(&state, &grant, true).await? {
                let full = remote_path(&remote, &request.path)?;
                let (parent, name) = full.rsplit_once('/').unwrap_or(("", full.as_str()));
                let started = Instant::now();
                let result = crate::federation::proxy::touch(
                    &state,
                    grant.user_id,
                    &remote.root,
                    parent,
                    name,
                )
                .await;
                log_op(
                    &state,
                    user_id,
                    token_id,
                    grant.id,
                    "touch",
                    Some(&request.path),
                    result.is_ok(),
                    started,
                )
                .await;
                let _ = result?;
                return Ok(
                    (StatusCode::CREATED, Json(json!({ "path": request.path }))).into_response()
                );
            }
            let resolved = resolve_grant(&state, &grant, &request.path, true).await?;
            if resolved.leaf_symlink {
                return Err(AppError::Conflict("path already exists".to_owned()));
            }
            let absolute = resolved.entry_path.clone();
            if std::fs::symlink_metadata(&absolute).is_ok() {
                return Err(AppError::Conflict("path already exists".to_owned()));
            }
            let relative = request.path.clone();
            let started = Instant::now();
            let result = tokio::task::spawn_blocking(move || fsops::touch_file(&absolute))
                .await
                .map_err(|error| AppError::internal(anyhow::Error::from(error)))?;
            log_op(
                &state,
                user_id,
                token_id,
                grant.id,
                "touch",
                Some(&relative),
                result.is_ok(),
                started,
            )
            .await;
            result?;
            Ok((StatusCode::CREATED, Json(json!({ "path": relative }))).into_response())
        },
    )
    .await
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct SetMtimeRequest {
    grant: i64,
    path: String,
    mtime: i64,
}

pub async fn set_mtime(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<SetMtimeRequest>,
) -> Result<Response, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let grant = auth.grant(&state, request.grant).await?.clone();
    if grant.mode != "rw" {
        return Err(AppError::Forbidden);
    }
    let token_id = auth.token.id;
    let mtime = crate::files::validate_upload_mtime(Some(request.mtime))?.unwrap_or(0);
    let idempotency_path = request.path.clone();
    idempotent(
        &state,
        token_id,
        &headers,
        "set-mtime",
        Some(&idempotency_path),
        &request_hash(&request)?,
        || async {
            if let Some(remote) = remote_grant(&state, &grant, true).await? {
                let full = remote_path(&remote, &request.path)?;
                let Json(value) = crate::federation::proxy::set_mtime(
                    &state,
                    grant.user_id,
                    &remote.root,
                    &full,
                    mtime,
                )
                .await?;
                return Ok(Json(value).into_response());
            }
            let resolved = resolve_grant(&state, &grant, &request.path, true).await?;
            if resolved.leaf_symlink {
                return Err(AppError::invalid_path(
                    "set-mtime does not follow symbolic links",
                ));
            }
            let absolute = resolved.entry_path.clone();
            if mtime > 0 {
                let modified = std::time::UNIX_EPOCH
                    .checked_add(Duration::from_secs(mtime as u64))
                    .ok_or_else(|| AppError::bad_request("mtime is out of range"))?;
                tokio::task::spawn_blocking(move || crate::fsops::set_mtime(&absolute, modified))
                    .await
                    .map_err(|error| AppError::internal(anyhow::Error::from(error)))??;
            }
            Ok(Json(json!({ "path": request.path })).into_response())
        },
    )
    .await
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct RenameRequest {
    grant: i64,
    path: String,
    name: String,
}

pub async fn rename(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<RenameRequest>,
) -> Result<Response, AppError> {
    validate_name(&request.name)?;
    let auth = authenticate(&state, &headers).await?;
    let grant = auth.grant(&state, request.grant).await?.clone();
    let token_id = auth.token.id;
    let user_id = auth.token.user_id;
    let idempotency_path = request.path.clone();
    idempotent(
        &state,
        token_id,
        &headers,
        "rename",
        Some(&idempotency_path),
        &request_hash(&request)?,
        || async {
            if normalize_relative(&request.path)?.is_empty() {
                return Err(AppError::invalid_path("the grant root cannot be renamed"));
            }
            if let Some(remote) = remote_grant(&state, &grant, true).await? {
                let full = remote_path(&remote, &request.path)?;
                let started = Instant::now();
                let result = crate::federation::proxy::rename(
                    &state,
                    grant.user_id,
                    &remote.root,
                    &full,
                    &request.name,
                )
                .await;
                log_op(
                    &state,
                    user_id,
                    token_id,
                    grant.id,
                    "rename",
                    Some(&request.path),
                    result.is_ok(),
                    started,
                )
                .await;
                let _ = result?;
                let parent = request
                    .path
                    .rsplit_once('/')
                    .map(|(dir, _)| dir)
                    .unwrap_or("");
                let new_path = if parent.is_empty() {
                    request.name.clone()
                } else {
                    format!("{parent}/{}", request.name)
                };
                return Ok(Json(json!({ "path": new_path })).into_response());
            }
            if normalize_relative(&request.path)?.is_empty() {
                return Err(AppError::invalid_path("the grant root cannot be renamed"));
            }
            let resolved = resolve_grant(&state, &grant, &request.path, true).await?;
            let target = resolved
                .entry_path
                .parent()
                .ok_or(AppError::bad_request("cannot rename root"))?
                .join(&request.name);
            if std::fs::symlink_metadata(&target).is_ok() {
                return Err(AppError::Conflict("target already exists".to_owned()));
            }
            let relative = request.path.clone();
            let started = Instant::now();
            let source = resolved.entry_path.clone();
            let result = tokio::task::spawn_blocking(move || fsops::rename_path(&source, &target))
                .await
                .map_err(|error| AppError::internal(anyhow::Error::from(error)))?;
            log_op(
                &state,
                user_id,
                token_id,
                grant.id,
                "rename",
                Some(&relative),
                result.is_ok(),
                started,
            )
            .await;
            result?;
            let parent = relative.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
            let new_path = if parent.is_empty() {
                request.name.clone()
            } else {
                format!("{parent}/{}", request.name)
            };
            Ok(Json(json!({ "path": new_path })).into_response())
        },
    )
    .await
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct DeleteRequest {
    grant: i64,
    paths: Vec<String>,
}

pub async fn delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<DeleteRequest>,
) -> Result<Response, AppError> {
    if request.paths.is_empty() || request.paths.len() > 1000 {
        return Err(AppError::bad_request("paths must contain 1-1000 items"));
    }
    let auth = authenticate(&state, &headers).await?;
    let grant = auth.grant(&state, request.grant).await?.clone();
    let token_id = auth.token.id;
    let user_id = auth.token.user_id;
    idempotent(
        &state,
        token_id,
        &headers,
        "delete",
        None,
        &request_hash(&request)?,
        || async {
            if request
                .paths
                .iter()
                .any(|path| normalize_relative(path).is_ok_and(|value| value.is_empty()))
            {
                return Err(AppError::invalid_path("the grant root cannot be deleted"));
            }
            if let Some(remote) = remote_grant(&state, &grant, true).await? {
                let mut translated = Vec::with_capacity(request.paths.len());
                for path in &request.paths {
                    translated.push(remote_path(&remote, path)?);
                }
                let started = Instant::now();
                let result = crate::federation::proxy::delete_many(
                    &state,
                    grant.user_id,
                    &remote.root,
                    &translated,
                )
                .await;
                log_op(
                    &state,
                    user_id,
                    token_id,
                    grant.id,
                    "delete",
                    None,
                    result.is_ok(),
                    started,
                )
                .await;
                let mut value = result?;
                for key in ["done", "failed"] {
                    if let Some(items) = value.get_mut(key).and_then(Value::as_array_mut) {
                        for item in items {
                            if let Some(path) = item.get("path").and_then(Value::as_str) {
                                let mapped = strip_base(&remote.base, path);
                                item["path"] = json!(mapped);
                            }
                        }
                    }
                }
                return Ok(Json(value).into_response());
            }
            let mut done = Vec::new();
            let mut failed = Vec::new();
            for path in request.paths.clone() {
                if normalize_relative(&path)?.is_empty() {
                    failed.push(json!({
                        "path": path,
                        "code": "INVALID_PATH",
                        "message": "the grant root cannot be deleted",
                    }));
                    continue;
                }
                match resolve_grant(&state, &grant, &path, true).await {
                    Ok(resolved) => {
                        let absolute = resolved.entry_path.clone();
                        let relative = path.clone();
                        let started = Instant::now();
                        let result = tokio::task::spawn_blocking(move || {
                            fsops::remove_path(&absolute, &relative)
                        })
                        .await
                        .map_err(|error| AppError::internal(anyhow::Error::from(error)))?;
                        log_op(
                            &state,
                            user_id,
                            token_id,
                            grant.id,
                            "delete",
                            Some(&path),
                            result.is_ok(),
                            started,
                        )
                        .await;
                        match result {
                            Ok(()) => done.push(json!({ "path": path })),
                            Err(error) => failed.push(json!({
                                "path": path,
                                "code": error.code(),
                                "message": error.to_string(),
                            })),
                        }
                    }
                    Err(error) => failed.push(json!({
                        "path": path,
                        "code": error.code(),
                        "message": error.to_string(),
                    })),
                }
            }
            if failed.is_empty() {
                Ok(Json(json!({ "done": done, "failed": [] })).into_response())
            } else if done.is_empty() {
                Err(AppError::NotFound)
            } else {
                Ok((
                    StatusCode::MULTI_STATUS,
                    Json(json!({ "done": done, "failed": failed })),
                )
                    .into_response())
            }
        },
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn log_op(
    state: &Arc<AppState>,
    user_id: i64,
    token_id: i64,
    grant_id: i64,
    op: &str,
    path: Option<&str>,
    ok: bool,
    started: Instant,
) {
    let _ = state
        .db
        .federation_log(
            user_id,
            token_id,
            Some(grant_id),
            op,
            path,
            if ok { 200 } else { 500 },
            0,
            started.elapsed().as_millis() as i64,
            None,
        )
        .await;
}

#[derive(Debug, Deserialize)]
pub struct ThumbWarmRequest {
    grant: i64,
    paths: Vec<String>,
    width: Option<u32>,
}

pub async fn thumb_warm(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<ThumbWarmRequest>,
) -> Result<Json<Value>, AppError> {
    let auth = authenticate(&state, &headers).await?;
    if !state
        .public_rate
        .allow(&format!("federation:warm:{}", auth.token.id), 2, 60)
    {
        return Err(AppError::TooManyRequests);
    }
    let grant = auth.grant(&state, request.grant).await?;
    if request.paths.is_empty() || request.paths.len() > 500 {
        return Err(AppError::bad_request("paths must contain 1-500 items"));
    }
    let settings = state.settings();
    if !settings.settings.thumbnails.enabled {
        return Ok(Json(json!({
            "queued": 0,
            "cached": 0,
            "skipped": 0,
            "disabled": true,
        })));
    }
    let width = request.width.unwrap_or(256).clamp(16, 1024);
    let edge = width;
    let fit = crate::thumbs::Fit::from_query(None);
    if let Some(remote) = remote_grant(&state, grant, false).await? {
        let mut mapped = Vec::with_capacity(request.paths.len());
        for path in &request.paths {
            mapped.push(remote_path(&remote, path)?);
        }
        return crate::federation::proxy::thumb_warm(
            &state,
            grant.user_id,
            &remote.root,
            &mapped,
            width,
        )
        .await;
    }
    let cache_dir = settings.settings.cache_dir.join("thumbs");
    let video_enabled = settings.settings.thumbnails.video && state.ffmpeg.is_some();
    let started = Instant::now();
    let mut queued = 0_u64;
    let mut cached = 0_u64;
    let mut skipped = 0_u64;
    for path in &request.paths {
        let resolved = match resolve_grant(&state, grant, path, false).await {
            Ok(resolved) => resolved,
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        if !resolved.absolute.is_file() {
            skipped += 1;
            continue;
        }
        let name = resolved
            .absolute
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        if !crate::thumbs::can_preview(name, video_enabled) {
            skipped += 1;
            continue;
        }
        let Ok((key, cache_path, _)) =
            crate::thumbs::thumb_paths(&cache_dir, &resolved.absolute, width, fit, edge, 0)
        else {
            skipped += 1;
            continue;
        };
        if tokio::fs::metadata(&cache_path).await.is_ok() {
            cached += 1;
            continue;
        }
        if state
            .jobs
            .active_job_exact(crate::jobs::JobKind::Thumbnail, &key)
            .is_some()
        {
            queued += 1;
            continue;
        }
        let scope = crate::thumbs::ThumbScope {
            root_id: Some(grant.root_id),
            share_id: None,
            item_id: None,
            path: resolved.relative.clone(),
        };
        match crate::thumbs::thumbnail_response(
            &state,
            resolved.absolute.clone(),
            width,
            edge,
            fit,
            0,
            grant.user_id,
            &headers,
            Some(scope),
            false,
        )
        .await
        {
            Ok(_) => queued += 1,
            Err(_) => skipped += 1,
        }
    }
    let _ = state
        .db
        .federation_log(
            auth.token.user_id,
            auth.token.id,
            Some(grant.id),
            "thumb-warm",
            None,
            200,
            queued as i64,
            started.elapsed().as_millis() as i64,
            None,
        )
        .await;
    Ok(Json(json!({
        "queued": queued,
        "cached": cached,
        "skipped": skipped,
        "disabled": false,
    })))
}

#[derive(Debug, Deserialize)]
pub struct AudioInfoQuery {
    grant: i64,
    path: Option<String>,
}

pub async fn audio_info(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<AudioInfoQuery>,
) -> Result<Json<Value>, AppError> {
    let auth = authenticate(&state, &headers).await?;
    if !state
        .public_rate
        .allow(&format!("federation:audio:{}", auth.token.id), 30, 60)
    {
        return Err(AppError::TooManyRequests);
    }
    let grant = auth.grant(&state, query.grant).await?;
    let path = query.path.unwrap_or_default();
    if let Some(remote) = remote_grant(&state, grant, false).await? {
        let remote_path = remote_path(&remote, &path)?;
        return crate::federation::proxy::audio_info(
            &state,
            grant.user_id,
            &remote.root,
            &remote_path,
        )
        .await;
    }
    let resolved = resolve_grant(&state, grant, &path, false).await?;
    if !resolved.absolute.is_file() {
        return Err(AppError::NotFound);
    }
    let Some(ffmpeg) = state.ffmpeg.clone() else {
        return Ok(Json(json!({
            "ffmpeg": false,
            "tracks": [],
            "default_track": null,
            "has_supported_track": true,
        })));
    };
    let tracks = crate::media::probe_tracks(&ffmpeg, &resolved.absolute).await?;
    let default_track = tracks
        .iter()
        .position(|track| track.get("default").and_then(Value::as_bool) == Some(true))
        .or(if tracks.is_empty() { None } else { Some(0) });
    let has_supported_track = tracks
        .iter()
        .any(|track| track.get("supported").and_then(Value::as_bool) == Some(true));
    Ok(Json(json!({
        "ffmpeg": true,
        "tracks": tracks,
        "default_track": default_track,
        "has_supported_track": has_supported_track,
    })))
}

#[derive(Debug, Deserialize)]
pub struct ZipRequest {
    grant: i64,
    paths: Vec<String>,
    name: Option<String>,
}

pub async fn zip(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<ZipRequest>,
) -> Result<Response, AppError> {
    if request.paths.is_empty() || request.paths.len() > 1000 {
        return Err(AppError::bad_request("select between 1 and 1000 paths"));
    }
    let auth = authenticate(&state, &headers).await?;
    if !state
        .public_rate
        .allow(&format!("federation:zip:{}", auth.token.id), 5, 60)
    {
        return Err(AppError::TooManyRequests);
    }
    let grant = auth.grant(&state, request.grant).await?;
    if let Some(remote) = remote_grant(&state, grant, false).await? {
        let mut mapped = Vec::with_capacity(request.paths.len());
        for path in &request.paths {
            mapped.push(remote_path(&remote, path)?);
        }
        return crate::federation::proxy::zip_stream(
            &state,
            grant.user_id,
            &remote.root,
            &mapped,
            request.name.as_deref(),
        )
        .await;
    }
    let mut selected = Vec::with_capacity(request.paths.len());
    for path in &request.paths {
        selected.push(resolve_grant(&state, grant, path, false).await?);
    }
    let settings = state.settings();
    let max_bytes = settings.settings.downloads.zip_max_bytes;
    let max_files = settings.settings.downloads.zip_max_files;
    let entries = tokio::task::spawn_blocking(move || {
        let mut entries = Vec::new();
        let mut total_bytes = 0_u64;
        for resolved in &selected {
            fsops::collect_zip_path(
                resolved,
                &mut entries,
                &mut total_bytes,
                max_bytes,
                max_files,
                false,
            )?;
        }
        Ok::<_, AppError>(entries)
    })
    .await
    .map_err(|error| AppError::internal(anyhow::anyhow!("zip preparation failed: {error}")))??;
    crate::files::zip_response(
        &state,
        entries,
        request
            .name
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or("filehub.zip"),
    )
}

#[derive(Debug, Deserialize)]
pub struct ArchiveZipRequest {
    grant: i64,
    #[serde(default)]
    dir: String,
    paths: Vec<String>,
    name: String,
}

pub async fn archive_zip(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<ArchiveZipRequest>,
) -> Result<Json<Value>, AppError> {
    let auth = authenticate(&state, &headers).await?;
    if !state
        .public_rate
        .allow(&format!("federation:archive-zip:{}", auth.token.id), 5, 60)
    {
        return Err(AppError::TooManyRequests);
    }
    let grant = auth.grant(&state, request.grant).await?;
    if grant.mode != "rw" {
        return Err(AppError::Forbidden);
    }
    if let Some(remote) = remote_grant(&state, grant, true).await? {
        let (client, mount) =
            crate::federation::mounts::client_for_write(&state, grant.user_id, remote.root.id)
                .await?;
        let dir = remote_path(&remote, &request.dir)?;
        let value = client
            .archive_zip(mount.grant_id, &dir, &request.paths, &request.name)
            .await
            .map_err(|error| error.into_app())?;
        return Ok(Json(value));
    }
    let user = state
        .db
        .find_user_by_id(auth.token.user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::Unauthorized)?;
    let root = state
        .db
        .find_root(grant.root_id, user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::GrantRevoked)?;
    let dir = request.dir.trim_matches(['/', '\\']).to_owned();
    // Validate the destination relative to the grant, not the peer's whole
    // user root: the grant may cover only a subtree.
    let _ = resolve_grant(&state, grant, &dir, true).await?;
    let grant_relative = std::path::Path::new(&grant.real_path)
        .strip_prefix(&root.real_path)
        .map_err(|_| AppError::GrantRevoked)?
        .to_string_lossy()
        .replace('\\', "/");
    let dir_relative = match (grant_relative.trim_matches('/'), dir.as_str()) {
        ("", "") => String::new(),
        ("", value) => value.to_owned(),
        (base, "") => base.to_owned(),
        (base, value) => format!("{base}/{value}"),
    };
    let requested_name = request.name.clone();
    let value = crate::files::create_archive(
        &state,
        &user,
        root.id,
        dir_relative,
        request.paths,
        request.name,
    )
    .await?;
    let job_id = value
        .get("job_id")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::internal(anyhow::anyhow!("archive job was not created")))?
        .to_owned();
    let deadline = Instant::now() + Duration::from_secs(900);
    loop {
        if Instant::now() > deadline {
            return Err(AppError::internal(anyhow::anyhow!(
                "remote archive timed out"
            )));
        }
        let Some(job) = state.jobs.get(&job_id).await.map_err(AppError::internal)? else {
            return Err(AppError::internal(anyhow::anyhow!(
                "archive job disappeared"
            )));
        };
        match job.status.as_str() {
            "completed" => {
                let result = job.result.unwrap_or_else(|| json!({}));
                let name = result
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&requested_name)
                    .to_owned();
                return Ok(Json(json!({
                    "status": "completed",
                    "name": name,
                    "result": result,
                })));
            }
            "failed" => {
                return Err(AppError::internal(anyhow::anyhow!(
                    job.error.unwrap_or_else(|| "archive failed".to_owned())
                )));
            }
            "cancelled" => return Err(AppError::Cancelled),
            _ => tokio::time::sleep(Duration::from_millis(300)).await,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct UnzipRequest {
    grant: i64,
    path: String,
    target: Option<String>,
}

pub async fn unzip(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<UnzipRequest>,
) -> Result<Json<Value>, AppError> {
    let auth = authenticate(&state, &headers).await?;
    if !state
        .public_rate
        .allow(&format!("federation:unzip:{}", auth.token.id), 10, 60)
    {
        return Err(AppError::TooManyRequests);
    }
    let grant = auth.grant(&state, request.grant).await?;
    if let Some(remote) = remote_grant(&state, grant, true).await? {
        let (client, mount) =
            crate::federation::mounts::client_for_write(&state, grant.user_id, remote.root.id)
                .await?;
        let path = remote_path(&remote, &request.path)?;
        let target = request
            .target
            .as_deref()
            .map(|target| remote_path(&remote, target))
            .transpose()?;
        let mut value = client
            .unzip(mount.grant_id, &path, target.as_deref())
            .await
            .map_err(|error| error.into_app())?;
        if let Some(target) = value.get("target").and_then(Value::as_str) {
            value["target"] = json!(strip_base(&remote.base, target));
        }
        return Ok(Json(value));
    }
    let archive = resolve_grant(&state, grant, &request.path, false).await?;
    if !archive.absolute.is_file() {
        return Err(AppError::NotFound);
    }
    let (target, existing) = if let Some(target) = request.target.clone() {
        let resolved = resolve_grant(&state, grant, &target, true).await?;
        if resolved.leaf_symlink {
            return Err(AppError::invalid_path("unzip target is a symbolic link"));
        }
        let exists = std::fs::symlink_metadata(&resolved.entry_path).is_ok();
        if exists && !resolved.entry_path.is_dir() {
            return Err(AppError::bad_request("target is a file, not a directory"));
        }
        (resolved.relative, exists)
    } else {
        let file_name = archive
            .absolute
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| AppError::invalid_path("invalid archive name"))?;
        let stem = file_name
            .strip_suffix(".zip")
            .or_else(|| file_name.strip_suffix(".ZIP"))
            .unwrap_or(file_name);
        let parent = archive
            .relative
            .rsplit_once('/')
            .map(|(parent, _)| parent.to_owned())
            .unwrap_or_default();
        let relative = if parent.is_empty() {
            stem.to_owned()
        } else {
            format!("{parent}/{stem}")
        };
        let resolved = resolve_grant(&state, grant, &relative, true).await?;
        if resolved.leaf_symlink {
            return Err(AppError::invalid_path("unzip target is a symbolic link"));
        }
        let exists = std::fs::symlink_metadata(&resolved.entry_path).is_ok();
        (resolved.relative, exists)
    };
    if existing {
        let archive_path = archive.absolute.clone();
        let target_path = resolve_grant(&state, grant, &target, true)
            .await?
            .entry_path;
        tokio::task::spawn_blocking(move || {
            crate::unzip::ensure_no_conflicts(&archive_path, &target_path)
        })
        .await
        .map_err(|error| {
            AppError::internal(anyhow::anyhow!("unzip preflight task failed: {error}"))
        })??;
    }
    let archive_path = archive.absolute.clone();
    let target_path = resolve_grant(&state, grant, &target, true)
        .await?
        .entry_path;
    let limits = crate::unzip::UnzipLimits::from_settings(&state.settings().settings.downloads);
    let result = tokio::task::spawn_blocking(move || {
        let cancel = tokio_util::sync::CancellationToken::new();
        let mut progress = |_: usize, _: usize, _: u64| {};
        crate::unzip::extract(&archive_path, &target_path, limits, &cancel, &mut progress)
    })
    .await
    .map_err(|error| AppError::internal(anyhow::anyhow!("unzip task failed: {error}")))??;
    Ok(Json(json!({
        "target": target,
        "entries": result.entries,
        "bytes": result.bytes,
    })))
}

fn validate_name(name: &str) -> Result<(), AppError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.chars().any(char::is_control)
    {
        return Err(AppError::bad_request("invalid name"));
    }
    Ok(())
}

fn encode_cursor(offset: usize) -> String {
    let raw = serde_json::to_vec(&json!({ "o": offset })).unwrap_or_default();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
}

fn decode_cursor(cursor: &str) -> Result<usize, AppError> {
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| AppError::bad_request("invalid cursor"))?;
    let value: Value =
        serde_json::from_slice(&raw).map_err(|_| AppError::bad_request("invalid cursor"))?;
    let offset = value
        .get("o")
        .and_then(Value::as_u64)
        .ok_or_else(|| AppError::bad_request("invalid cursor"))?;
    usize::try_from(offset).map_err(|_| AppError::bad_request("invalid cursor"))
}

fn encode_search_cursor(cursor: IndexCursor) -> String {
    let raw = serde_json::to_vec(&json!({
        "r": cursor.rank,
        "m": cursor.mtime,
        "i": cursor.id,
    }))
    .unwrap_or_default();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
}

fn decode_search_cursor(cursor: &str) -> Result<IndexCursor, AppError> {
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| AppError::bad_request("invalid cursor"))?;
    let value: Value =
        serde_json::from_slice(&raw).map_err(|_| AppError::bad_request("invalid cursor"))?;
    let rank = value
        .get("r")
        .and_then(Value::as_u64)
        .and_then(|value| u8::try_from(value).ok())
        .ok_or_else(|| AppError::bad_request("invalid cursor"))?;
    let mtime = value
        .get("m")
        .and_then(Value::as_i64)
        .ok_or_else(|| AppError::bad_request("invalid cursor"))?;
    let id = value
        .get("i")
        .and_then(Value::as_i64)
        .ok_or_else(|| AppError::bad_request("invalid cursor"))?;
    Ok(IndexCursor { rank, mtime, id })
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct CreateUploadRequest {
    grant: i64,
    dir: Option<String>,
    filename: String,
    total_size: i64,
    chunk_size: Option<i64>,
    /// Source file modified time as Unix seconds. Omitted keeps server time.
    mtime: Option<i64>,
    /// Expected ETag of the target file. The upload is rejected with 412 when
    /// the file no longer matches, closing the stat-then-write race.
    if_match: Option<String>,
    /// `*` refuses to overwrite an existing file.
    if_none_match: Option<String>,
    /// Stream the file in one long PATCH instead of numbered chunks.
    stream: Option<bool>,
}

async fn peer_upload(
    state: &Arc<AppState>,
    auth: &PeerAuth,
    id: &str,
) -> Result<crate::db::UploadSession, AppError> {
    let upload = state
        .db
        .find_upload(id, auth.token.user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    if upload.token_id != Some(auth.token.id) {
        return Err(AppError::NotFound);
    }
    let root = state
        .db
        .find_root(upload.root_id, auth.token.user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    let relative = if upload.dir_path.is_empty() {
        upload.filename.clone()
    } else {
        format!("{}/{}", upload.dir_path, upload.filename)
    };
    let absolute = std::path::Path::new(&root.real_path).join(&relative);
    let allowed = !root.read_only
        && auth.grants.iter().any(|grant| {
            grant.root_id == upload.root_id
                && grant.mode == "rw"
                && crate::platform::path_within(&absolute, std::path::Path::new(&grant.real_path))
        });
    if !allowed {
        return Err(AppError::NotFound);
    }
    Ok(upload)
}

async fn check_peer_upload_limits(
    state: &Arc<AppState>,
    user_id: i64,
    dir: &crate::pathresolver::ResolvedPath,
    filename: &str,
    total_size: i64,
) -> Result<(), AppError> {
    let user = state
        .db
        .find_user_by_id(user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::Unauthorized)?;
    crate::files::validate_upload_size(state, total_size)?;
    let concurrency = state
        .settings()
        .settings
        .uploads
        .concurrency_per_user
        .max(1);
    let active = state
        .db
        .count_active_uploads(user_id, unix_now())
        .await
        .map_err(AppError::internal)?;
    if active >= concurrency {
        return Err(AppError::TooManyRequests);
    }
    let target = dir.absolute.join(filename);
    if tokio::fs::symlink_metadata(&target).await.is_err() {
        crate::usage::ensure_entry_capacity(state, &user, 1).await?;
    }
    if let Some(quota_bytes) = user.quota_bytes
        && crate::platform::path_within(&dir.absolute, std::path::Path::new(&user.home_dir))
    {
        let used = crate::usage::cached_or_scan(state, &user).await?;
        if used.saturating_add(total_size.max(0) as u64) > quota_bytes.max(0) as u64 {
            return Err(AppError::QuotaExceeded);
        }
    }
    Ok(())
}

pub async fn create_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<CreateUploadRequest>,
) -> Result<Response, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let grant = auth.grant(&state, request.grant).await?.clone();
    validate_name(&request.filename)?;
    let token_id = auth.token.id;
    let idempotency_path = request.filename.clone();
    idempotent(
        &state,
        token_id,
        &headers,
        "uploads",
        Some(&idempotency_path),
        &request_hash(&request)?,
        || async {
            if request.total_size < 0 {
                return Err(AppError::bad_request("invalid upload size"));
            }
            let mtime = crate::files::validate_upload_mtime(request.mtime)?;
            let chunk_size = request.chunk_size.unwrap_or(4 * 1024 * 1024);
            if !(1..=64 * 1024 * 1024).contains(&chunk_size) {
                return Err(AppError::bad_request("invalid chunk size"));
            }
            let chunks = (request.total_size + chunk_size - 1) / chunk_size;
            if chunks > 100_000 {
                return Err(AppError::bad_request("too many upload chunks"));
            }
            let dir = request.dir.clone().unwrap_or_default();
            if request.stream.unwrap_or(false) {
                if let Some(remote) = remote_grant(&state, &grant, true).await? {
                    let remote_dir = remote_path(&remote, &dir)?;
                    let Json(value) = crate::federation::proxy::create_stream_upload(
                        &state,
                        grant.user_id,
                        Some(auth.token.id),
                        &remote.root,
                        &remote_dir,
                        &dir,
                        &request.filename,
                        request.total_size,
                        request.if_match.as_deref(),
                        request.if_none_match.as_deref(),
                        mtime,
                    )
                    .await?;
                    return Ok(Json(json!({
                        "id": value.get("upload_id").cloned().unwrap_or(Value::Null),
                        "streaming": true,
                        "offset": 0,
                        "total_size": request.total_size,
                    }))
                    .into_response());
                }
                if request.total_size < 0 {
                    return Err(AppError::bad_request("invalid upload size"));
                }
                let resolved = resolve_grant(&state, &grant, &dir, true).await?;
                if !resolved.absolute.is_dir() {
                    return Err(AppError::bad_request("upload target is not a directory"));
                }
                let root = state
                    .db
                    .find_root(grant.root_id, grant.user_id)
                    .await
                    .map_err(AppError::internal)?
                    .ok_or(AppError::GrantRevoked)?;
                check_peer_upload_limits(
                    &state,
                    grant.user_id,
                    &resolved,
                    &request.filename,
                    request.total_size,
                )
                .await?;
                let dir_relative = resolved
                    .absolute
                    .strip_prefix(std::path::Path::new(&root.real_path))
                    .map(|path| path.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                let upload_id = format!("up_{}", auth::random_token(16));
                let temp = fsops::create_upload_temp(&resolved.absolute, &upload_id)?;
                let now = unix_now();
                let ttl = state.settings().settings.uploads.session_ttl_hours as i64;
                let upload = crate::db::UploadSession {
                    id: upload_id.clone(),
                    user_id: grant.user_id,
                    root_id: grant.root_id,
                    dir_path: dir_relative,
                    filename: request.filename.clone(),
                    total_size: request.total_size,
                    chunk_size: 0,
                    received: 0,
                    chunk_bitmap: Vec::new(),
                    temp_path: temp.to_string_lossy().to_string(),
                    sha256: None,
                    verify: "auto".to_owned(),
                    hash_status: None,
                    hash_error: None,
                    verified_at: None,
                    expires_at: now + ttl.saturating_mul(3600),
                    created_at: now,
                    updated_at: now,
                    remote_upload_id: None,
                    if_match: request.if_match.clone(),
                    if_none_match: request.if_none_match.clone(),
                    token_id: Some(token_id),
                    mtime,
                };
                state
                    .db
                    .insert_upload(&upload)
                    .await
                    .map_err(AppError::internal)?;
                return Ok(Json(json!({
                    "id": upload_id,
                    "streaming": true,
                    "offset": 0,
                    "total_size": request.total_size,
                }))
                .into_response());
            }
            if let Some(remote) = remote_grant(&state, &grant, true).await? {
                let remote_dir = remote_path(&remote, &dir)?;
                let Json(value) = crate::federation::proxy::create_upload(
                    &state,
                    grant.user_id,
                    Some(auth.token.id),
                    &remote.root,
                    &remote_dir,
                    &dir,
                    &request.filename,
                    request.total_size,
                    chunk_size,
                    request.if_match.as_deref(),
                    request.if_none_match.as_deref(),
                    mtime,
                )
                .await?;
                return Ok(Json(json!({
                    "id": value.get("upload_id").cloned().unwrap_or(Value::Null),
                    "chunk_size": value.get("chunk_size").cloned().unwrap_or(json!(chunk_size)),
                    "total_size": request.total_size,
                }))
                .into_response());
            }
            let resolved = resolve_grant(&state, &grant, &dir, true).await?;
            if !resolved.absolute.is_dir() {
                return Err(AppError::bad_request("upload target is not a directory"));
            }
            let root = state
                .db
                .find_root(grant.root_id, grant.user_id)
                .await
                .map_err(AppError::internal)?
                .ok_or(AppError::GrantRevoked)?;
            check_peer_upload_limits(
                &state,
                grant.user_id,
                &resolved,
                &request.filename,
                request.total_size,
            )
            .await?;
            let dir_relative = resolved
                .absolute
                .strip_prefix(std::path::Path::new(&root.real_path))
                .map(|path| path.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let upload_id = format!("up_{}", auth::random_token(16));
            let temp = fsops::create_upload_temp(&resolved.absolute, &upload_id)?;
            let now = unix_now();
            let ttl = state.settings().settings.uploads.session_ttl_hours as i64;
            let upload = crate::db::UploadSession {
                id: upload_id.clone(),
                user_id: grant.user_id,
                root_id: grant.root_id,
                dir_path: dir_relative,
                filename: request.filename.clone(),
                total_size: request.total_size,
                chunk_size,
                received: 0,
                chunk_bitmap: vec![0; ((chunks + 7) / 8) as usize],
                temp_path: temp.to_string_lossy().to_string(),
                sha256: None,
                verify: "auto".to_owned(),
                hash_status: None,
                hash_error: None,
                verified_at: None,
                expires_at: now + ttl.saturating_mul(3600),
                created_at: now,
                updated_at: now,
                remote_upload_id: None,
                if_match: request.if_match.clone(),
                if_none_match: request.if_none_match.clone(),
                token_id: Some(token_id),
                mtime,
            };
            state
                .db
                .insert_upload(&upload)
                .await
                .map_err(AppError::internal)?;
            Ok(Json(json!({
                "id": upload_id,
                "chunk_size": chunk_size,
                "total_size": request.total_size,
            }))
            .into_response())
        },
    )
    .await
}

pub async fn upload_chunk(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath((id, index)): AxumPath<(String, u32)>,
    body: Bytes,
) -> Result<Response, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let _ = idempotency_key(&headers)?;
    let upload_lock = state.upload_lock(&format!("peer:{}", id));
    let _upload_guard = upload_lock.lock().await;
    let upload = peer_upload(&state, &auth, &id).await?;
    if upload.chunk_size == 0 {
        return Err(AppError::bad_request("streaming uploads use PATCH"));
    }
    let index = index as i64;
    let chunks = (upload.total_size + upload.chunk_size - 1) / upload.chunk_size;
    if index < 0 || index >= chunks {
        return Err(AppError::bad_request("chunk index out of range"));
    }
    let expected = if index == chunks - 1 {
        upload.total_size - index * upload.chunk_size
    } else {
        upload.chunk_size
    };
    if body.len() as i64 != expected {
        return Err(AppError::bad_request("unexpected chunk size"));
    }
    let byte_index = (index / 8) as usize;
    let bit = 1_u8 << (index % 8);
    if upload
        .chunk_bitmap
        .get(byte_index)
        .is_some_and(|value| value & bit != 0)
    {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    if upload.remote_upload_id.is_some() {
        let _ = crate::federation::proxy::upload_chunk(
            &state,
            upload.user_id,
            &upload,
            index as u32,
            &body,
        )
        .await?;
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let temp = std::path::PathBuf::from(&upload.temp_path);
    let data = body.to_vec();
    let offset = (index * upload.chunk_size) as u64;
    tokio::task::spawn_blocking(move || fsops::write_upload_chunk(&temp, offset, &data))
        .await
        .map_err(|error| AppError::internal(anyhow::Error::from(error)))??;
    state
        .db
        .mark_upload_chunk(&upload.id, upload.user_id, index)
        .await
        .map_err(AppError::internal)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub async fn upload_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let _ = idempotency_key(&headers)?;
    let upload = peer_upload(&state, &auth, &id).await?;
    if upload.chunk_size == 0 {
        let temp = std::path::PathBuf::from(&upload.temp_path);
        let received = tokio::fs::metadata(&temp)
            .await
            .map(|metadata| metadata.len() as i64)
            .unwrap_or(0);
        return Ok(Json(json!({
            "received": received,
            "total_chunks": 0,
            "received_bytes": received,
            "received_chunks": [],
            "expires_at": upload.expires_at,
            "streaming": true,
        })));
    }
    let chunks = (upload.total_size + upload.chunk_size - 1) / upload.chunk_size;
    let received_chunks: Vec<u32> = (0..chunks)
        .filter(|chunk| {
            upload
                .chunk_bitmap
                .get((chunk / 8) as usize)
                .is_some_and(|value| value & (1_u8 << (chunk % 8)) != 0)
        })
        .map(|chunk| chunk as u32)
        .collect();
    Ok(Json(json!({
        "received": upload.received,
        "total_chunks": chunks,
        "received_bytes": upload.received,
        "received_chunks": received_chunks,
        "expires_at": upload.expires_at,
    })))
}

fn upload_offset_header(value: &str) -> Result<i64, AppError> {
    value
        .parse::<i64>()
        .ok()
        .filter(|offset| *offset >= 0)
        .ok_or_else(|| AppError::bad_request("invalid Upload-Offset"))
}

pub async fn head_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let upload = peer_upload(&state, &auth, &id).await?;
    if upload.chunk_size != 0 {
        return Err(AppError::bad_request("not a streaming upload"));
    }
    if upload.remote_upload_id.is_some() {
        let (offset, length) =
            crate::federation::proxy::head_stream_upload(&state, upload.user_id, &upload).await?;
        let mut response = StatusCode::OK.into_response();
        for (name, value) in [
            ("upload-offset", offset.to_string()),
            ("upload-length", length.to_string()),
        ] {
            response.headers_mut().insert(
                header::HeaderName::from_static(name),
                header::HeaderValue::from_str(&value)
                    .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?,
            );
        }
        return Ok(response);
    }
    let temp = std::path::PathBuf::from(&upload.temp_path);
    let offset = tokio::fs::metadata(&temp)
        .await
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    let mut response = StatusCode::OK.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::HeaderName::from_static("upload-offset"),
        header::HeaderValue::from_str(&offset.to_string())
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?,
    );
    headers.insert(
        header::HeaderName::from_static("upload-length"),
        header::HeaderValue::from_str(&upload.total_size.to_string())
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?,
    );
    Ok(response)
}

struct PatchLockGuard {
    state: Arc<AppState>,
    id: String,
}

impl Drop for PatchLockGuard {
    fn drop(&mut self) {
        self.state.upload_patch_locks.lock().remove(&self.id);
    }
}

pub async fn patch_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    body: Body,
) -> Result<Response, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let upload = peer_upload(&state, &auth, &id).await?;
    if upload.chunk_size != 0 {
        return Err(AppError::bad_request("not a streaming upload"));
    }
    let acquired = state.upload_patch_locks.lock().insert(id.clone());
    if !acquired {
        return Err(AppError::Conflict(
            "another patch is already in progress".to_owned(),
        ));
    }
    let _patch_guard = PatchLockGuard {
        state: Arc::clone(&state),
        id: id.clone(),
    };
    let offset = headers
        .get("upload-offset")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| AppError::bad_request("Upload-Offset is required"))
        .and_then(upload_offset_header)?;
    if offset > upload.total_size {
        return Err(AppError::bad_request("offset exceeds total size"));
    }
    if upload.remote_upload_id.is_some() {
        let written = crate::federation::proxy::patch_stream_upload(
            &state,
            upload.user_id,
            &upload,
            offset as u64,
            body,
        )
        .await?;
        let mut response = StatusCode::NO_CONTENT.into_response();
        response.headers_mut().insert(
            header::HeaderName::from_static("upload-offset"),
            header::HeaderValue::from_str(&written.to_string())
                .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?,
        );
        return Ok(response);
    }
    let temp = std::path::PathBuf::from(&upload.temp_path);
    let current = tokio::fs::metadata(&temp)
        .await
        .map(|metadata| metadata.len() as i64)
        .unwrap_or(0);
    if offset != current {
        return Err(AppError::Conflict(format!(
            "offset mismatch: current {current}"
        )));
    }
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(&temp)
        .await
        .map_err(fsops::io_error)?;
    file.seek(std::io::SeekFrom::Start(offset as u64))
        .await
        .map_err(fsops::io_error)?;
    let mut written = offset;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| AppError::bad_request(error.to_string()))?;
        if written + chunk.len() as i64 > upload.total_size {
            return Err(AppError::bad_request("upload exceeds total size"));
        }
        file.write_all(&chunk).await.map_err(fsops::io_error)?;
        written += chunk.len() as i64;
    }
    file.flush().await.map_err(fsops::io_error)?;
    let _ = state
        .db
        .set_upload_received(&upload.id, upload.user_id, written)
        .await;
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().insert(
        header::HeaderName::from_static("upload-offset"),
        header::HeaderValue::from_str(&written.to_string())
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?,
    );
    Ok(response)
}

pub async fn complete_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let upload = peer_upload(&state, &auth, &id).await?;
    if upload.remote_upload_id.is_some() {
        let Json(mut value) =
            crate::federation::proxy::complete_upload(&state, upload.user_id, &upload).await?;
        let relative = if upload.dir_path.is_empty() {
            upload.filename.clone()
        } else {
            format!("{}/{}", upload.dir_path, upload.filename)
        };
        value["path"] = json!(relative);
        return Ok(Json(value));
    }
    if upload.chunk_size == 0 {
        let temp = std::path::PathBuf::from(&upload.temp_path);
        let length = tokio::fs::metadata(&temp)
            .await
            .map_err(fsops::io_error)?
            .len() as i64;
        if length != upload.total_size {
            return Err(AppError::bad_request("upload is incomplete"));
        }
    } else {
        let chunks = (upload.total_size + upload.chunk_size - 1) / upload.chunk_size;
        let received = (0..chunks)
            .filter(|chunk| {
                upload
                    .chunk_bitmap
                    .get((chunk / 8) as usize)
                    .is_some_and(|value| value & (1_u8 << (chunk % 8)) != 0)
            })
            .count() as i64;
        if received != chunks {
            return Err(AppError::bad_request("upload is incomplete"));
        }
    }
    let root = state
        .db
        .find_root(upload.root_id, upload.user_id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    let mut relative = if upload.dir_path.is_empty() {
        upload.filename.clone()
    } else {
        format!("{}/{}", upload.dir_path, upload.filename)
    };
    let mut target = std::path::Path::new(&root.real_path).join(&relative);
    let exists = target.exists();
    if exists && target.is_dir() {
        return Err(AppError::Conflict(
            "target already exists and is a directory".to_owned(),
        ));
    }
    if let Some(expected) = upload.if_match.as_deref() {
        let current = if exists {
            tokio::task::spawn_blocking({
                let target = target.clone();
                move || fsops::file_info(&target)
            })
            .await
            .map_err(|error| AppError::internal(anyhow::Error::from(error)))?
            .map(|info| info.etag)
            .ok()
        } else {
            None
        };
        if current.as_deref() != Some(expected) {
            return Err(AppError::PreconditionFailed);
        }
    }
    if upload.if_none_match.as_deref() == Some("*") && exists {
        return Err(AppError::PreconditionFailed);
    }
    if exists {
        let preferences = state
            .db
            .get_user_preferences(upload.user_id)
            .await
            .map_err(AppError::internal)?;
        match preferences.upload_conflict.as_str() {
            "skip" => {
                return Err(AppError::Conflict("target already exists".to_owned()));
            }
            "overwrite" => {
                tokio::fs::remove_file(&target)
                    .await
                    .map_err(fsops::io_error)?;
            }
            _ => {
                target = fsops::unique_target(&target);
                if let Some(name) = target.file_name().and_then(|name| name.to_str()) {
                    relative = if upload.dir_path.is_empty() {
                        name.to_owned()
                    } else {
                        format!("{}/{}", upload.dir_path, name)
                    };
                }
            }
        }
    }
    let temp = std::path::PathBuf::from(&upload.temp_path);
    let finalize_target = target.clone();
    tokio::task::spawn_blocking(move || {
        fsops::finalize_upload(&temp, &finalize_target, upload.mtime)
    })
    .await
    .map_err(|error| AppError::internal(anyhow::Error::from(error)))??;
    let info = tokio::task::spawn_blocking(move || fsops::file_info(&target))
        .await
        .map_err(|error| AppError::internal(anyhow::Error::from(error)))??;
    state
        .db
        .delete_upload(&upload.id, upload.user_id)
        .await
        .map_err(AppError::internal)?;
    Ok(Json(json!({
        "path": relative,
        "etag": info.etag,
        "size": info.size,
    })))
}

pub async fn cancel_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, AppError> {
    let auth = authenticate(&state, &headers).await?;
    let upload = peer_upload(&state, &auth, &id).await?;
    if upload.remote_upload_id.is_some() {
        crate::federation::proxy::cancel_upload(&state, upload.user_id, &upload).await?;
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    fsops::delete_temp(std::path::Path::new(&upload.temp_path));
    state
        .db
        .delete_upload(&upload.id, upload.user_id)
        .await
        .map_err(AppError::internal)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct TransferRequest {
    grant: i64,
    paths: Vec<String>,
    dest: String,
    overwrite: Option<bool>,
    #[serde(default = "default_true")]
    preserve_mtime: bool,
}

fn default_true() -> bool {
    true
}

pub async fn copy(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<TransferRequest>,
) -> Result<Response, AppError> {
    let token_id = authenticate(&state, &headers).await?.token.id;
    let idempotency_path = request.dest.clone();
    let transfer_state = Arc::clone(&state);
    let transfer_headers = headers.clone();
    idempotent(
        &state,
        token_id,
        &headers,
        "copy",
        Some(&idempotency_path),
        &request_hash(&request)?,
        move || {
            let state = Arc::clone(&transfer_state);
            let headers = transfer_headers.clone();
            async move { transfer(&state, &headers, request, false).await }
        },
    )
    .await
}

pub async fn move_items(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<TransferRequest>,
) -> Result<Response, AppError> {
    let token_id = authenticate(&state, &headers).await?.token.id;
    let idempotency_path = request.dest.clone();
    let transfer_state = Arc::clone(&state);
    let transfer_headers = headers.clone();
    idempotent(
        &state,
        token_id,
        &headers,
        "move",
        Some(&idempotency_path),
        &request_hash(&request)?,
        move || {
            let state = Arc::clone(&transfer_state);
            let headers = transfer_headers.clone();
            async move { transfer(&state, &headers, request, true).await }
        },
    )
    .await
}

async fn transfer(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    request: TransferRequest,
    move_items: bool,
) -> Result<Response, AppError> {
    if request.paths.is_empty() || request.paths.len() > 1000 {
        return Err(AppError::bad_request("paths must contain 1-1000 items"));
    }
    let auth = authenticate(state, headers).await?;
    let grant = auth.grant(state, request.grant).await?;
    if let Some(remote) = remote_grant(state, grant, true).await? {
        let mut mapped = Vec::with_capacity(request.paths.len());
        for path in &request.paths {
            mapped.push(remote_path(&remote, path)?);
        }
        let dest = remote_path(&remote, &request.dest)?;
        let overwrite = request.overwrite.unwrap_or(false);
        let value = if move_items {
            crate::federation::proxy::move_items(
                state,
                grant.user_id,
                &remote.root,
                &mapped,
                &dest,
                overwrite,
                request.preserve_mtime,
            )
            .await?
        } else {
            crate::federation::proxy::copy(
                state,
                grant.user_id,
                &remote.root,
                &mapped,
                &dest,
                overwrite,
                request.preserve_mtime,
            )
            .await?
        };
        let Json(mut value) = value;
        for key in ["done", "failed"] {
            if let Some(items) = value.get_mut(key).and_then(Value::as_array_mut) {
                for item in items {
                    if let Some(path) = item.get("path").and_then(Value::as_str) {
                        item["path"] = json!(strip_base(&remote.base, path));
                    }
                }
            }
        }
        return Ok(Json(value).into_response());
    }
    let dest = resolve_grant(state, grant, &request.dest, true).await?;
    if !dest.absolute.is_dir() {
        return Err(AppError::bad_request("destination is not a directory"));
    }
    let overwrite = request.overwrite.unwrap_or(false);
    let mut done = Vec::new();
    let mut failed = Vec::new();
    for path in request.paths {
        let source = match resolve_grant(state, grant, &path, move_items).await {
            Ok(source) => source,
            Err(error) => {
                failed.push(json!({
                    "path": path,
                    "code": error.code(),
                    "message": error.to_string(),
                }));
                continue;
            }
        };
        let Some(name) = source.entry_path.file_name().map(|name| name.to_owned()) else {
            failed.push(json!({
                "path": path,
                "code": "BAD_REQUEST",
                "message": "source has no file name",
            }));
            continue;
        };
        let target = dest.absolute.join(&name);
        if target == source.entry_path {
            done.push(json!({ "path": path, "skipped": true }));
            continue;
        }
        if std::fs::symlink_metadata(&target).is_ok() {
            if !overwrite {
                failed.push(json!({
                    "path": path,
                    "code": "CONFLICT",
                    "message": "target already exists",
                }));
                continue;
            }
            let relative = target.to_string_lossy().to_string();
            if let Err(error) = fsops::remove_path(&target, &relative) {
                failed.push(json!({
                    "path": path,
                    "code": error.code(),
                    "message": error.to_string(),
                }));
                continue;
            }
        }
        let source_path = source.entry_path.clone();
        let target_path = target.clone();
        let preserve_mtime = request.preserve_mtime;
        let result = tokio::task::spawn_blocking(move || {
            if move_items {
                fsops::move_path(&source_path, &target_path)
            } else {
                fsops::copy_path_with_options(&source_path, &target_path, preserve_mtime)
            }
        })
        .await
        .map_err(|error| AppError::internal(anyhow::Error::from(error)))?;
        match result {
            Ok(()) => done.push(json!({ "path": path })),
            Err(error) => failed.push(json!({
                "path": path,
                "code": error.code(),
                "message": error.to_string(),
            })),
        }
    }
    if failed.is_empty() {
        Ok(Json(json!({ "done": done, "failed": [] })).into_response())
    } else if done.is_empty() {
        Err(AppError::Conflict("transfer failed".to_owned()))
    } else {
        Ok((
            StatusCode::MULTI_STATUS,
            Json(json!({ "done": done, "failed": failed })),
        )
            .into_response())
    }
}

#[cfg(test)]
mod probe_tests {
    use std::collections::VecDeque;

    use super::*;
    use crate::federation::data::{DataLink, LinkMessage};

    struct FakeLink {
        incoming: VecDeque<LinkMessage>,
        sent: Vec<String>,
    }

    #[async_trait::async_trait]
    impl DataLink for FakeLink {
        async fn send_text(&mut self, text: String) -> Result<(), AppError> {
            self.sent.push(text);
            Ok(())
        }

        async fn send_binary(&mut self, _data: Bytes) -> Result<(), AppError> {
            Ok(())
        }

        async fn recv(&mut self) -> LinkMessage {
            self.incoming.pop_front().unwrap_or(LinkMessage::Closed)
        }
    }

    #[tokio::test]
    async fn upload_probe_reports_receiver_side_rates() {
        let warmup = 64 * 1024;
        let window = 64 * 1024;
        let mut incoming = VecDeque::new();
        incoming.push_back(LinkMessage::Binary(Bytes::from(vec![0_u8; warmup])));
        incoming.push_back(LinkMessage::Binary(Bytes::from(vec![0_u8; window])));
        incoming.push_back(LinkMessage::Binary(Bytes::from(vec![0_u8; window])));
        let mut link = FakeLink {
            incoming,
            sent: Vec::new(),
        };

        data_probe_upload(
            &mut link,
            (warmup + window * 2) as u64,
            warmup as u64,
            window as u64,
            true,
        )
        .await
        .expect("probe should finish");

        let result = link
            .sent
            .iter()
            .find(|text| text.contains("probe_result"))
            .expect("probe_result frame");
        let value: Value = serde_json::from_str(result).expect("valid result");
        let rates = value
            .get("rates")
            .and_then(Value::as_array)
            .expect("two rates");
        assert_eq!(rates.len(), 2);
        assert!(
            rates
                .iter()
                .all(|rate| rate.as_f64().is_some_and(|rate| rate > 0.0))
        );
    }
}
