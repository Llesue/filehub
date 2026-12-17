//! Pinned-IP WebSocket client for federation signaling/presence/data links.
//!
//! The URL and TLS server name stay unchanged, but the TCP connection is made
//! to the exact IP returned by the SSRF validator so a DNS answer cannot change
//! between validation and connect (DNS rebinding).

use std::net::SocketAddr;

use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Response;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::federation::ssrf::{self, SsrfError};

pub type PinnedSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Debug)]
pub enum PinnedError {
    InvalidUrl,
    Blocked(SsrfError),
    Connect(std::io::Error),
    Handshake(WsError),
}

impl std::fmt::Display for PinnedError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidUrl => write!(formatter, "invalid websocket URL"),
            Self::Blocked(error) => write!(formatter, "blocked address: {error:?}"),
            Self::Connect(error) => write!(formatter, "connect failed: {error}"),
            Self::Handshake(error) => write!(formatter, "handshake failed: {error}"),
        }
    }
}

fn as_http_url(url: &str) -> Option<String> {
    if let Some(rest) = url.strip_prefix("wss://") {
        Some(format!("https://{rest}"))
    } else if let Some(rest) = url.strip_prefix("ws://") {
        Some(format!("http://{rest}"))
    } else if url.starts_with("https://") || url.starts_with("http://") {
        Some(url.to_owned())
    } else {
        None
    }
}

pub async fn connect(
    url: &str,
    authorization: Option<&str>,
    allow_loopback: bool,
    allow_plaintext_lan: bool,
) -> Result<(PinnedSocket, Response), PinnedError> {
    let http_url = as_http_url(url).ok_or(PinnedError::InvalidUrl)?;
    let target = ssrf::resolve(&http_url, allow_loopback, allow_plaintext_lan)
        .await
        .map_err(PinnedError::Blocked)?;
    let normalized = ssrf::normalize_url(url);
    let mut request = normalized
        .into_client_request()
        .map_err(|_| PinnedError::InvalidUrl)?;
    if let Some(value) = authorization {
        request.headers_mut().insert(
            "authorization",
            value.parse().map_err(|_| PinnedError::InvalidUrl)?,
        );
    }
    let address = SocketAddr::new(target.ip, target.port);
    let stream = TcpStream::connect(address)
        .await
        .map_err(PinnedError::Connect)?;
    tokio_tungstenite::client_async_tls_with_config(request, stream, None, None)
        .await
        .map_err(PinnedError::Handshake)
}
