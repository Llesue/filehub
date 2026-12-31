//! Browser-to-instance WebRTC transfers.
//!
//! The browser authenticates the signaling socket with its normal session
//! cookie, proves CSRF in the first message, then negotiates a data channel.
//! Only local roots are served here: remote roots keep the existing HTTP path
//! so one instance's federation proxy does not become a second relay layer.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::extract::ws::{WebSocket, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::Response;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::auth;
use crate::error::AppError;
use crate::federation::data::{DataLink, LinkMessage, ServerWsLink};
use crate::federation::webrtc::{RtcLink, RtcPeer};
use crate::state::AppState;

const INIT_TIMEOUT: Duration = Duration::from_secs(15);
const STREAM_CHUNK: usize = 64 * 1024;
const UPLOAD_CHUNK: i64 = 64 * 1024 * 1024;

pub async fn websocket(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<Response, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    Ok(upgrade.on_upgrade(move |socket| session(state, current, headers, socket)))
}

pub(crate) async fn send(link: &mut dyn DataLink, value: Value) -> bool {
    link.send_text(value.to_string()).await.is_ok()
}

pub(crate) async fn recv_json(link: &mut dyn DataLink, timeout: Duration) -> Option<Value> {
    loop {
        match tokio::time::timeout(timeout, link.recv()).await {
            Ok(LinkMessage::Text(text)) => {
                return serde_json::from_str::<Value>(&text).ok();
            }
            Ok(LinkMessage::Binary(_)) => continue,
            Ok(LinkMessage::Closed) | Err(_) => return None,
        }
    }
}

pub(crate) async fn fail(link: &mut dyn DataLink, error: &AppError) {
    let _ = send(
        link,
        json!({
            "type": "error",
            "code": error.code(),
            "message": error.to_string(),
        }),
    )
    .await;
}

pub(crate) async fn negotiate(
    signal: &mut dyn DataLink,
    stun: &[String],
) -> Option<(RtcPeer, RtcLink)> {
    let offer = recv_json(signal, INIT_TIMEOUT).await?;
    if offer.get("type").and_then(Value::as_str) != Some("offer") {
        fail(signal, &AppError::bad_request("expected webrtc offer")).await;
        return None;
    }
    let sdp = offer.get("sdp").cloned().unwrap_or(Value::Null);
    let mut peer = match RtcPeer::new(stun, None, false).await {
        Ok(peer) => peer,
        Err(error) => {
            fail(signal, &error).await;
            return None;
        }
    };
    let answer = match peer.accept_offer(&sdp).await {
        Ok(answer) => answer,
        Err(error) => {
            fail(signal, &error).await;
            return None;
        }
    };
    if !send(signal, json!({ "type": "answer", "sdp": answer })).await {
        return None;
    }
    let data = match peer.next_channel().await {
        Ok(mut link) => {
            if link.wait_open().await.is_err() {
                return None;
            }
            link
        }
        Err(_) => return None,
    };
    Some((peer, data))
}

