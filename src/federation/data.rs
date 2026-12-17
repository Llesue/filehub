//! Peer data plane.
//!
//! The same small framed protocol runs over a dedicated WebSocket tunnel and,
//! later, over a WebRTC data channel. Presence keeps its own socket: a 10 GB
//! transfer must not block revocations and pings. HTTP remains the
//! compatibility path for old peers.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Bytes;
use axum::extract::ws::{Message as AxumMessage, WebSocket};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt, AsyncWrite, AsyncWriteExt};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::io::StreamReader;

use crate::error::AppError;

/// Advertised by instances that expose `/api/federation/v1/data`.
pub const CAPABILITY: &str = "data-ws";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const IDLE_TIMEOUT: Duration = Duration::from_secs(180);
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
/// Keep an idle session for a short window. The peer closes idle data sockets
/// after 60 seconds, so staying below that avoids reusing a dead socket.
pub const POOL_IDLE: Duration = Duration::from_secs(30);
const POOL_REAP_INTERVAL: Duration = Duration::from_secs(10);
/// 64 KiB is the largest SCTP message size the negotiated WebRTC stack
/// accepts. Larger frames fail with "outbound packet larger than maximum
/// message size"; 16 KiB leaves most of the channel throughput unused.
pub const CHUNK: usize = 64 * 1024;

type ClientSocket = WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Debug)]
pub enum LinkMessage {
    Text(String),
    Binary(Bytes),
    Closed,
}

/// Small message-oriented transport. Implemented by the WebSocket tunnel now
/// and by a WebRTC data channel once signaling completes.
#[async_trait]
pub trait DataLink: Send {
    async fn send_text(&mut self, text: String) -> Result<(), AppError>;
    async fn send_binary(&mut self, data: Bytes) -> Result<(), AppError>;
    async fn recv(&mut self) -> LinkMessage;
}

pub struct ServerWsLink {
    socket: WebSocket,
}

impl ServerWsLink {
    pub fn new(socket: WebSocket) -> Self {
        Self { socket }
    }
}

#[async_trait]
impl DataLink for ServerWsLink {
    async fn send_text(&mut self, text: String) -> Result<(), AppError> {
        self.socket
            .send(AxumMessage::Text(text.into()))
            .await
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))
    }

    async fn send_binary(&mut self, data: Bytes) -> Result<(), AppError> {
        self.socket
            .send(AxumMessage::Binary(data))
            .await
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))
    }

    async fn recv(&mut self) -> LinkMessage {
        loop {
            match self.socket.recv().await {
                Some(Ok(AxumMessage::Text(text))) => return LinkMessage::Text(text.to_string()),
                Some(Ok(AxumMessage::Binary(data))) => return LinkMessage::Binary(data),
                Some(Ok(AxumMessage::Ping(_))) | Some(Ok(AxumMessage::Pong(_))) => continue,
                Some(Ok(AxumMessage::Close(_))) | Some(Err(_)) | None => {
                    return LinkMessage::Closed;
                }
            }
        }
    }
}

pub struct ClientWsLink {
    socket: ClientSocket,
}

#[async_trait]
impl DataLink for ClientWsLink {
    async fn send_text(&mut self, text: String) -> Result<(), AppError> {
        self.socket
            .send(Message::Text(text.into()))
            .await
            .map_err(transport_error)
    }

    async fn send_binary(&mut self, data: Bytes) -> Result<(), AppError> {
        self.socket
            .send(Message::Binary(data))
            .await
            .map_err(transport_error)
    }

    async fn recv(&mut self) -> LinkMessage {
        loop {
            let message = match tokio::time::timeout(IDLE_TIMEOUT, self.socket.next()).await {
                Ok(Some(Ok(message))) => message,
                _ => return LinkMessage::Closed,
            };
            match message {
                Message::Text(text) => return LinkMessage::Text(text.to_string()),
                Message::Binary(data) => return LinkMessage::Binary(data),
                Message::Ping(payload) => {
                    let _ = self.socket.send(Message::Pong(payload)).await;
                }
                Message::Pong(_) => continue,
                Message::Close(_) | Message::Frame(_) => return LinkMessage::Closed,
            }
        }
    }
}

