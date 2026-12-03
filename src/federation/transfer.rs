use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Instant;

use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, ReadBuf};
use tokio::task::JoinSet;
use tokio_util::io::{ReaderStream, StreamReader};

use crate::db::Root;
use crate::error::AppError;
use crate::federation::client::PeerClient;
use crate::federation::mounts::{client_for_root, client_for_write};
use crate::files::TransferJobPayload;
use crate::jobs::{JobContext, JobOutcome};
use crate::state::AppState;
use axum::http::{HeaderMap, HeaderValue, header};

const MAX_ENTRIES: usize = 20_000;
const MAX_DEPTH: usize = 64;
/// Remote copy uploads large files in 8 MB chunks and keeps several PUTs in
/// flight, so per-request latency (auth, SQLite progress, file open/seek) does
/// not cap throughput. The peer writes chunks by offset and tracks them in a
/// bitmap, so completion order does not matter.
// Keep the in-flight window small: chained uploads wait for the next hop, and
// 8 MB chunks x 3 exceeded the request timeout on ~1 MB/s links.
const UPLOAD_CHUNK_SIZE: usize = 2 * 1024 * 1024;
const UPLOAD_CONCURRENCY: usize = 3;
/// Chained uploads pay two hops per chunk; a deeper pipeline keeps the middle
/// instance busy while the previous chunk is still being stored upstream.
const CHAINED_UPLOAD_CONCURRENCY: usize = 6;
const COPY_BUFFER: usize = 256 * 1024;

/// Below this job size a WebRTC handshake costs more than it can save.
const MIN_RTC_JOB_BYTES: u64 = 1024 * 1024;
/// Probe only when the job is large enough to amortize the sample.
const PROBE_MIN_JOB_BYTES: u64 = 8 * 1024 * 1024;
const PROBE_MIN_BYTES: u64 = 512 * 1024;
const PROBE_MAX_BYTES: u64 = 2 * 1024 * 1024;

fn data_ws_enabled(state: &Arc<AppState>, mount: &crate::federation::db::FederationMount) -> bool {
    if !state.settings().settings.federation.data_ws {
        return false;
    }
    serde_json::from_str::<Vec<String>>(&mount.capabilities)
        .unwrap_or_default()
        .iter()
        .any(|capability| capability == crate::federation::data::CAPABILITY)
}

fn has_capability(mount: &crate::federation::db::FederationMount, capability: &str) -> bool {
    serde_json::from_str::<Vec<String>>(&mount.capabilities)
        .unwrap_or_default()
        .iter()
        .any(|item| item == capability)
}

/// Lazily-opened data connections for one transfer job. Reusing the session
/// avoids a new ICE/WebSocket handshake for every file.
struct DataSessions {
    state: Arc<AppState>,
    user_id: i64,
    instance_id: String,
    job_bytes: u64,
    cache: std::collections::HashMap<i64, Option<crate::federation::data::DataSession>>,
    force_ws: std::collections::HashSet<i64>,
}

impl DataSessions {
    fn new(state: Arc<AppState>, user_id: i64, instance_id: String, job_bytes: u64) -> Self {
        Self {
            state,
            user_id,
            instance_id,
            job_bytes,
            cache: std::collections::HashMap::new(),
            force_ws: std::collections::HashSet::new(),
        }
    }

