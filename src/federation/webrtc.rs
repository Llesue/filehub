//! Direct WebRTC data channel between two instances.
//!
//! The current implementation uses the immediate peer's `/rtc` endpoint for
//! signaling (offer, answer, non-trickle ICE) and then runs the exact same
//! data protocol as the WebSocket tunnel over an SCTP data channel. STUN is
//! optional: with no server configured, host candidates still connect peers on
//! the same LAN or with public addresses.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::peer_connection::{
    MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
    RTCConfigurationBuilder, RTCIceGatheringState, RTCIceServer, RTCPeerConnectionState,
    RTCSessionDescription, Registry, register_default_interceptors,
};

use crate::error::AppError;

use super::data::{DataLink, LinkMessage};

pub const CAPABILITY: &str = "webrtc";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const SIGNAL_TIMEOUT: Duration = Duration::from_secs(15);

struct Handler {
    channels: mpsc::UnboundedSender<Arc<dyn DataChannel>>,
    gathering: mpsc::UnboundedSender<()>,
}

#[async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            let _ = self.gathering.send(());
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        tracing::debug!(%state, "webrtc peer state");
    }

    async fn on_data_channel(&self, channel: Arc<dyn DataChannel>) {
        let _ = self.channels.send(channel);
    }
}

pub struct RtcPeer {
    pc: Arc<dyn PeerConnection>,
    channels: mpsc::UnboundedReceiver<Arc<dyn DataChannel>>,
    gathering: mpsc::UnboundedReceiver<()>,
}

impl RtcPeer {
    pub async fn new(stun_servers: &[String]) -> Result<Self, AppError> {
        let mut media_engine = MediaEngine::default();
        media_engine
            .register_default_codecs()
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
        let registry = register_default_interceptors(Registry::new(), &mut media_engine)
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
        let ice_servers = stun_servers
            .iter()
            .filter(|url| !url.is_empty())
            .map(|url| RTCIceServer {
                urls: vec![url.clone()],
                ..Default::default()
            })
            .collect::<Vec<_>>();
        let config = RTCConfigurationBuilder::new()
            .with_ice_servers(ice_servers)
            .build();
        let (channel_tx, channel_rx) = mpsc::unbounded_channel();
        let (gather_tx, gather_rx) = mpsc::unbounded_channel();
        let handler = Arc::new(Handler {
            channels: channel_tx,
            gathering: gather_tx,
        });
        let pc = PeerConnectionBuilder::new()
            .with_configuration(config)
            .with_media_engine(media_engine)
            .with_interceptor_registry(registry)
            .with_handler(handler)
            .with_udp_addrs(vec!["0.0.0.0:0".to_owned(), "[::]:0".to_owned()])
            .with_data_channel_send_buffer_limit(16 * 1024 * 1024)
            .build()
            .await
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
        let pc: Arc<dyn PeerConnection> = Arc::new(pc);
        Ok(Self {
            pc,
            channels: channel_rx,
            gathering: gather_rx,
        })
    }

    async fn wait_gathering(&mut self) {
        let _ = tokio::time::timeout(CONNECT_TIMEOUT, self.gathering.recv()).await;
    }

    pub async fn create_offer(&mut self) -> Result<Value, AppError> {
        let offer = self
            .pc
            .create_offer(None)
            .await
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
        self.pc
            .set_local_description(offer)
            .await
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
        self.wait_gathering().await;
        let local = self
            .pc
            .local_description()
            .await
            .ok_or_else(|| AppError::internal(anyhow::anyhow!("webrtc produced no offer")))?;
        serde_json::to_value(local).map_err(|error| AppError::internal(anyhow::anyhow!(error)))
    }

    pub async fn accept_offer(&mut self, offer: &Value) -> Result<Value, AppError> {
        let offer: RTCSessionDescription = serde_json::from_value(offer.clone())
            .map_err(|_| AppError::bad_request("invalid webrtc offer"))?;
        self.pc
            .set_remote_description(offer)
            .await
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
        let answer = self
            .pc
            .create_answer(None)
            .await
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
        self.pc
            .set_local_description(answer)
            .await
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
        self.wait_gathering().await;
        let local = self
            .pc
            .local_description()
            .await
            .ok_or_else(|| AppError::internal(anyhow::anyhow!("webrtc produced no answer")))?;
        serde_json::to_value(local).map_err(|error| AppError::internal(anyhow::anyhow!(error)))
    }