/// Drop idle pooled sessions before the peer's own idle timeout closes them.
pub fn start_pool_reaper(state: Arc<crate::state::AppState>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(POOL_REAP_INTERVAL).await;
            state
                .data_pool
                .lock()
                .retain(|_, entry| entry.idle_since.elapsed() < POOL_IDLE);
        }
    });
}

pub fn data_url(base: &str, grant: i64) -> Option<String> {
    let trimmed = base.trim_end_matches('/');
    let ws = trimmed
        .strip_prefix("https://")
        .map(|rest| format!("wss://{rest}"))
        .or_else(|| {
            trimmed
                .strip_prefix("http://")
                .map(|rest| format!("ws://{rest}"))
        })?;
    Some(format!("{ws}/api/federation/v1/data?grant={grant}"))
}

fn transport_error(error: impl std::fmt::Display) -> AppError {
    tracing::debug!(%error, "peer data channel failed");
    AppError::RemoteOffline
}

async fn connect(
    base: &str,
    token: &str,
    grant: i64,
    allow_loopback: bool,
    allow_plaintext_lan: bool,
) -> Result<Box<dyn DataLink>, AppError> {
    let url = data_url(base, grant).ok_or_else(|| AppError::bad_request("unsupported peer URL"))?;
    let authorization = format!("Bearer {token}");
    let socket = tokio::time::timeout(
        CONNECT_TIMEOUT,
        crate::federation::ws::connect(
            &url,
            Some(&authorization),
            allow_loopback,
            allow_plaintext_lan,
        ),
    )
    .await
    .map_err(|_| AppError::RemoteTimeout)?;
    match socket {
        Ok((socket, _)) => Ok(Box::new(ClientWsLink { socket })),
        Err(crate::federation::ws::PinnedError::Handshake(
            tokio_tungstenite::tungstenite::Error::Http(response),
        )) if response.status() == 401 || response.status() == 403 => {
            Err(AppError::RemoteTokenInvalid)
        }
        Err(crate::federation::ws::PinnedError::Handshake(
            tokio_tungstenite::tungstenite::Error::Http(response),
        )) if response.status() == 404 || response.status() == 405 => {
            Err(AppError::RemoteUnsupported)
        }
        Err(error) => Err(transport_error(error)),
    }
}

async fn next_control(link: &mut dyn DataLink) -> Result<Value, AppError> {
    loop {
        match link.recv().await {
            LinkMessage::Text(text) => {
                return serde_json::from_str::<Value>(&text)
                    .map_err(|_| transport_error("invalid peer data frame"));
            }
            LinkMessage::Binary(_) => continue,
            LinkMessage::Closed => return Err(AppError::RemoteOffline),
        }
    }
}

/// Read at most `want` bytes of probe payload, retaining a frame remainder for
/// the next call. Probe windows must not lose bytes when a data frame crosses
/// a window boundary.
async fn probe_recv(
    link: &mut dyn DataLink,
    pending: &mut Option<Bytes>,
    want: usize,
) -> Result<usize, AppError> {
    if let Some(data) = pending.take() {
        let take = want.min(data.len());
        if take < data.len() {
            *pending = Some(data.slice(take..));
        }
        return Ok(take);
    }
    loop {
        match tokio::time::timeout(PROBE_TIMEOUT, link.recv()).await {
            Ok(LinkMessage::Binary(data)) => {
                let take = want.min(data.len());
                if take < data.len() {
                    *pending = Some(data.slice(take..));
                }
                return Ok(take);
            }
            Ok(LinkMessage::Text(text)) => {
                let value = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
                if value.get("type").and_then(Value::as_str) == Some("error") {
                    return Err(peer_error(&value));
                }
            }
            Ok(LinkMessage::Closed) | Err(_) => return Err(AppError::RemoteOffline),
        }
    }
}