async fn session(
    state: Arc<AppState>,
    current: auth::CurrentUser,
    headers: HeaderMap,
    socket: WebSocket,
) {
    let mut signal = ServerWsLink::new(socket);
    let Some(init) = recv_json(&mut signal, INIT_TIMEOUT).await else {
        return;
    };
    if init.get("type").and_then(Value::as_str) != Some("init") {
        let _ = fail(&mut signal, &AppError::bad_request("expected init")).await;
        return;
    }
    let expected = current.csrf_token.as_deref().unwrap_or_default();
    let csrf = init.get("csrf").and_then(Value::as_str).unwrap_or_default();
    if expected.is_empty() || !auth::constant_time_eq(expected, csrf) {
        let _ = fail(&mut signal, &AppError::Forbidden).await;
        return;
    }
    let Some(root_id) = init.get("root").and_then(Value::as_i64) else {
        let _ = fail(&mut signal, &AppError::bad_request("missing root")).await;
        return;
    };
    let path = init
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let root = match state.db.find_root(root_id, current.user.id).await {
        Ok(Some(root)) => root,
        Ok(None) => {
            let _ = fail(&mut signal, &AppError::NotFound).await;
            return;
        }
        Err(error) => {
            let _ = fail(&mut signal, &AppError::internal(error)).await;
            return;
        }
    };
    if root.is_remote() {
        let _ = fail(&mut signal, &AppError::RemoteUnsupported).await;
        return;
    }
    let mode = init
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("download");
    let mut stun = state.settings().settings.federation.stun_servers.clone();
    if !stun.is_empty() {
        stun = crate::stun::select_first_cached(&stun, crate::stun::PROBE_TIMEOUT)
            .await
            .map(|server| vec![server])
            .unwrap_or_default();
    }

    if mode == "upload" {
        let filename = init
            .get("filename")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let size = init.get("size").and_then(Value::as_i64).unwrap_or(-1);
        let mtime = init.get("mtime").and_then(Value::as_i64);
        let resume_id = init
            .get("upload_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if filename.is_empty() || size < 0 {
            let _ = fail(&mut signal, &AppError::bad_request("invalid upload")).await;
            return;
        }
        if root.read_only {
            let _ = fail(&mut signal, &AppError::Forbidden).await;
            return;
        }
        if !send(
            &mut signal,
            json!({ "type": "ready", "mode": "upload", "size": size, "stun": stun }),
        )
        .await
        {
            return;
        }
        let Some((peer, mut data)) = negotiate(&mut signal, &stun).await else {
            return;
        };
        let result = browser_upload(
            &state,
            &current,
            &headers,
            &mut data,
            root.id,
            &path,
            &filename,
            size,
            mtime,
            resume_id.as_deref(),
        )
        .await;
        if let Err(error) = result {
            fail(&mut data, &error).await;
        }
        peer.close().await;
        return;
    }

    let resolved = match crate::authz::resolve(&state, current.user.id, root.id, &path, false).await
    {
        Ok(resolved) => resolved,
        Err(error) => {
            let _ = fail(&mut signal, &error).await;
            return;
        }
    };
    let metadata = match tokio::fs::metadata(&resolved.absolute).await {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => {
            let _ = fail(&mut signal, &AppError::bad_request("not a file")).await;
            return;
        }
        Err(error) => {
            let _ = fail(&mut signal, &crate::fsops::io_error(error)).await;
            return;
        }
    };
    let size = metadata.len();
    if !send(
        &mut signal,
        json!({ "type": "ready", "mode": "download", "size": size, "stun": stun }),
    )
    .await
    {
        return;
    }
    let Some((peer, mut data)) = negotiate(&mut signal, &stun).await else {
        return;
    };
    tracing::info!(
        user = current.user.id,
        root = root.id,
        path = %path,
        "browser webrtc download granted"
    );
    let _ = browser_download(
        &mut data,
        std::path::Path::new(&resolved.root.real_path),
        &resolved.absolute,
        size,
    )
    .await;
    peer.close().await;
}