    pub async fn apply_answer(&self, answer: &Value) -> Result<(), AppError> {
        let answer: RTCSessionDescription = serde_json::from_value(answer.clone())
            .map_err(|_| AppError::bad_request("invalid webrtc answer"))?;
        self.pc
            .set_remote_description(answer)
            .await
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))
    }

    pub async fn create_channel(&self, label: &str) -> Result<RtcLink, AppError> {
        let channel = self
            .pc
            .create_data_channel(label, None)
            .await
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
        Ok(RtcLink::spawn(channel))
    }

    pub async fn next_channel(&mut self) -> Result<RtcLink, AppError> {
        let channel = tokio::time::timeout(OPEN_TIMEOUT, self.channels.recv())
            .await
            .map_err(|_| AppError::RemoteTimeout)?
            .ok_or_else(|| AppError::RemoteOffline)?;
        Ok(RtcLink::spawn(channel))
    }

    pub async fn close(&self) {
        let _ = self.pc.close().await;
    }
}

impl Drop for RtcPeer {
    fn drop(&mut self) {
        let pc = Arc::clone(&self.pc);
        tokio::spawn(async move {
            let _ = pc.close().await;
        });
    }
}

/// A data channel plus the event pump that turns it into a `DataLink`.
pub struct RtcLink {
    channel: Arc<dyn DataChannel>,
    messages: mpsc::Receiver<LinkMessage>,
    opened: Option<oneshot::Receiver<()>>,
}

impl RtcLink {
    fn spawn(channel: Arc<dyn DataChannel>) -> Self {
        let (tx, rx) = mpsc::channel(8);
        let (open_tx, open_rx) = oneshot::channel();
        let pump = Arc::clone(&channel);
        tokio::spawn(async move {
            let mut open_tx = Some(open_tx);
            while let Some(event) = pump.poll().await {
                match event {
                    DataChannelEvent::OnOpen => {
                        if let Some(sender) = open_tx.take() {
                            let _ = sender.send(());
                        }
                    }
                    DataChannelEvent::OnMessage(message) => {
                        let item = if message.is_string {
                            String::from_utf8(message.data.to_vec())
                                .map(LinkMessage::Text)
                                .unwrap_or(LinkMessage::Closed)
                        } else {
                            LinkMessage::Binary(Bytes::from(message.data.to_vec()))
                        };
                        if tx.send(item).await.is_err() {
                            break;
                        }
                    }
                    DataChannelEvent::OnClose | DataChannelEvent::OnClosing => break,
                    _ => {}
                }
            }
            let _ = tx.send(LinkMessage::Closed).await;
        });
        Self {
            channel,
            messages: rx,
            opened: Some(open_rx),
        }
    }

    pub async fn wait_open(&mut self) -> Result<(), AppError> {
        let Some(opened) = self.opened.take() else {
            return Ok(());
        };
        tokio::time::timeout(OPEN_TIMEOUT, opened)
            .await
            .map_err(|_| AppError::RemoteTimeout)?
            .map_err(|_| AppError::RemoteOffline)
    }
}

#[async_trait]
impl DataLink for RtcLink {
    async fn send_text(&mut self, text: String) -> Result<(), AppError> {
        self.channel
            .send_text(&text)
            .await
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))
    }

    async fn send_binary(&mut self, data: Bytes) -> Result<(), AppError> {
        self.channel
            .send(data.into())
            .await
            .map_err(|error| AppError::internal(anyhow::anyhow!(error)))
    }

    async fn recv(&mut self) -> LinkMessage {
        self.messages.recv().await.unwrap_or(LinkMessage::Closed)
    }
}

fn signaling_url(base: &str, grant: i64) -> Option<String> {
    let trimmed = base.trim_end_matches('/');
    let ws = trimmed
        .strip_prefix("https://")
        .map(|rest| format!("wss://{rest}"))
        .or_else(|| {
            trimmed
                .strip_prefix("http://")
                .map(|rest| format!("ws://{rest}"))
        })?;
    Some(format!("{ws}/api/federation/v1/rtc?grant={grant}"))
}

async fn signal_send(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    value: Value,
) -> Result<(), AppError> {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .map_err(|error| {
            tracing::debug!(%error, "webrtc signaling send failed");
            AppError::RemoteOffline
        })
}