    async fn ensure(&mut self, root: &Root, for_write: bool) -> bool {
        if !root.is_remote() {
            return false;
        }
        if let Some(value) = self.cache.get(&root.id) {
            return value.is_some();
        }
        let settings = self.state.settings();
        if !settings.settings.federation.data_ws && !settings.settings.federation.webrtc {
            self.cache.insert(root.id, None);
            return false;
        }
        let Ok((client, mount)) =
            crate::federation::mounts::client_for_root(&self.state, self.user_id, root.id).await
        else {
            self.cache.insert(root.id, None);
            return false;
        };
        let Some(mut token) = client.token().map(str::to_owned) else {
            self.cache.insert(root.id, None);
            return false;
        };
        let mut base = client.base_url().to_owned();
        let mut grant = mount.grant_id;
        let mut direct = false;
        if mount.chain_depth > 0 && has_capability(&mount, "direct-session") {
            match client
                .direct_session(mount.grant_id, &self.instance_id)
                .await
            {
                Ok(value) => {
                    if let (Some(url), Some(direct_token), Some(direct_grant)) = (
                        value.get("url").and_then(Value::as_str),
                        value.get("token").and_then(Value::as_str),
                        value.get("grant").and_then(Value::as_i64),
                    ) && !url.is_empty()
                        && !direct_token.is_empty()
                    {
                        base = url.to_owned();
                        token = direct_token.to_owned();
                        grant = direct_grant;
                        direct = true;
                        tracing::info!(
                            mount = mount.id,
                            peer = %base,
                            "using delegated direct session"
                        );
                    }
                }
                Err(error) => {
                    tracing::debug!(mount = mount.id, code = %error.code, message = %error.message, "direct session unavailable");
                }
            }
        }
        if for_write && (mount.mode != "rw" || root.read_only) {
            self.cache.insert(root.id, None);
            return false;
        }
        if for_write && mount.chain_depth > 0 && !direct {
            // A chained write without a delegated direct token still needs the
            // proven HTTP path.
            self.cache.insert(root.id, None);
            return false;
        }
        if let Some(entry) = self.state.data_pool.lock().remove(&(self.user_id, root.id))
            && entry.idle_since.elapsed() <= crate::federation::data::POOL_IDLE
        {
            let mut session = entry.session;
            session.set_limits(
                settings.settings.federation.transfer_stall_seconds,
                settings.settings.federation.transfer_min_kbps,
            );
            self.cache.insert(root.id, Some(session));
            self.stat(|stats| stats.reused_sessions += 1);
            tracing::debug!(mount = mount.id, "reusing pooled data session");
            return true;
        }

        let direct_blocked = settings.settings.federation.direct_failure_seconds > 0
            && self
                .state
                .data_direct_failures
                .lock()
                .get(&root.id)
                .is_some_and(|at| {
                    at.elapsed()
                        < std::time::Duration::from_secs(
                            settings.settings.federation.direct_failure_seconds,
                        )
                });
        let mut session = None;
        // A single small file does not justify an ICE/DTLS handshake; use the
        // WebSocket tunnel and keep WebRTC for jobs where it can amortize.
        let mut rtc_attempted = false;
        if settings.settings.federation.webrtc
            && self.job_bytes >= MIN_RTC_JOB_BYTES
            && !self.force_ws.contains(&root.id)
            && !direct_blocked
            && has_capability(&mount, crate::federation::webrtc::CAPABILITY)
        {
            rtc_attempted = true;
            self.stat(|stats| stats.rtc_attempts += 1);
            match tokio::time::timeout(
                std::time::Duration::from_secs(3),
                crate::federation::webrtc::connect(
                    &base,
                    &token,
                    grant,
                    &settings.settings.federation.stun_servers,
                ),
            )
            .await
            {
                Ok(Ok(Some(link))) => {
                    tracing::info!(mount = mount.id, "using webrtc data channel");
                    self.stat(|stats| stats.rtc_connected += 1);
                    session = Some(crate::federation::data::DataSession::from_link(link, grant));
                }
                Ok(Ok(None)) => {
                    tracing::debug!(mount = mount.id, "webrtc negotiation unavailable");
                    self.note_direct_failure(root.id);
                }
                Ok(Err(error)) => {
                    tracing::warn!(mount = mount.id, %error, "webrtc negotiation failed");
                    self.note_direct_failure(root.id);
                }
                Err(_) => {
                    tracing::warn!(mount = mount.id, "webrtc negotiation timed out");
                    self.note_direct_failure(root.id);
                }
            }
        }
        if let Some(rtc) = session.as_mut() {
            rtc.set_limits(
                settings.settings.federation.transfer_stall_seconds,
                settings.settings.federation.transfer_min_kbps,
            );
        }
        let mut keep_rtc = true;
        if settings.settings.federation.webrtc_probe
            && self.job_bytes >= PROBE_MIN_JOB_BYTES
            && let Some(rtc) = session.as_mut()
        {
            let probe_bytes = (self.job_bytes / 16)
                .clamp(PROBE_MIN_BYTES, PROBE_MAX_BYTES)
                .min(self.job_bytes);
            let kind = rtc.kind().as_str();
            let started = Instant::now();
            let measured = if for_write {
                rtc.probe_upload(probe_bytes).await
            } else {
                rtc.probe_download(probe_bytes).await
            };
            match measured {
                Ok(mbps) => {
                    self.stat(|stats| stats.probe_passed += 1);
                    self.note_direct_success(root.id);
                    tracing::info!(
                        mount = mount.id,
                        kind,
                        probe_bytes,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        mbps = format!("{mbps:.2}"),
                        "webrtc path probe"
                    );
                    if mbps < settings.settings.federation.webrtc_min_mbps {
                        tracing::warn!(
                            mount = mount.id,
                            mbps = format!("{mbps:.2}"),
                            min = settings.settings.federation.webrtc_min_mbps,
                            "webrtc path is slower than the threshold; falling back"
                        );
                        self.stat(|stats| stats.probe_slow += 1);
                        self.note_direct_failure(root.id);
                        keep_rtc = false;
                    }
                }
                Err(error) => {
                    tracing::warn!(mount = mount.id, %error, "webrtc path probe failed; falling back");
                    self.stat(|stats| stats.probe_failed += 1);
                    self.note_direct_failure(root.id);
                    keep_rtc = false;
                }
            }
        }
        if !keep_rtc {
            session = None;
        }
        if session.is_none()
            && settings.settings.federation.data_ws
            && has_capability(&mount, crate::federation::data::CAPABILITY)
        {
            match crate::federation::data::DataSession::connect_ws(&base, &token, grant).await {
                Ok(mut value) => {
                    value.set_limits(
                        settings.settings.federation.transfer_stall_seconds,
                        settings.settings.federation.transfer_min_kbps,
                    );
                    session = Some(value);
                    if rtc_attempted {
                        self.stat(|stats| stats.ws_fallbacks += 1);
                    }
                }
                Err(error) => {
                    tracing::warn!(mount = mount.id, %error, "data websocket connect failed");
                }
            }
        }
        self.cache.insert(root.id, session);
        self.cache.get(&root.id).is_some_and(Option::is_some)
    }

    fn take(&mut self, root_id: i64) -> Option<crate::federation::data::DataSession> {
        self.cache.get_mut(&root_id).and_then(Option::take)
    }

    fn restore(&mut self, root_id: i64, session: crate::federation::data::DataSession) {
        self.cache.insert(root_id, Some(session));
    }

    fn stat(&self, update: impl FnOnce(&mut crate::state::TransportStats)) {
        update(&mut self.state.transport_stats.lock());
    }

    fn note_direct_failure(&self, root_id: i64) {
        self.state
            .data_direct_failures
            .lock()
            .insert(root_id, Instant::now());
    }

    fn note_direct_success(&self, root_id: i64) {
        self.state.data_direct_failures.lock().remove(&root_id);
    }

    /// Drop the RTC path for this root and reconnect over the WebSocket
    /// tunnel. Returns false when the peer has no usable WS transport.
    fn disable_rtc(&mut self, root_id: i64) {
        self.cache.remove(&root_id);
        self.force_ws.insert(root_id);
    }

    async fn fallback_ws(&mut self, root: &Root, for_write: bool) -> bool {
        self.disable_rtc(root.id);
        self.ensure(root, for_write).await
    }

    fn note_stall(&self, root_id: i64) {
        self.stat(|stats| stats.midstream_stalls += 1);
        self.note_direct_failure(root_id);
    }

    fn note_http_fallback(&self) {
        self.stat(|stats| stats.http_fallbacks += 1);
    }
}

impl Drop for DataSessions {
    fn drop(&mut self) {
        let mut pool = self.state.data_pool.lock();
        for (root_id, slot) in self.cache.drain() {
            let Some(session) = slot else {
                continue;
            };
            let key = (self.user_id, root_id);
            if pool.len() >= 16 || pool.contains_key(&key) {
                continue;
            }
            pool.insert(
                key,
                crate::state::PooledDataSession {
                    session,
                    idle_since: Instant::now(),
                },
            );
        }
    }
}