fn peer_error(value: &Value) -> AppError {
    let code = value
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("PEER_ERROR");
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("peer data channel failed");
    match code {
        "NOT_FOUND" => AppError::NotFound,
        "FORBIDDEN" => AppError::Forbidden,
        "TOKEN_REVOKED" | "TOKEN_EXPIRED" => AppError::RemoteTokenInvalid,
        "GRANT_REVOKED" => AppError::RemoteGrantRevoked,
        "REMOTE_UNSUPPORTED" | "REMOTE_ROOT_UNSUPPORTED" => AppError::RemoteUnsupported,
        "REMOTE_OFFLINE" => AppError::RemoteOffline,
        _ => AppError::internal(anyhow::anyhow!(message.to_owned())),
    }
}

/// Send a read request over `link` and turn the byte frames into an AsyncRead.
/// The link is consumed by a small relay task; it ends when the peer closes or
/// the declared byte count has been read.
pub async fn download_on(
    mut link: Box<dyn DataLink>,
    grant: i64,
    path: &str,
    offset: u64,
) -> Result<(u64, Box<dyn AsyncRead + Unpin + Send>), AppError> {
    link.send_text(
        json!({
            "type": "read",
            "grant": grant,
            "path": path,
            "offset": offset,
        })
        .to_string(),
    )
    .await?;
    let value = next_control(link.as_mut()).await?;
    match value.get("type").and_then(Value::as_str) {
        Some("open") => {}
        Some("error") => return Err(peer_error(&value)),
        _ => return Err(transport_error("unexpected peer data response")),
    }
    let size = value.get("size").and_then(Value::as_u64);
    let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    tokio::spawn(async move {
        loop {
            match link.recv().await {
                LinkMessage::Binary(data) => {
                    if sender.send(Ok(data)).await.is_err() {
                        break;
                    }
                }
                LinkMessage::Text(text) => {
                    let value = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
                    match value.get("type").and_then(Value::as_str) {
                        Some("end") => break,
                        Some("error") => {
                            let _ = sender
                                .send(Err(std::io::Error::other(
                                    value
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("peer data error"),
                                )))
                                .await;
                            break;
                        }
                        _ => {}
                    }
                }
                LinkMessage::Closed => break,
            }
        }
    });
    let stream = Box::pin(futures_util::stream::unfold(
        receiver,
        |mut receiver| async move {
            let item = receiver.recv().await?;
            Some((item, receiver))
        },
    ));
    let reader: Box<dyn AsyncRead + Unpin + Send> = match size {
        Some(size) => Box::new(StreamReader::new(stream).take(size)),
        None => Box::new(StreamReader::new(stream)),
    };
    Ok((size.unwrap_or(0), reader))
}

/// Upload a file over `link`. `on_sent` reports bytes accepted by the socket.
#[allow(clippy::too_many_arguments)]
pub async fn upload_on<R>(
    mut link: Box<dyn DataLink>,
    grant: i64,
    dir: &str,
    filename: &str,
    total_size: u64,
    mtime: Option<i64>,
    mut reader: R,
    on_sent: &mut (dyn FnMut(u64) + Send),
) -> Result<u64, AppError>
where
    R: AsyncRead + Unpin + Send,
{
    link.send_text(
        json!({
            "type": "write",
            "grant": grant,
            "dir": dir,
            "filename": filename,
            "total_size": total_size,
            "mtime": mtime,
        })
        .to_string(),
    )
    .await?;
    let value = next_control(link.as_mut()).await?;
    match value.get("type").and_then(Value::as_str) {
        Some("ready") => {}
        Some("error") => return Err(peer_error(&value)),
        _ => return Err(transport_error("unexpected peer data response")),
    }

    let mut sent = 0_u64;
    let mut buffer = vec![0_u8; CHUNK];
    loop {
        let read = reader
            .read(&mut buffer)
            .await
            .map_err(crate::fsops::io_error)?;
        if read == 0 {
            break;
        }
        sent = sent.saturating_add(read as u64);
        if sent > total_size {
            return Err(AppError::bad_request("source grew during transfer"));
        }
        link.send_binary(Bytes::copy_from_slice(&buffer[..read]))
            .await?;
        on_sent(sent);
    }
    if sent != total_size {
        return Err(AppError::bad_request("source changed during transfer"));
    }
    link.send_text(json!({ "type": "end" }).to_string()).await?;
    let value = next_control(link.as_mut()).await?;
    match value.get("type").and_then(Value::as_str) {
        Some("complete") => Ok(sent),
        Some("error") => Err(peer_error(&value)),
        _ => Err(transport_error("unexpected peer data response")),
    }
}