pub(crate) async fn browser_download(
    data: &mut RtcLink,
    root: &std::path::Path,
    absolute: &std::path::Path,
    size: u64,
) -> Result<(), AppError> {
    let Some(read) = recv_json(data, INIT_TIMEOUT).await else {
        return Ok(());
    };
    if read.get("type").and_then(Value::as_str) != Some("read") {
        return Err(AppError::bad_request("expected read"));
    }
    let offset = read.get("offset").and_then(Value::as_u64).unwrap_or(0);
    if offset > size {
        return Err(AppError::bad_request("offset exceeds file size"));
    }
    let remaining = size.saturating_sub(offset);
    if !send(data, json!({ "type": "open", "size": remaining })).await {
        return Ok(());
    }
    let open_root = root.to_path_buf();
    let open_path = absolute.to_path_buf();
    let file = tokio::task::spawn_blocking(move || {
        crate::fsops::open_read_file(Some(&open_root), &open_path)
    })
    .await
    .map_err(|error| AppError::internal(anyhow::anyhow!("open task failed: {error}")))??;
    let mut file = tokio::fs::File::from_std(file);
    if offset > 0 {
        file.seek(std::io::SeekFrom::Start(offset))
            .await
            .map_err(crate::fsops::io_error)?;
    }
    let mut buffer = vec![0_u8; STREAM_CHUNK];
    let mut sent = 0_u64;
    loop {
        let read = file
            .read(&mut buffer)
            .await
            .map_err(crate::fsops::io_error)?;
        if read == 0 {
            break;
        }
        if data
            .send_binary(axum::body::Bytes::copy_from_slice(&buffer[..read]))
            .await
            .is_err()
        {
            tracing::warn!(sent, size, "browser webrtc send failed");
            return Ok(());
        }
        sent = sent.saturating_add(read as u64);
    }
    tracing::info!(sent, size, "browser webrtc stream finished");
    let _ = data.send_text("{\"type\":\"end\"}".to_owned()).await;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn browser_upload(
    state: &Arc<AppState>,
    current: &auth::CurrentUser,
    headers: &HeaderMap,
    data: &mut RtcLink,
    root_id: i64,
    dir: &str,
    filename: &str,
    size: i64,
    mtime: Option<i64>,
    resume_id: Option<&str>,
) -> Result<(), AppError> {
    let mut chunk_size = if size <= UPLOAD_CHUNK {
        size.max(1)
    } else {
        UPLOAD_CHUNK
    };
    let (upload_id, start_offset) = if let Some(resume_id) = resume_id {
        let upload = state
            .db
            .find_upload(resume_id, current.user.id)
            .await
            .map_err(AppError::internal)?
            .ok_or(AppError::NotFound)?;
        if upload.dir_path != dir
            || upload.filename != filename
            || upload.total_size != size
            || upload.remote_upload_id.is_some()
            || upload.expires_at <= crate::db::unix_now()
        {
            return Err(AppError::NotFound);
        }
        let temp = PathBuf::from(&upload.temp_path);
        let current_len = tokio::fs::metadata(&temp)
            .await
            .map(|metadata| metadata.len() as i64)
            .unwrap_or(-1);
        if current_len < 0 || current_len > size {
            return Err(AppError::NotFound);
        }
        chunk_size = upload.chunk_size.max(1);
        (resume_id.to_owned(), current_len)
    } else {
        let request = crate::files::CreateUploadRequest {
            root: root_id,
            path: Some(dir.to_owned()),
            filename: filename.to_owned(),
            total_size: size,
            chunk_size: Some(chunk_size),
            mtime,
            sha256: None,
            verify: None,
        };
        let Json(created) = crate::files::create_upload(
            State(Arc::clone(state)),
            headers.clone(),
            axum::Json(request),
        )
        .await?;
        let upload_id = created
            .get("upload_id")
            .and_then(Value::as_str)
            .ok_or_else(|| AppError::internal(anyhow::anyhow!("upload id missing")))?
            .to_owned();
        if let Some(chunk) = created.get("chunk_size").and_then(Value::as_i64) {
            chunk_size = chunk.max(1);
        }
        (upload_id, 0_i64)
    };
    let upload = state
        .db
        .find_upload(&upload_id, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    let temp = PathBuf::from(&upload.temp_path);
    tracing::info!(
        user = current.user.id,
        root = root_id,
        dir = %dir,
        filename = %filename,
        size,
        offset = start_offset,
        "browser webrtc upload started"
    );
    if !send(
        data,
        json!({
            "type": "ready_upload",
            "upload_id": upload_id,
            "offset": start_offset,
            "chunk_size": chunk_size,
            "size": size,
        }),
    )
    .await
    {
        return Ok(());
    }
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .truncate(start_offset == 0)
        .open(&temp)
        .await
        .map_err(crate::fsops::io_error)?;
    if start_offset > 0 {
        file.seek(std::io::SeekFrom::Start(start_offset as u64))
            .await
            .map_err(crate::fsops::io_error)?;
    }
    let mut written = start_offset;
    loop {
        match data.recv().await {
            LinkMessage::Binary(chunk) => {
                written = written.saturating_add(chunk.len() as i64);
                if written > size {
                    cleanup_upload(state, &upload_id, current.user.id).await;
                    return Err(AppError::bad_request("upload exceeds declared size"));
                }
                file.write_all(&chunk)
                    .await
                    .map_err(crate::fsops::io_error)?;
            }
            LinkMessage::Text(text) => {
                let value = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
                if value.get("type").and_then(Value::as_str) == Some("end") {
                    break;
                }
                if value.get("type").and_then(Value::as_str) == Some("cancel") {
                    cleanup_upload(state, &upload_id, current.user.id).await;
                    return Ok(());
                }
            }
            LinkMessage::Closed => {
                // Keep the partial session for a later resume. The upload TTL
                // owns cleanup.
                tracing::info!(
                    user = current.user.id,
                    filename = %filename,
                    offset = written,
                    "browser webrtc upload paused for resume"
                );
                return Ok(());
            }
        }
    }
    file.flush().await.map_err(crate::fsops::io_error)?;
    file.sync_all().await.map_err(crate::fsops::io_error)?;
    drop(file);
    if written != size {
        cleanup_upload(state, &upload_id, current.user.id).await;
        return Err(AppError::bad_request("upload incomplete"));
    }
    let chunks = (size + chunk_size - 1) / chunk_size;
    for index in 0..chunks {
        state
            .db
            .mark_upload_chunk(&upload_id, current.user.id, index)
            .await
            .map_err(AppError::internal)?;
    }
    let Json(value) = crate::files::complete_upload(
        State(Arc::clone(state)),
        headers.clone(),
        axum::extract::Path(upload_id.clone()),
    )
    .await?;
    tracing::info!(
        user = current.user.id,
        filename = %filename,
        size,
        "browser webrtc upload finished"
    );
    let path = value.get("path").cloned().unwrap_or(Value::Null);
    let _ = send(
        data,
        json!({ "type": "complete", "path": path, "size": size }),
    )
    .await;
    Ok(())
}

async fn cleanup_upload(state: &Arc<AppState>, upload_id: &str, user_id: i64) {
    if let Ok(Some(upload)) = state.db.find_upload(upload_id, user_id).await {
        crate::fsops::delete_temp(std::path::Path::new(&upload.temp_path));
        let _ = state.db.delete_upload(upload_id, user_id).await;
    }
}