#[derive(Debug)]
struct Entry {
    relative: String,
    source: String,
    is_dir: bool,
    size: u64,
    modified: i64,
}

fn join(base: &str, name: &str) -> String {
    if base.is_empty() {
        name.to_owned()
    } else {
        format!("{base}/{name}")
    }
}

fn basename(path: &str) -> Result<&str, AppError> {
    let name = path.rsplit('/').next().unwrap_or(path);
    if name.is_empty() || name == "." || name == ".." || name.contains('\\') || name.contains('\0')
    {
        return Err(AppError::invalid_path("invalid source name"));
    }
    Ok(name)
}

fn collect_local(
    absolute: &Path,
    source: &str,
    relative: &str,
    entries: &mut Vec<Entry>,
    depth: usize,
) -> Result<(), AppError> {
    if depth > MAX_DEPTH {
        return Err(AppError::bad_request("directory tree is too deep"));
    }
    if entries.len() >= MAX_ENTRIES {
        return Err(AppError::too_large("transfer contains too many entries"));
    }
    let metadata = std::fs::symlink_metadata(absolute).map_err(crate::fsops::io_error)?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default();
    if metadata.is_dir() {
        entries.push(Entry {
            relative: relative.to_owned(),
            source: source.to_owned(),
            is_dir: true,
            size: 0,
            modified,
        });
        let mut children = std::fs::read_dir(absolute)
            .map_err(crate::fsops::io_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(crate::fsops::io_error)?;
        children.sort_by_key(|entry| entry.file_name());
        for child in children {
            let name = child.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| AppError::invalid_path("non-UTF-8 file name"))?;
            let child_relative = join(relative, name);
            let child_source = join(source, name);
            collect_local(
                &child.path(),
                &child_source,
                &child_relative,
                entries,
                depth + 1,
            )?;
        }
    } else if metadata.is_file() {
        entries.push(Entry {
            relative: relative.to_owned(),
            source: source.to_owned(),
            is_dir: false,
            size: metadata.len(),
            modified,
        });
    }
    Ok(())
}