pub async fn download(
    base: &str,
    token: &str,
    grant: i64,
    path: &str,
    offset: u64,
    allow_loopback: bool,
    allow_plaintext_lan: bool,
) -> Result<(u64, Box<dyn AsyncRead + Unpin + Send>), AppError> {
    let link = connect(base, token, grant, allow_loopback, allow_plaintext_lan).await?;
    download_on(link, grant, path, offset).await
}

#[allow(clippy::too_many_arguments)]
pub async fn upload<R>(
    base: &str,
    token: &str,
    grant: i64,
    dir: &str,
    filename: &str,
    total_size: u64,
    mtime: Option<i64>,
    reader: R,
    on_sent: &mut (dyn FnMut(u64) + Send),
    allow_loopback: bool,
    allow_plaintext_lan: bool,
) -> Result<u64, AppError>
where
    R: AsyncRead + Unpin + Send,
{
    let link = connect(base, token, grant, allow_loopback, allow_plaintext_lan).await?;
    upload_on(
        link, grant, dir, filename, total_size, mtime, reader, on_sent,
    )
    .await
}

fn scoped(prefix: &str, path: &str) -> String {
    let prefix = prefix.trim_matches('/');
    let path = path.trim_matches('/');
    match (prefix.is_empty(), path.is_empty()) {
        (true, _) => path.to_owned(),
        (false, true) => prefix.to_owned(),
        (false, false) => format!("{prefix}/{path}"),
    }
}

/// One reusable data connection for a whole transfer job. Operations are
/// sequential, which matches the current transfer worker and avoids a fresh
/// ICE/WebSocket handshake for every file.
#[derive(Debug)]
pub enum SessionError {
    App(AppError),
    /// The RTC path made too little progress. The offset is the number of
    /// bytes already stored, so the caller can resume over another transport.
    Stalled {
        offset: u64,
        upload_id: Option<String>,
    },
}

impl From<AppError> for SessionError {
    fn from(error: AppError) -> Self {
        Self::App(error)
    }
}

impl SessionError {
    pub fn into_app(self) -> AppError {
        match self {
            Self::App(error) => error,
            Self::Stalled { .. } => AppError::RemoteTimeout,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataKind {
    WebRtc,
    WebSocket,
}

impl DataKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WebRtc => "webrtc",
            Self::WebSocket => "websocket",
        }
    }
}

pub struct DataSession {
    link: Box<dyn DataLink>,
    grant: i64,
    /// Path prefix on the peer that owns the direct grant. A chained mount may
    /// expose only a subdirectory; direct sessions must prepend it to every
    /// operation because the peer root is wider than the delegated grant.
    prefix: String,
    kind: DataKind,
    stall_seconds: u64,
    min_bytes_per_second: f64,
}

impl DataSession {
    pub fn from_link(link: Box<dyn DataLink>, grant: i64, prefix: String) -> Self {
        Self {
            link,
            grant,
            prefix,
            kind: DataKind::WebRtc,
            stall_seconds: 15,
            min_bytes_per_second: 128.0 * 1024.0,
        }
    }

    pub fn kind(&self) -> DataKind {
        self.kind
    }

    pub fn set_limits(&mut self, stall_seconds: u64, min_kbps: u64) {
        self.stall_seconds = stall_seconds.max(1);
        self.min_bytes_per_second = (min_kbps.max(1) as f64) * 1024.0;
    }

    pub async fn connect_ws(
        base: &str,
        token: &str,
        grant: i64,
        allow_loopback: bool,
        allow_plaintext_lan: bool,
    ) -> Result<Self, AppError> {
        Ok(Self {
            link: connect(base, token, grant, allow_loopback, allow_plaintext_lan).await?,
            grant,
            prefix: String::new(),
            kind: DataKind::WebSocket,
            stall_seconds: 15,
            min_bytes_per_second: 128.0 * 1024.0,
        })
    }