async fn signal_recv(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Result<Value, AppError> {
    loop {
        let message = tokio::time::timeout(SIGNAL_TIMEOUT, socket.next())
            .await
            .map_err(|_| AppError::RemoteTimeout)?
            .ok_or_else(|| AppError::RemoteOffline)?;
        match message {
            Ok(Message::Text(text)) => {
                return serde_json::from_str::<Value>(&text)
                    .map_err(|_| AppError::bad_request("invalid webrtc signaling frame"));
            }
            Ok(Message::Ping(payload)) => {
                let _ = socket.send(Message::Pong(payload)).await;
            }
            Ok(Message::Pong(_)) => continue,
            Ok(Message::Close(_)) | Err(_) => return Err(AppError::RemoteOffline),
            _ => continue,
        }
    }
}

/// Create a direct data channel to the immediate peer. Returns `Ok(None)` when
/// the peer does not support WebRTC or negotiation fails, so callers can fall
/// back to the WebSocket tunnel without treating it as a job failure.
pub async fn connect(
    base: &str,
    token: &str,
    grant: i64,
    stun_servers: &[String],
) -> Result<Option<Box<dyn DataLink>>, AppError> {
    let url =
        signaling_url(base, grant).ok_or_else(|| AppError::bad_request("unsupported peer URL"))?;
    let mut request = url
        .into_client_request()
        .map_err(|_| AppError::bad_request("invalid webrtc URL"))?;
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {token}")
            .parse()
            .map_err(|_| AppError::TokenRevoked)?,
    );
    let mut socket =
        tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(request))
            .await
            .map_err(|_| AppError::RemoteTimeout)?
            .map(|(socket, _)| socket)
            .map_err(|error| {
                tracing::debug!(%error, "webrtc signaling connect failed");
                AppError::RemoteOffline
            })?;

    let mut peer = RtcPeer::new(stun_servers).await?;
    let mut link = peer.create_channel("filehub-data").await?;
    let offer = peer.create_offer().await?;
    signal_send(&mut socket, json!({ "type": "offer", "sdp": offer })).await?;
    let answer = signal_recv(&mut socket).await?;
    match answer.get("type").and_then(Value::as_str) {
        Some("answer") => {}
        Some("error") => return Ok(None),
        _ => return Ok(None),
    }
    let sdp = answer.get("sdp").cloned().unwrap_or(Value::Null);
    if peer.apply_answer(&sdp).await.is_err() {
        return Ok(None);
    }
    let _ = socket.close(None).await;
    if link.wait_open().await.is_err() {
        return Ok(None);
    }
    // `RtcLink::new` already waited for OnOpen; keep the value alive so the
    // data channel and peer connection outlive this function.
    let link_ptr: Box<dyn DataLink> = Box::new(RtcBridge { link, _pc: peer });
    Ok(Some(link_ptr))
}

/// Relay one SDP offer to a peer and return its answer. Used by public-share
/// signaling: the share instance keeps the delegated federation token, while
/// the browser gets only the negotiated data channel to the origin.
pub async fn relay_offer(
    base: &str,
    token: &str,
    grant: i64,
    offer: &Value,
) -> Result<Value, AppError> {
    let url =
        signaling_url(base, grant).ok_or_else(|| AppError::bad_request("unsupported peer URL"))?;
    let mut request = url
        .into_client_request()
        .map_err(|_| AppError::bad_request("invalid webrtc URL"))?;
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {token}")
            .parse()
            .map_err(|_| AppError::TokenRevoked)?,
    );
    let mut socket =
        tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(request))
            .await
            .map_err(|_| AppError::RemoteTimeout)?
            .map(|(socket, _)| socket)
            .map_err(|_| AppError::RemoteOffline)?;
    signal_send(&mut socket, json!({ "type": "offer", "sdp": offer })).await?;
    let answer = signal_recv(&mut socket).await?;
    let _ = socket.close(None).await;
    if answer.get("type").and_then(Value::as_str) == Some("error") {
        return Err(AppError::RemoteUnsupported);
    }
    if answer.get("type").and_then(Value::as_str) != Some("answer") {
        return Err(AppError::RemoteOffline);
    }
    Ok(answer)
}

/// Keep the peer connection alive for as long as the data link exists.
struct RtcBridge {
    link: RtcLink,
    _pc: RtcPeer,
}

#[async_trait]
impl DataLink for RtcBridge {
    async fn send_text(&mut self, text: String) -> Result<(), AppError> {
        self.link.send_text(text).await
    }

    async fn send_binary(&mut self, data: Bytes) -> Result<(), AppError> {
        self.link.send_binary(data).await
    }

    async fn recv(&mut self) -> LinkMessage {
        self.link.recv().await
    }
}