async fn collect_remote(
    client: &PeerClient,
    grant: i64,
    path: &str,
    relative: &str,
    entries: &mut Vec<Entry>,
    depth: usize,
) -> Result<(), AppError> {
    if depth > MAX_DEPTH {
        return Err(AppError::bad_request("directory tree is too deep"));
    }
    if entries.len() >= MAX_ENTRIES {
        return Err(AppError::too_large("transfer contains too many entries"));
    }
    let stat = client
        .stat(grant, path)
        .await
        .map_err(|error| error.into_app())?;
    let is_dir = stat.get("is_dir").and_then(Value::as_bool) == Some(true);
    let modified = stat
        .get("modified")
        .and_then(Value::as_i64)
        .unwrap_or_default();
    if !is_dir {
        entries.push(Entry {
            relative: relative.to_owned(),
            source: path.to_owned(),
            is_dir: false,
            size: stat.get("size").and_then(Value::as_u64).unwrap_or(0),
            modified,
        });
        return Ok(());
    }
    entries.push(Entry {
        relative: relative.to_owned(),
        source: path.to_owned(),
        is_dir: true,
        size: 0,
        modified,
    });
    let mut cursor: Option<String> = None;
    loop {
        let page = client
            .list(grant, path, cursor.as_deref(), 1000, "name", "asc")
            .await
            .map_err(|error| error.into_app())?;
        let items = page
            .get("entries")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for item in items {
            let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
            let child_relative = join(relative, name);
            let child_path = join(path, name);
            if item.get("is_dir").and_then(Value::as_bool) == Some(true) {
                Box::pin(collect_remote(
                    client,
                    grant,
                    &child_path,
                    &child_relative,
                    entries,
                    depth + 1,
                ))
                .await?;
            } else {
                if entries.len() >= MAX_ENTRIES {
                    return Err(AppError::too_large("transfer contains too many entries"));
                }
                entries.push(Entry {
                    relative: child_relative,
                    source: child_path,
                    is_dir: false,
                    size: item.get("size").and_then(Value::as_u64).unwrap_or(0),
                    modified: item
                        .get("modified")
                        .and_then(Value::as_i64)
                        .unwrap_or_default(),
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
    Ok(())
}

fn remote_reader(response: reqwest::Response) -> Box<dyn AsyncRead + Unpin + Send> {
    let stream = response
        .bytes_stream()
        .map(|item| item.map_err(std::io::Error::other));
    Box::new(StreamReader::new(stream))
}

struct RemoteWriter {
    client: Arc<PeerClient>,
    upload_id: String,
    chunk_size: usize,
    buffer: Vec<u8>,
    index: u32,
    limit: usize,
    max_limit: usize,
    completed: u64,
    avg_chunk_ms: f64,
    uploaded: u64,
    inflight: JoinSet<Result<(u64, u64), AppError>>,
}

impl RemoteWriter {
    async fn write(&mut self, data: &[u8]) -> Result<(), AppError> {
        self.buffer.extend_from_slice(data);
        while self.buffer.len() >= self.chunk_size {
            let chunk: Vec<u8> = self.buffer.drain(..self.chunk_size).collect();
            self.spawn_chunk(chunk);
            self.reap_to_limit().await?;
        }
        Ok(())
    }

    fn spawn_chunk(&mut self, chunk: Vec<u8>) {
        let client = Arc::clone(&self.client);
        let upload_id = self.upload_id.clone();
        let index = self.index;
        let len = chunk.len() as u64;
        self.index += 1;
        self.inflight.spawn(async move {
            let started = Instant::now();
            client
                .put_chunk(&upload_id, index, chunk)
                .await
                .map(|()| (len, started.elapsed().as_millis() as u64))
                .map_err(|error| error.into_app())
        });
    }

    async fn reap_to_limit(&mut self) -> Result<(), AppError> {
        while self.inflight.len() >= self.limit {
            self.reap_one().await?;
        }
        Ok(())
    }

    async fn reap_one(&mut self) -> Result<(), AppError> {
        match self.inflight.join_next().await {
            Some(Ok(Ok((len, elapsed_ms)))) => {
                self.uploaded = self.uploaded.saturating_add(len);
                self.completed = self.completed.saturating_add(1);
                let sample = elapsed_ms as f64;
                self.avg_chunk_ms = if self.completed == 1 {
                    sample
                } else {
                    self.avg_chunk_ms * 0.7 + sample * 0.3
                };
                // Only widen the pipeline when chunks come back quickly. On a
                // slow link a deep pipeline just adds queueing and loss.
                if self.limit < self.max_limit && self.completed >= 3 && self.avg_chunk_ms < 1500.0
                {
                    self.limit = self.max_limit;
                }
                Ok(())
            }
            Some(Ok(Err(error))) => Err(error),
            Some(Err(error)) => Err(AppError::internal(anyhow::anyhow!(
                "upload task failed: {error}"
            ))),
            None => Ok(()),
        }
    }

    async fn finish(mut self) -> Result<u64, AppError> {
        if !self.buffer.is_empty() {
            let chunk = std::mem::take(&mut self.buffer);
            self.spawn_chunk(chunk);
        }
        while !self.inflight.is_empty() {
            if let Err(error) = self.reap_one().await {
                self.abort().await;
                return Err(error);
            }
        }
        if let Err(error) = self.client.complete_upload(&self.upload_id).await {
            self.abort().await;
            return Err(error.into_app());
        }
        Ok(self.uploaded)
    }

    async fn abort(&mut self) {
        self.inflight.abort_all();
        while self.inflight.join_next().await.is_some() {}
        let _ = self.client.cancel_upload(&self.upload_id).await;
    }
}

struct LocalWriter {
    file: tokio::fs::File,
    temp: PathBuf,
    target: PathBuf,
    written: u64,
    modified: Option<i64>,
}

impl tokio::io::AsyncWrite for LocalWriter {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        data: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        tokio::io::AsyncWrite::poll_write(std::pin::Pin::new(&mut self.file), context, data)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        tokio::io::AsyncWrite::poll_flush(std::pin::Pin::new(&mut self.file), context)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        tokio::io::AsyncWrite::poll_shutdown(std::pin::Pin::new(&mut self.file), context)
    }
}

impl LocalWriter {
    async fn write(&mut self, data: &[u8]) -> Result<(), AppError> {
        self.file
            .write_all(data)
            .await
            .map_err(crate::fsops::io_error)?;
        self.written = self.written.saturating_add(data.len() as u64);
        Ok(())
    }

    async fn finish(self) -> Result<u64, AppError> {
        let written = self.written;
        self.file.sync_all().await.map_err(crate::fsops::io_error)?;
        drop(self.file);
        if let Some(modified) = self.modified
            && let Some(modified) = std::time::UNIX_EPOCH
                .checked_add(std::time::Duration::from_secs(modified.max(0) as u64))
        {
            crate::fsops::set_mtime(&self.temp, modified)?;
        }
        let _ = tokio::fs::remove_file(&self.target).await;
        tokio::fs::rename(&self.temp, &self.target)
            .await
            .map_err(crate::fsops::io_error)?;
        Ok(written)
    }

    async fn abort(&self) {
        let _ = tokio::fs::remove_file(&self.temp).await;
    }
}

enum Writer {
    Local(LocalWriter),
    Remote(RemoteWriter),
}

impl Writer {
    fn uploaded(&self) -> u64 {
        match self {
            Self::Local(writer) => writer.written,
            Self::Remote(writer) => writer.uploaded,
        }
    }

    async fn write(&mut self, data: &[u8]) -> Result<(), AppError> {
        match self {
            Self::Local(writer) => writer.write(data).await,
            Self::Remote(writer) => writer.write(data).await,
        }
    }

    async fn finish(self) -> Result<u64, AppError> {
        match self {
            Self::Local(writer) => writer.finish().await,
            Self::Remote(writer) => writer.finish().await,
        }
    }

    async fn abort(&mut self) {
        match self {
            Self::Local(writer) => writer.abort().await,
            Self::Remote(writer) => writer.abort().await,
        }
    }
}

struct CountingReader<R> {
    inner: R,
    counter: Arc<AtomicU64>,
}

impl<R: AsyncRead + Unpin> AsyncRead for CountingReader<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &result {
            let read = buf.filled().len().saturating_sub(before);
            self.counter.fetch_add(read as u64, Ordering::Relaxed);
        }
        result
    }
}

async fn open_stream_source(
    state: &Arc<AppState>,
    user_id: i64,
    source_root: &Root,
    source_relative: &str,
    offset: u64,
) -> Result<Box<dyn AsyncRead + Unpin + Send>, AppError> {
    if source_root.is_remote() {
        let (client, mount) = client_for_root(state, user_id, source_root.id).await?;
        if data_ws_enabled(state, &mount)
            && let Some(token) = client.token()
        {
            match crate::federation::data::download(
                client.base_url(),
                token,
                mount.grant_id,
                source_relative,
                offset,
            )
            .await
            {
                Ok((_size, reader)) => {
                    tracing::info!(mount = mount.id, path = %source_relative, "using data websocket for download");
                    return Ok(reader);
                }
                Err(error) => {
                    tracing::warn!(
                        mount = mount.id,
                        path = %source_relative,
                        %error,
                        "data websocket download failed; falling back to http"
                    );
                }
            }
        }
        let mut headers = HeaderMap::new();
        if offset > 0 {
            headers.insert(
                header::RANGE,
                HeaderValue::from_str(&format!("bytes={offset}-"))
                    .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?,
            );
        }
        let response = client
            .download(mount.grant_id, source_relative, false, &headers)
            .await
            .map_err(|error| error.into_app())?;
        let partial = response.status() == reqwest::StatusCode::PARTIAL_CONTENT;
        let mut reader = remote_reader(response);
        if offset > 0 && !partial {
            // The peer ignored Range; drain the already stored prefix so the
            // resumed upload still starts at the right byte.
            let mut remaining = offset;
            let mut buffer = vec![0_u8; 64 * 1024];
            while remaining > 0 {
                let want = remaining.min(buffer.len() as u64) as usize;
                let read = reader
                    .read(&mut buffer[..want])
                    .await
                    .map_err(crate::fsops::io_error)?;
                if read == 0 {
                    return Err(AppError::bad_request("source ended before resume offset"));
                }
                remaining -= read as u64;
            }
        }
        Ok(reader)
    } else {
        let resolved =
            crate::authz::resolve(state, user_id, source_root.id, source_relative, false).await?;
        let mut file = tokio::fs::File::open(&resolved.absolute)
            .await
            .map_err(crate::fsops::io_error)?;
        if offset > 0 {
            file.seek(std::io::SeekFrom::Start(offset))
                .await
                .map_err(crate::fsops::io_error)?;
        }
        Ok(Box::new(file))
    }
}

#[allow(clippy::too_many_arguments)]
async fn stream_upload(
    state: &Arc<AppState>,
    user_id: i64,
    source_root: &Root,
    dest_root: &Root,
    source_relative: &str,
    dest_relative: &str,
    size: u64,
    modified: i64,
    preserve_mtime: bool,
    base: u64,
    total_bytes: u64,
    done: usize,
    total: usize,
    ctx: &JobContext,
) -> Result<u64, AppError> {
    let (client, mount) = client_for_write(state, user_id, dest_root.id).await?;
    let (parent, filename) = dest_relative
        .rsplit_once('/')
        .unwrap_or(("", dest_relative));
    if mount.chain_depth == 0
        && data_ws_enabled(state, &mount)
        && let Some(token) = client.token()
    {
        match open_stream_source(state, user_id, source_root, source_relative, 0).await {
            Ok(reader) => {
                let mut last_report = Instant::now();
                let mut report = |sent: u64| {
                    if sent == size
                        || last_report.elapsed() >= std::time::Duration::from_millis(250)
                    {
                        ctx.report(done, total, base.saturating_add(sent), total_bytes);
                        last_report = Instant::now();
                    }
                };
                match crate::federation::data::upload(
                    client.base_url(),
                    token,
                    mount.grant_id,
                    parent,
                    filename,
                    size,
                    preserve_mtime.then_some(modified),
                    reader,
                    &mut report,
                )
                .await
                {
                    Ok(stored) => {
                        tracing::info!(
                            mount = mount.id,
                            path = %dest_relative,
                            "using data websocket for upload"
                        );
                        return Ok(stored);
                    }
                    Err(error) => {
                        tracing::warn!(
                            mount = mount.id,
                            path = %dest_relative,
                            %error,
                            "data websocket upload failed; falling back to http"
                        );
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, "could not reopen source for data websocket upload");
            }
        }
    }
    let created = client
        .create_stream_upload(
            mount.grant_id,
            parent,
            filename,
            size as i64,
            None,
            None,
            preserve_mtime.then_some(modified),
        )
        .await
        .map_err(|error| error.into_app())?;
    let upload_id = created
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::internal(anyhow::anyhow!("peer did not return an upload id")))?
        .to_owned();
    let mut offset = created.get("offset").and_then(Value::as_u64).unwrap_or(0);
    let mut attempt = 0_u32;
    while offset < size {
        ctx.check_cancelled()?;
        let reader =
            open_stream_source(state, user_id, source_root, source_relative, offset).await?;
        let counter = Arc::new(AtomicU64::new(0));
        let counting = CountingReader {
            inner: reader,
            counter: Arc::clone(&counter),
        };
        let stream = ReaderStream::with_capacity(counting, 256 * 1024);
        let ticker = {
            let ctx = ctx.clone();
            let counter = Arc::clone(&counter);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    let sent = counter.load(Ordering::Relaxed);
                    ctx.report(done, total, base.saturating_add(sent), total_bytes);
                }
            })
        };
        let result = client.patch_stream(&upload_id, offset, stream).await;
        ticker.abort();
        match result {
            Ok(next) => {
                if next <= offset {
                    return Err(AppError::internal(anyhow::anyhow!(
                        "upload offset did not advance"
                    )));
                }
                offset = next;
                attempt = 0;
            }
            Err(error) => {
                attempt += 1;
                if attempt > 3 {
                    return Err(error.into_app());
                }
                match client.head_stream_upload(&upload_id).await {
                    Ok((current, _)) => offset = current,
                    Err(head_error) => return Err(head_error.into_app()),
                }
                tokio::time::sleep(std::time::Duration::from_millis(300 * u64::from(attempt)))
                    .await;
            }
        }
    }
    client
        .complete_upload(&upload_id)
        .await
        .map_err(|error| error.into_app())?;
    Ok(size)
}