    pub async fn download_to<W>(
        &mut self,
        path: &str,
        offset: u64,
        writer: &mut W,
        cancel: &tokio_util::sync::CancellationToken,
        on_bytes: &mut (dyn FnMut(u64) + Send),
    ) -> Result<u64, SessionError>
    where
        W: AsyncWrite + Unpin,
    {
        let path = scoped(&self.prefix, path);
        self.link
            .send_text(
                json!({
                    "type": "read",
                    "grant": self.grant,
                    "path": path,
                    "offset": offset,
                })
                .to_string(),
            )
            .await?;
        let open = next_control(self.link.as_mut()).await?;
        match open.get("type").and_then(Value::as_str) {
            Some("open") => {}
            Some("error") => return Err(peer_error(&open).into()),
            _ => return Err(transport_error("unexpected peer data response").into()),
        }
        let expected = open.get("size").and_then(Value::as_u64);
        let mut written = 0_u64;
        let mut window_start = std::time::Instant::now();
        let mut window_bytes = 0_u64;
        while expected.is_none_or(|expected| written < expected) {
            if cancel.is_cancelled() {
                return Err(AppError::Cancelled.into());
            }
            let message = if self.kind == DataKind::WebRtc {
                match tokio::time::timeout(
                    Duration::from_secs(self.stall_seconds),
                    self.link.recv(),
                )
                .await
                {
                    Ok(message) => message,
                    Err(_) => {
                        return Err(SessionError::Stalled {
                            offset: offset.saturating_add(written),
                            upload_id: None,
                        });
                    }
                }
            } else {
                self.link.recv().await
            };
            match message {
                LinkMessage::Binary(data) => {
                    let take = expected
                        .map(|expected| data.len().min(expected.saturating_sub(written) as usize))
                        .unwrap_or(data.len());
                    writer
                        .write_all(&data[..take])
                        .await
                        .map_err(crate::fsops::io_error)?;
                    written = written.saturating_add(take as u64);
                    window_bytes = window_bytes.saturating_add(take as u64);
                    if take < data.len() {
                        break;
                    }
                    on_bytes(written);
                    if self.kind == DataKind::WebRtc
                        && window_start.elapsed() >= Duration::from_secs(4)
                    {
                        let seconds = window_start.elapsed().as_secs_f64().max(0.001);
                        if (window_bytes as f64) / seconds < self.min_bytes_per_second {
                            return Err(SessionError::Stalled {
                                offset: written,
                                upload_id: None,
                            });
                        }
                        window_start = std::time::Instant::now();
                        window_bytes = 0;
                    }
                }
                LinkMessage::Text(text) => {
                    let value = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
                    match value.get("type").and_then(Value::as_str) {
                        Some("end") => break,
                        Some("error") => return Err(peer_error(&value).into()),
                        _ => {}
                    }
                }
                LinkMessage::Closed => return Err(AppError::RemoteOffline.into()),
            }
        }
        writer.flush().await.map_err(crate::fsops::io_error)?;
        if let Some(expected) = expected
            && written != expected
        {
            return Err(AppError::RemoteOffline.into());
        }
        // Consume the trailing `end` frame so the next operation on this
        // reusable connection starts at a message boundary.
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match self.link.recv().await {
                    LinkMessage::Text(text) => {
                        let value = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
                        if value.get("type").and_then(Value::as_str) == Some("end") {
                            break;
                        }
                    }
                    LinkMessage::Closed => break,
                    LinkMessage::Binary(_) => {}
                }
            }
        })
        .await;
        Ok(offset.saturating_add(written))
    }

    /// Send a throwaway byte stream and measure how fast the peer accepts it.
    /// Used to detect UDP shaping where ICE still reports a healthy connection.
    pub async fn probe_upload(&mut self, bytes: u64) -> Result<f64, AppError> {
        if bytes == 0 {
            return Ok(0.0);
        }
        let started = std::time::Instant::now();
        self.link
            .send_text(json!({ "type": "probe_upload", "bytes": bytes }).to_string())
            .await?;
        let zero = vec![0_u8; CHUNK];
        let mut remaining = bytes;
        while remaining > 0 {
            let take = remaining.min(CHUNK as u64) as usize;
            self.link
                .send_binary(Bytes::copy_from_slice(&zero[..take]))
                .await?;
            remaining -= take as u64;
        }
        let done = next_control(self.link.as_mut()).await?;
        if done.get("type").and_then(Value::as_str) != Some("probe_done") {
            return Err(transport_error("probe was not acknowledged"));
        }
        let seconds = started.elapsed().as_secs_f64().max(0.001);
        Ok((bytes as f64 / 1_048_576.0) / seconds)
    }

    /// Receive a throwaway byte stream and measure the peer's send rate.
    pub async fn probe_download(&mut self, bytes: u64) -> Result<f64, AppError> {
        if bytes == 0 {
            return Ok(0.0);
        }
        let started = std::time::Instant::now();
        self.link
            .send_text(json!({ "type": "probe_download", "bytes": bytes }).to_string())
            .await?;
        let mut received = 0_u64;
        while received < bytes {
            match tokio::time::timeout(PROBE_TIMEOUT, self.link.recv()).await {
                Ok(LinkMessage::Binary(data)) => {
                    received = received.saturating_add(data.len() as u64);
                }
                Ok(LinkMessage::Text(text)) => {
                    let value = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
                    if value.get("type").and_then(Value::as_str) == Some("error") {
                        return Err(peer_error(&value));
                    }
                }
                Ok(LinkMessage::Closed) | Err(_) => return Err(AppError::RemoteOffline),
            }
        }
        let done = next_control(self.link.as_mut()).await?;
        if done.get("type").and_then(Value::as_str) != Some("probe_done") {
            return Err(transport_error("probe was not acknowledged"));
        }
        let seconds = started.elapsed().as_secs_f64().max(0.001);
        Ok((bytes as f64 / 1_048_576.0) / seconds)
    }

    async fn send_zeroes(&mut self, bytes: u64) -> Result<(), AppError> {
        let zero = [0_u8; CHUNK];
        let mut remaining = bytes;
        while remaining > 0 {
            let take = remaining.min(CHUNK as u64) as usize;
            self.link
                .send_binary(Bytes::copy_from_slice(&zero[..take]))
                .await?;
            remaining -= take as u64;
        }
        Ok(())
    }

    /// Measure two consecutive goodput windows after discarding a warm-up
    /// prefix. The comparison needs stable samples, not the short burst that a
    /// freshly opened SCTP association can deliver.
    pub async fn probe_upload_windows(
        &mut self,
        warmup: u64,
        window: u64,
    ) -> Result<[f64; 2], AppError> {
        if window == 0 {
            return Ok([0.0, 0.0]);
        }
        let total = warmup.saturating_add(window.saturating_mul(2));
        self.link
            .send_text(json!({ "type": "probe_upload", "bytes": total }).to_string())
            .await?;
        self.send_zeroes(warmup).await?;
        let mut rates = [0.0_f64; 2];
        for rate in &mut rates {
            let started = std::time::Instant::now();
            self.send_zeroes(window).await?;
            let seconds = started.elapsed().as_secs_f64().max(0.001);
            *rate = (window as f64 / 1_048_576.0) / seconds;
        }
        let done = next_control(self.link.as_mut()).await?;
        if done.get("type").and_then(Value::as_str) != Some("probe_done") {
            return Err(transport_error("probe was not acknowledged"));
        }
        Ok(rates)
    }

    /// Upload probe that measures arrival goodput at the receiving peer. The
    /// sender's local enqueue rate is meaningless once a 16 MiB SCTP send
    /// buffer can absorb the whole probe; the peer reports the two window
    /// rates instead.
    pub async fn probe_upload_windows_rx(
        &mut self,
        warmup: u64,
        window: u64,
    ) -> Result<[f64; 2], AppError> {
        if window == 0 {
            return Ok([0.0, 0.0]);
        }
        let total = warmup.saturating_add(window.saturating_mul(2));
        self.link
            .send_text(
                json!({
                    "type": "probe_upload",
                    "bytes": total,
                    "warmup": warmup,
                    "window": window,
                    "rx": true,
                })
                .to_string(),
            )
            .await?;
        self.send_zeroes(total).await?;
        let result = next_control(self.link.as_mut()).await?;
        if result.get("type").and_then(Value::as_str) != Some("probe_result") {
            return Err(transport_error("probe result missing"));
        }
        let rates = result
            .get("rates")
            .and_then(Value::as_array)
            .ok_or_else(|| transport_error("probe result has no rates"))?;
        if rates.len() != 2 {
            return Err(transport_error("probe result has wrong window count"));
        }
        let mut output = [0.0_f64; 2];
        for (slot, value) in output.iter_mut().zip(rates) {
            *slot = value
                .as_f64()
                .ok_or_else(|| transport_error("probe rate is not a number"))?;
        }
        Ok(output)
    }

    /// Download counterpart of `probe_upload_windows`.
    pub async fn probe_download_windows(
        &mut self,
        warmup: u64,
        window: u64,
    ) -> Result<[f64; 2], AppError> {
        if window == 0 {
            return Ok([0.0, 0.0]);
        }
        let total = warmup.saturating_add(window.saturating_mul(2));
        self.link
            .send_text(json!({ "type": "probe_download", "bytes": total }).to_string())
            .await?;
        let mut pending: Option<Bytes> = None;
        let mut remaining = warmup;
        while remaining > 0 {
            let take = probe_recv(self.link.as_mut(), &mut pending, remaining as usize).await?;
            remaining -= take as u64;
        }
        let mut rates = [0.0_f64; 2];
        for rate in &mut rates {
            let started = std::time::Instant::now();
            let mut got = 0_u64;
            while got < window {
                let take =
                    probe_recv(self.link.as_mut(), &mut pending, (window - got) as usize).await?;
                got += take as u64;
            }
            let seconds = started.elapsed().as_secs_f64().max(0.001);
            *rate = (window as f64 / 1_048_576.0) / seconds;
        }
        let done = next_control(self.link.as_mut()).await?;
        if done.get("type").and_then(Value::as_str) != Some("probe_done") {
            return Err(transport_error("probe was not acknowledged"));
        }
        Ok(rates)
    }

    async fn begin_write(
        &mut self,
        dir: &str,
        filename: &str,
        total_size: u64,
        mtime: Option<i64>,
        resume: Option<(&str, u64)>,
    ) -> Result<(String, u64), SessionError> {
        let dir = scoped(&self.prefix, dir);
        let mut body = json!({
            "type": "write",
            "grant": self.grant,
            "dir": dir,
            "filename": filename,
            "total_size": total_size,
            "mtime": mtime,
        });
        if let Some((upload_id, offset)) = resume {
            body["upload_id"] = Value::String(upload_id.to_owned());
            body["offset"] = Value::from(offset);
        }
        self.link.send_text(body.to_string()).await?;
        let ready = next_control(self.link.as_mut()).await?;
        match ready.get("type").and_then(Value::as_str) {
            Some("ready") => {}
            Some("error") => return Err(peer_error(&ready).into()),
            _ => return Err(transport_error("unexpected peer data response").into()),
        }
        let upload_id = ready
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| transport_error("peer returned no upload id"))?
            .to_owned();
        let offset = ready.get("offset").and_then(Value::as_u64).unwrap_or(0);
        Ok((upload_id, offset))
    }

    async fn send_upload_body<R>(
        &mut self,
        mut offset: u64,
        upload_id: String,
        total_size: u64,
        reader: &mut R,
        cancel: &tokio_util::sync::CancellationToken,
        on_sent: &mut (dyn FnMut(u64) + Send),
    ) -> Result<u64, SessionError>
    where
        R: AsyncRead + Unpin + Send,
    {
        let mut window_start = std::time::Instant::now();
        let mut window_bytes = 0_u64;
        let mut buffer = vec![0_u8; CHUNK];
        loop {
            if cancel.is_cancelled() {
                return Err(AppError::Cancelled.into());
            }
            let read = reader
                .read(&mut buffer)
                .await
                .map_err(crate::fsops::io_error)?;
            if read == 0 {
                break;
            }
            offset = offset.saturating_add(read as u64);
            if offset > total_size {
                return Err(AppError::bad_request("source grew during transfer").into());
            }
            let send = self
                .link
                .send_binary(Bytes::copy_from_slice(&buffer[..read]));
            let result = if self.kind == DataKind::WebRtc {
                tokio::time::timeout(Duration::from_secs(self.stall_seconds), send).await
            } else {
                Ok(send.await)
            };
            match result {
                Ok(Ok(())) => {}
                Ok(Err(error)) => return Err(error.into()),
                Err(_) => {
                    return Err(SessionError::Stalled {
                        offset: offset.saturating_sub(read as u64),
                        upload_id: Some(upload_id),
                    });
                }
            }
            window_bytes = window_bytes.saturating_add(read as u64);
            on_sent(offset);
            if self.kind == DataKind::WebRtc && window_start.elapsed() >= Duration::from_secs(4) {
                let seconds = window_start.elapsed().as_secs_f64().max(0.001);
                if (window_bytes as f64) / seconds < self.min_bytes_per_second {
                    return Err(SessionError::Stalled {
                        offset,
                        upload_id: Some(upload_id),
                    });
                }
                window_start = std::time::Instant::now();
                window_bytes = 0;
            }
        }
        if offset != total_size {
            return Err(AppError::bad_request("source changed during transfer").into());
        }
        self.link
            .send_text(json!({ "type": "end" }).to_string())
            .await?;
        let complete = next_control(self.link.as_mut()).await?;
        match complete.get("type").and_then(Value::as_str) {
            Some("complete") => Ok(offset),
            Some("error") => Err(peer_error(&complete).into()),
            _ => Err(transport_error("unexpected peer data response").into()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn upload_from<R>(
        &mut self,
        dir: &str,
        filename: &str,
        total_size: u64,
        mtime: Option<i64>,
        resume: Option<(&str, u64)>,
        reader: &mut R,
        cancel: &tokio_util::sync::CancellationToken,
        on_sent: &mut (dyn FnMut(u64) + Send),
    ) -> Result<u64, SessionError>
    where
        R: AsyncRead + Unpin + Send,
    {
        let (upload_id, offset) = self
            .begin_write(dir, filename, total_size, mtime, resume)
            .await?;
        self.send_upload_body(offset, upload_id, total_size, reader, cancel, on_sent)
            .await
    }

    /// Like `upload_from`, but lets the peer's stored offset reposition a
    /// seekable source. This is used when an RTC upload is resumed over WS and
    /// the server accepted fewer bytes than the client had queued.
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_from_seekable<R>(
        &mut self,
        dir: &str,
        filename: &str,
        total_size: u64,
        mtime: Option<i64>,
        resume: Option<(&str, u64)>,
        reader: &mut R,
        cancel: &tokio_util::sync::CancellationToken,
        on_sent: &mut (dyn FnMut(u64) + Send),
    ) -> Result<u64, SessionError>
    where
        R: AsyncRead + AsyncSeek + Unpin + Send,
    {
        let (upload_id, offset) = self
            .begin_write(dir, filename, total_size, mtime, resume)
            .await?;
        reader
            .seek(tokio::io::SeekFrom::Start(offset))
            .await
            .map_err(crate::fsops::io_error)?;
        self.send_upload_body(offset, upload_id, total_size, reader, cancel, on_sent)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_ws_data_urls() {
        assert_eq!(
            data_url("https://files.example.com/", 7).as_deref(),
            Some("wss://files.example.com/api/federation/v1/data?grant=7")
        );
        assert_eq!(
            data_url("http://192.0.2.1:8080", 3).as_deref(),
            Some("ws://192.0.2.1:8080/api/federation/v1/data?grant=3")
        );
        assert!(data_url("ftp://example.com", 1).is_none());
    }
}