#[allow(clippy::too_many_arguments)]
async fn copy_one_data(
    state: &Arc<AppState>,
    user_id: i64,
    source_root: &Root,
    dest_root: &Root,
    source_relative: &str,
    dest_relative: &str,
    size: u64,
    modified: i64,
    preserve_mtime: bool,
    copied: &mut u64,
    total_bytes: u64,
    done: usize,
    total: usize,
    ctx: &JobContext,
    sessions: &mut DataSessions,
) -> Result<Option<()>, AppError> {
    if dest_root.is_remote() {
        if !sessions.ensure(dest_root, true).await {
            return Ok(None);
        }
        let (parent, filename) = dest_relative
            .rsplit_once('/')
            .unwrap_or(("", dest_relative));
        let mtime = preserve_mtime.then_some(modified);
        let base = *copied;
        let cancel = ctx.token();
        if source_root.is_remote() {
            if !sessions.ensure(source_root, false).await {
                return Ok(None);
            }
            let Some(mut source_session) = sessions.take(source_root.id) else {
                return Ok(None);
            };
            let Some(mut dest_session) = sessions.take(dest_root.id) else {
                return Ok(None);
            };
            let (mut reader, mut writer) = tokio::io::duplex(512 * 1024);
            let mut last = 0_u64;
            let mut ignore = |_| {};
            let download =
                source_session.download_to(source_relative, 0, &mut writer, &cancel, &mut ignore);
            let mut report = |sent: u64| {
                if sent.saturating_sub(last) >= 4 * 1024 * 1024 || sent == size {
                    last = sent;
                    ctx.report(done, total, base.saturating_add(sent), total_bytes);
                }
            };
            let upload = dest_session.upload_from(
                parent,
                filename,
                size,
                mtime,
                None,
                &mut reader,
                &cancel,
                &mut report,
            );
            let (down, up) = tokio::join!(download, upload);
            match (down, up) {
                (Ok(_), Ok(total)) => {
                    if source_session.kind() == crate::federation::data::DataKind::WebRtc {
                        sessions.note_direct_success(source_root.id);
                    }
                    if dest_session.kind() == crate::federation::data::DataKind::WebRtc {
                        sessions.note_direct_success(dest_root.id);
                    }
                    sessions.restore(source_root.id, source_session);
                    sessions.restore(dest_root.id, dest_session);
                    *copied = base.saturating_add(total);
                    return Ok(Some(()));
                }
                (Err(error), _) | (_, Err(error)) => {
                    sessions.disable_rtc(source_root.id);
                    sessions.disable_rtc(dest_root.id);
                    if matches!(
                        &error,
                        crate::federation::data::SessionError::App(AppError::Cancelled)
                    ) {
                        return Err(AppError::Cancelled);
                    }
                    sessions.note_http_fallback();
                    tracing::warn!(
                        source = %source_relative,
                        error = ?error,
                        "remote-to-remote data session stopped; falling back to http"
                    );
                    return Ok(None);
                }
            }
        } else {
            let resolved =
                crate::authz::resolve(state, user_id, source_root.id, source_relative, false)
                    .await?;
            let mut file = tokio::fs::File::open(&resolved.absolute)
                .await
                .map_err(crate::fsops::io_error)?;
            let Some(mut session) = sessions.take(dest_root.id) else {
                return Ok(None);
            };
            let mut offset = 0_u64;
            let mut resume: Option<String> = None;
            let mut last = 0_u64;
            loop {
                let mut report = |sent: u64| {
                    if sent.saturating_sub(last) >= 4 * 1024 * 1024 || sent == size {
                        last = sent;
                        ctx.report(done, total, base.saturating_add(sent), total_bytes);
                    }
                };
                let result = session
                    .upload_from_seekable(
                        parent,
                        filename,
                        size,
                        mtime,
                        resume.as_deref().map(|id| (id, offset)),
                        &mut file,
                        &cancel,
                        &mut report,
                    )
                    .await;
                match result {
                    Ok(total_written) => {
                        if session.kind() == crate::federation::data::DataKind::WebRtc {
                            sessions.note_direct_success(dest_root.id);
                        }
                        sessions.restore(dest_root.id, session);
                        *copied = base.saturating_add(total_written);
                        return Ok(Some(()));
                    }
                    Err(crate::federation::data::SessionError::Stalled {
                        offset: at,
                        upload_id: Some(upload_id),
                    }) if session.kind() == crate::federation::data::DataKind::WebRtc => {
                        sessions.note_stall(dest_root.id);
                        tracing::warn!(
                            path = %dest_relative,
                            offset = at,
                            "webrtc upload stalled; resuming over websocket"
                        );
                        if !sessions.fallback_ws(dest_root, true).await {
                            sessions.note_http_fallback();
                            return Ok(None);
                        }
                        let Some(ws) = sessions.take(dest_root.id) else {
                            return Ok(None);
                        };
                        session = ws;
                        offset = at;
                        resume = Some(upload_id);
                    }
                    Err(error) => {
                        sessions.disable_rtc(dest_root.id);
                        sessions.note_http_fallback();
                        if matches!(
                            &error,
                            crate::federation::data::SessionError::App(AppError::Cancelled)
                        ) {
                            return Err(AppError::Cancelled);
                        }
                        tracing::warn!(path = %dest_relative, ?error, "data upload stopped; falling back to http");
                        return Ok(None);
                    }
                }
            }
        }
    }

    if source_root.is_remote() {
        if !sessions.ensure(source_root, false).await {
            return Ok(None);
        }
        let Some(mut session) = sessions.take(source_root.id) else {
            return Ok(None);
        };
        let resolved =
            crate::authz::resolve(state, user_id, dest_root.id, dest_relative, true).await?;
        if let Some(parent) = resolved.absolute.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(crate::fsops::io_error)?;
        }
        let temp = resolved.absolute.with_extension("filehub-part");
        let mut writer = LocalWriter {
            file: tokio::fs::File::create(&temp)
                .await
                .map_err(crate::fsops::io_error)?,
            temp,
            target: resolved.absolute,
            written: 0,
            modified: preserve_mtime.then_some(modified),
        };
        let base = *copied;
        let cancel = ctx.token();
        let mut offset = 0_u64;
        let mut last = 0_u64;
        loop {
            let download = session
                .download_to(
                    source_relative,
                    offset,
                    &mut writer,
                    &cancel,
                    &mut |bytes| {
                        if bytes.saturating_sub(last) >= 4 * 1024 * 1024 || bytes == size {
                            last = bytes;
                            ctx.report(done, total, base.saturating_add(bytes), total_bytes);
                        }
                    },
                )
                .await;
            match download {
                Ok(written) => {
                    if written != size {
                        writer.abort().await;
                        sessions.disable_rtc(source_root.id);
                        sessions.note_http_fallback();
                        tracing::warn!(
                            path = %source_relative,
                            expected = size,
                            got = written,
                            "data download ended early; falling back to http"
                        );
                        return Ok(None);
                    }
                    if session.kind() == crate::federation::data::DataKind::WebRtc {
                        sessions.note_direct_success(source_root.id);
                    }
                    sessions.restore(source_root.id, session);
                    writer.written = written;
                    writer.finish().await?;
                    *copied = base.saturating_add(written);
                    return Ok(Some(()));
                }
                Err(crate::federation::data::SessionError::Stalled { offset: at, .. })
                    if session.kind() == crate::federation::data::DataKind::WebRtc =>
                {
                    tracing::warn!(
                        path = %source_relative,
                        offset = at,
                        "webrtc download stalled; resuming over websocket"
                    );
                    if !sessions.fallback_ws(source_root, false).await {
                        writer.abort().await;
                        return Ok(None);
                    }
                    let Some(ws) = sessions.take(source_root.id) else {
                        writer.abort().await;
                        return Ok(None);
                    };
                    session = ws;
                    offset = at;
                }
                Err(error) => {
                    writer.abort().await;
                    sessions.disable_rtc(source_root.id);
                    sessions.note_http_fallback();
                    if matches!(
                        &error,
                        crate::federation::data::SessionError::App(AppError::Cancelled)
                    ) {
                        return Err(AppError::Cancelled);
                    }
                    tracing::warn!(path = %source_relative, ?error, "data download stopped; falling back to http");
                    return Ok(None);
                }
            }
        }
    }

    Ok(None)
}

#[allow(clippy::too_many_arguments)]
async fn copy_one(
    state: &Arc<AppState>,
    user_id: i64,
    source_root: &Root,
    dest_root: &Root,
    source_relative: &str,
    dest_relative: &str,
    size: u64,
    modified: i64,
    preserve_mtime: bool,
    copied: &mut u64,
    total_bytes: u64,
    done: usize,
    total: usize,
    ctx: &JobContext,
    sessions: &mut DataSessions,
) -> Result<(), AppError> {
    ctx.check_cancelled()?;
    if copy_one_data(
        state,
        user_id,
        source_root,
        dest_root,
        source_relative,
        dest_relative,
        size,
        modified,
        preserve_mtime,
        copied,
        total_bytes,
        done,
        total,
        ctx,
        sessions,
    )
    .await?
    .is_some()
    {
        return Ok(());
    }
    let base = *copied;
    if dest_root.is_remote() {
        let (_, mount) = client_for_write(state, user_id, dest_root.id).await?;
        let capabilities: Vec<String> =
            serde_json::from_str(&mount.capabilities).unwrap_or_default();
        if capabilities.iter().any(|value| value == "stream-upload") {
            let stored = stream_upload(
                state,
                user_id,
                source_root,
                dest_root,
                source_relative,
                dest_relative,
                size,
                modified,
                preserve_mtime,
                base,
                total_bytes,
                done,
                total,
                ctx,
            )
            .await?;
            *copied = base.saturating_add(stored);
            return Ok(());
        }
    }

    let mut reader = open_stream_source(state, user_id, source_root, source_relative, 0).await?;

    let mut writer = if dest_root.is_remote() {
        let (client, mount) = client_for_write(state, user_id, dest_root.id).await?;
        let (parent, filename) = dest_relative
            .rsplit_once('/')
            .unwrap_or(("", dest_relative));
        let created = client
            .create_upload(
                mount.grant_id,
                parent,
                filename,
                size as i64,
                UPLOAD_CHUNK_SIZE as i64,
                None,
                None,
                preserve_mtime.then_some(modified),
            )
            .await
            .map_err(|error| error.into_app())?;
        let upload_id = created
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| AppError::internal(anyhow::anyhow!("peer did not return an upload id")))?
            .to_owned();
        let chunk_size = created
            .get("chunk_size")
            .and_then(Value::as_u64)
            .unwrap_or(UPLOAD_CHUNK_SIZE as u64) as usize;
        Writer::Remote(RemoteWriter {
            client,
            upload_id,
            chunk_size,
            buffer: Vec::with_capacity(chunk_size),
            index: 0,
            limit: UPLOAD_CONCURRENCY,
            max_limit: if mount.chain_depth > 0 {
                CHAINED_UPLOAD_CONCURRENCY
            } else {
                UPLOAD_CONCURRENCY
            },
            completed: 0,
            avg_chunk_ms: 0.0,
            uploaded: 0,
            inflight: JoinSet::new(),
        })
    } else {
        let resolved =
            crate::authz::resolve(state, user_id, dest_root.id, dest_relative, true).await?;
        if let Some(parent) = resolved.absolute.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(crate::fsops::io_error)?;
        }
        let temp = resolved.absolute.with_extension("filehub-part");
        Writer::Local(LocalWriter {
            file: tokio::fs::File::create(&temp)
                .await
                .map_err(crate::fsops::io_error)?,
            temp,
            target: resolved.absolute,
            written: 0,
            modified: preserve_mtime.then_some(modified),
        })
    };

    let mut buffer = vec![0_u8; COPY_BUFFER];
    let read_result: Result<(), AppError> = async {
        loop {
            ctx.check_cancelled()?;
            let read = reader
                .read(&mut buffer)
                .await
                .map_err(crate::fsops::io_error)?;
            if read == 0 {
                break;
            }
            writer.write(&buffer[..read]).await?;
            // Report bytes actually stored, not bytes read into the buffer.
            // A remote writer buffers a whole chunk before uploading it, so
            // read-based progress jumps to full speed and then freezes.
            *copied = base.saturating_add(writer.uploaded());
            ctx.report(done, total, *copied, total_bytes);
        }
        Ok(())
    }
    .await;

    if let Err(error) = read_result {
        writer.abort().await;
        return Err(error);
    }
    let stored = writer.finish().await?;
    *copied = base.saturating_add(stored);
    Ok(())
}

async fn ensure_destination_dir(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    relative: &str,
) -> Result<(), AppError> {
    if root.is_remote() {
        let (client, mount) = client_for_write(state, user_id, root.id).await?;
        let result = client
            .write(
                "POST",
                "/mkdir",
                &json!({ "grant": mount.grant_id, "path": relative }),
            )
            .await;
        if let Err(error) = result
            && error.status != 409
        {
            return Err(error.into_app());
        }
        return Ok(());
    }
    let resolved = crate::authz::resolve(state, user_id, root.id, relative, true).await?;
    tokio::fs::create_dir_all(&resolved.absolute)
        .await
        .map_err(crate::fsops::io_error)
}

async fn delete_sources(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    paths: &[String],
) -> Result<(), AppError> {
    if root.is_remote() {
        let (client, mount) = client_for_write(state, user_id, root.id).await?;
        let value = client
            .write(
                "POST",
                "/delete",
                &json!({ "grant": mount.grant_id, "paths": paths }),
            )
            .await
            .map_err(|error| error.into_app())?;
        let failed = value
            .get("failed")
            .and_then(Value::as_array)
            .map(|items| items.len())
            .unwrap_or(0);
        if failed > 0 {
            return Err(AppError::internal(anyhow::anyhow!(
                "{failed} source items could not be deleted"
            )));
        }
        return Ok(());
    }
    for path in paths {
        let resolved = crate::authz::resolve(state, user_id, root.id, path, true).await?;
        tokio::task::spawn_blocking(move || {
            crate::fsops::remove_path(&resolved.absolute, &resolved.relative)
        })
        .await
        .map_err(|error| AppError::internal(anyhow::anyhow!("delete task failed: {error}")))??;
    }
    Ok(())
}

async fn set_destination_mtime(
    state: &Arc<AppState>,
    user_id: i64,
    root: &Root,
    relative: &str,
    modified: i64,
) -> Result<(), AppError> {
    if root.is_remote() {
        let (client, mount) = client_for_write(state, user_id, root.id).await?;
        client
            .set_mtime(mount.grant_id, relative, modified)
            .await
            .map_err(|error| error.into_app())?;
        return Ok(());
    }
    let resolved = crate::authz::resolve(state, user_id, root.id, relative, true).await?;
    let path = resolved.absolute;
    let modified = std::time::UNIX_EPOCH
        .checked_add(std::time::Duration::from_secs(modified as u64))
        .ok_or_else(|| AppError::bad_request("mtime is out of range"))?;
    tokio::task::spawn_blocking(move || crate::fsops::set_mtime(&path, modified))
        .await
        .map_err(|error| AppError::internal(anyhow::Error::from(error)))?
}

pub(crate) async fn run(
    state: Arc<AppState>,
    user_id: i64,
    payload: TransferJobPayload,
    ctx: JobContext,
) -> Result<JobOutcome, AppError> {
    let source_root = crate::cmdrunner::load_root(&state, user_id, payload.source_root).await?;
    let dest_root = crate::cmdrunner::load_root(&state, user_id, payload.dest_root).await?;
    let dest_base = payload
        .dest_path
        .as_deref()
        .unwrap_or_default()
        .trim_matches('/')
        .to_owned();
    let mut entries = Vec::new();
    for path in &payload.paths {
        if path.is_empty() {
            return Err(AppError::invalid_path(
                "the root directory cannot be transferred",
            ));
        }
        let name = basename(path)?.to_owned();
        if source_root.is_remote() {
            let (client, mount) = client_for_root(&state, user_id, source_root.id).await?;
            Box::pin(collect_remote(
                &client,
                mount.grant_id,
                path,
                &name,
                &mut entries,
                0,
            ))
            .await?;
        } else {
            let resolved =
                crate::authz::resolve(&state, user_id, source_root.id, path, false).await?;
            let absolute = resolved.absolute.clone();
            let entry_name = name.clone();
            let source_relative = resolved.relative.clone();
            let collected = tokio::task::spawn_blocking(move || {
                let mut collected = Vec::new();
                collect_local(&absolute, &source_relative, &entry_name, &mut collected, 0)?;
                Ok::<Vec<Entry>, AppError>(collected)
            })
            .await
            .map_err(|error| {
                AppError::internal(anyhow::anyhow!("transfer scan failed: {error}"))
            })??;
            entries.extend(collected);
        }
        ctx.check_cancelled()?;
    }

    let total_bytes: u64 = entries.iter().map(|entry| entry.size).sum();
    let instance_id = state.db.federation_instance_id().await.unwrap_or_default();
    let mut sessions = DataSessions::new(Arc::clone(&state), user_id, instance_id, total_bytes);
    let total = entries.len();
    let mut copied = 0_u64;
    let mut done = 0_usize;
    let mut failed: Vec<Value> = Vec::new();

    for entry in entries.iter() {
        let relative = if dest_base.is_empty() {
            entry.relative.clone()
        } else {
            join(&dest_base, &entry.relative)
        };
        // Directories are created as themselves; a file needs its parent
        // created, otherwise a transfer into a brand-new folder fails with
        // "parent directory does not exist".
        let directory = if entry.is_dir {
            relative.clone()
        } else {
            relative
                .rsplit_once('/')
                .map(|(parent, _)| parent.to_owned())
                .unwrap_or_default()
        };
        if directory.is_empty() {
            continue;
        }
        if let Err(error) = ensure_destination_dir(&state, user_id, &dest_root, &directory).await {
            failed.push(json!({
                "source": entry.source,
                "target": relative,
                "status": "failed",
                "error": error.to_string(),
                "code": error.code(),
            }));
        }
    }

    for entry in entries.iter().filter(|entry| !entry.is_dir) {
        ctx.check_cancelled()?;
        let relative = if dest_base.is_empty() {
            entry.relative.clone()
        } else {
            join(&dest_base, &entry.relative)
        };
        match copy_one(
            &state,
            user_id,
            &source_root,
            &dest_root,
            &entry.source,
            &relative,
            entry.size,
            entry.modified,
            payload.preserve_mtime,
            &mut copied,
            total_bytes,
            done,
            total,
            &ctx,
            &mut sessions,
        )
        .await
        {
            Ok(()) => done += 1,
            Err(AppError::Cancelled) => return Err(AppError::Cancelled),
            Err(error) => {
                failed.push(json!({
                    "source": entry.source,
                    "target": relative,
                    "status": "failed",
                    "error": error.to_string(),
                    "code": error.code(),
                }));
            }
        }
    }

    if payload.preserve_mtime {
        for entry in entries.iter().filter(|entry| entry.is_dir).rev() {
            if entry.modified <= 0 {
                continue;
            }
            let relative = if dest_base.is_empty() {
                entry.relative.clone()
            } else {
                join(&dest_base, &entry.relative)
            };
            if let Err(error) =
                set_destination_mtime(&state, user_id, &dest_root, &relative, entry.modified).await
            {
                tracing::warn!(
                    path = %relative,
                    %error,
                    "could not preserve directory modified time"
                );
            }
        }
    }

    let mut moved = false;
    if payload.move_items && failed.is_empty() {
        delete_sources(&state, user_id, &source_root, &payload.paths).await?;
        moved = true;
    }

    crate::federation::proxy::invalidate_root(&state, source_root.id);
    crate::federation::proxy::invalidate_root(&state, dest_root.id);

    let value = json!({
        "done": done,
        "failed": failed.len(),
        "items": failed,
        "moved": moved,
    });
    Ok(JobOutcome {
        result: value,
        progress: total,
        total,
        bytes_done: copied,
        bytes_total: total_bytes,
    })
}
