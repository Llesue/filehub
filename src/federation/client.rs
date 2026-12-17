use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use axum::http::{HeaderMap, header};
use reqwest::{RequestBuilder, StatusCode};
use serde_json::Value;

use crate::error::AppError;

#[derive(Debug, Clone)]
pub struct PeerError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl PeerError {
    pub fn transport(message: impl Into<String>) -> Self {
        Self {
            status: 0,
            code: "PEER_UNREACHABLE".to_owned(),
            message: message.into(),
        }
    }

    pub fn into_app(self) -> AppError {
        match self.code.as_str() {
            "TOKEN_REVOKED" | "TOKEN_EXPIRED" => AppError::RemoteTokenInvalid,
            "GRANT_REVOKED" => AppError::RemoteGrantRevoked,
            "PEER_TIMEOUT" => AppError::RemoteTimeout,
            "REMOTE_ROOT_UNSUPPORTED" => AppError::RemoteUnsupported,
            "REMOTE_OFFLINE" => AppError::RemoteOffline,
            _ => match self.status {
                0 => AppError::RemoteOffline,
                401 => AppError::RemoteTokenInvalid,
                403 => AppError::Forbidden,
                404 => AppError::NotFound,
                409 => AppError::Conflict(self.message),
                412 => AppError::PreconditionFailed,
                429 => AppError::TooManyRequests,
                500..=504 => AppError::RemoteOffline,
                _ => AppError::internal(anyhow::anyhow!(self.message)),
            },
        }
    }
}

async fn peer_error(response: reqwest::Response) -> PeerError {
    let status = response.status();
    let body = response.bytes().await.unwrap_or_default();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    PeerError {
        status: status.as_u16(),
        code: body
            .pointer("/error/code")
            .and_then(Value::as_str)
            .unwrap_or("PEER_ERROR")
            .to_owned(),
        message: body
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("peer request failed")
            .to_owned(),
    }
}

pub struct PeerClient {
    base: String,
    token: Option<String>,
    http: reqwest::Client,
    /// Streaming client: no total request timeout, only an idle timeout, so a
    /// multi-gigabyte download is not killed at 30s/600s while it is making
    /// progress. A stalled connection still fails after `read_timeout`.
    stream: reqwest::Client,
}

/// Parameters for a peer search. Kept as a separate struct so the mounting
/// side can pass every filter through without a long argument list.
#[derive(Debug, Default)]
pub struct PeerSearch<'a> {
    pub query: &'a str,
    pub limit: usize,
    pub cursor: Option<&'a str>,
    pub path: Option<&'a str>,
    pub kind: Option<&'a str>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    pub modified_after: Option<i64>,
    pub modified_before: Option<i64>,
    pub is_dir: Option<bool>,
}

impl PeerClient {
    pub fn new(
        base_url: &str,
        host: &str,
        ip: IpAddr,
        port: u16,
        token: Option<&str>,
        timeout_secs: u64,
    ) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(timeout_secs.max(1)))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("FileHub")
            .resolve(host, SocketAddr::new(ip, port))
            .build()?;
        let stream = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(180))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("FileHub")
            .resolve(host, SocketAddr::new(ip, port))
            .build()?;
        Ok(Self {
            base: crate::federation::ssrf::normalize_url(base_url)
                .trim_end_matches('/')
                .to_owned(),
            token: token.map(str::to_owned),
            http,
            stream,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}/api/federation/v1{path}", self.base)
    }

    fn auth(&self, request: RequestBuilder) -> RequestBuilder {
        match &self.token {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
    }

    async fn json(&self, request: RequestBuilder) -> Result<Value, PeerError> {
        let response = request
            .send()
            .await
            .map_err(|error| PeerError::transport(error.to_string()))?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(|error| PeerError {
            // A body read failure after a successful status means the
            // connection broke mid-response: treat it as transport-level.
            status: if status.is_success() {
                0
            } else {
                status.as_u16()
            },
            code: "PEER_ERROR".to_owned(),
            message: error.to_string(),
        })?;
        if status.is_success() {
            return Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null));
        }
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Err(PeerError {
            status: status.as_u16(),
            code: body
                .pointer("/error/code")
                .and_then(Value::as_str)
                .unwrap_or("PEER_ERROR")
                .to_owned(),
            message: body
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("peer request failed")
                .to_owned(),
        })
    }

    pub async fn info(&self) -> Result<Value, PeerError> {
        self.json(self.http.get(self.endpoint("/info"))).await
    }

    pub async fn avatar(&self, grant: i64) -> Result<reqwest::Response, PeerError> {
        let response = self
            .auth(self.http.get(self.endpoint("/avatar")))
            .query(&[("grant", grant.to_string())])
            .send()
            .await
            .map_err(|error| PeerError {
                status: 0,
                code: "PEER_UNREACHABLE".to_owned(),
                message: error.to_string(),
            })?;
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status();
        let body = response.bytes().await.unwrap_or_default();
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        Err(PeerError {
            status: status.as_u16(),
            code: body
                .pointer("/error/code")
                .and_then(Value::as_str)
                .unwrap_or("PEER_ERROR")
                .to_owned(),
            message: body
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("peer avatar failed")
                .to_owned(),
        })
    }

    pub async fn grants(&self) -> Result<Value, PeerError> {
        self.json(self.auth(self.http.get(self.endpoint("/grants"))))
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn list(
        &self,
        grant: i64,
        path: &str,
        cursor: Option<&str>,
        limit: usize,
        sort: &str,
        order: &str,
    ) -> Result<Value, PeerError> {
        let mut query = vec![
            ("grant".to_owned(), grant.to_string()),
            ("path".to_owned(), path.to_owned()),
            ("limit".to_owned(), limit.to_string()),
            ("sort".to_owned(), sort.to_owned()),
            ("order".to_owned(), order.to_owned()),
        ];
        if let Some(cursor) = cursor {
            query.push(("cursor".to_owned(), cursor.to_owned()));
        }
        self.json(
            self.auth(self.http.get(self.endpoint("/list")))
                .query(&query),
        )
        .await
    }

    pub async fn stat(&self, grant: i64, path: &str) -> Result<Value, PeerError> {
        self.json(
            self.auth(self.http.get(self.endpoint("/stat")))
                .query(&[("grant", grant.to_string()), ("path", path.to_owned())]),
        )
        .await
    }

    pub async fn download(
        &self,
        grant: i64,
        path: &str,
        inline: bool,
        headers: &HeaderMap,
    ) -> Result<reqwest::Response, PeerError> {
        let mut request = self
            .auth(self.stream.get(self.endpoint("/download")))
            .query(&[
                ("grant", grant.to_string()),
                ("path", path.to_owned()),
                ("inline", if inline { "1" } else { "0" }.to_owned()),
            ]);
        if let Some(range) = headers.get(header::RANGE) {
            request = request.header(header::RANGE, range);
        }
        if let Some(etag) = headers.get(header::IF_NONE_MATCH) {
            request = request.header(header::IF_NONE_MATCH, etag);
        }
        let response = request.send().await.map_err(|error| PeerError {
            status: 0,
            code: "PEER_UNREACHABLE".to_owned(),
            message: error.to_string(),
        })?;
        let status = response.status();
        if status.is_success()
            || status == StatusCode::NOT_MODIFIED
            || status == StatusCode::RANGE_NOT_SATISFIABLE
        {
            return Ok(response);
        }
        let body = response.bytes().await.unwrap_or_default();
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        Err(PeerError {
            status: status.as_u16(),
            code: body
                .pointer("/error/code")
                .and_then(Value::as_str)
                .unwrap_or("PEER_ERROR")
                .to_owned(),
            message: body
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("peer download failed")
                .to_owned(),
        })
    }

    pub async fn read_bytes(
        &self,
        grant: i64,
        path: &str,
        max: u64,
    ) -> Result<(Vec<u8>, String), PeerError> {
        let response = self.download(grant, path, true, &HeaderMap::new()).await?;
        if response.content_length().is_some_and(|length| length > max) {
            return Err(PeerError {
                status: 413,
                code: "TOO_LARGE".to_owned(),
                message: "file exceeds the editor size limit".to_owned(),
            });
        }
        let etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let bytes = response.bytes().await.map_err(|error| PeerError {
            status: 0,
            code: "PEER_ERROR".to_owned(),
            message: error.to_string(),
        })?;
        if bytes.len() as u64 > max {
            return Err(PeerError {
                status: 413,
                code: "TOO_LARGE".to_owned(),
                message: "file exceeds the editor size limit".to_owned(),
            });
        }
        Ok((bytes.to_vec(), etag))
    }

    pub async fn search(
        &self,
        grant: i64,
        params: PeerSearch<'_>,
        timeout_secs: u64,
    ) -> Result<Value, PeerError> {
        let mut parameters = vec![
            ("grant".to_owned(), grant.to_string()),
            ("q".to_owned(), params.query.to_owned()),
            ("limit".to_owned(), params.limit.to_string()),
        ];
        if let Some(cursor) = params.cursor.filter(|value| !value.is_empty()) {
            parameters.push(("cursor".to_owned(), cursor.to_owned()));
        }
        if let Some(path) = params.path {
            parameters.push(("path".to_owned(), path.to_owned()));
        }
        if let Some(kind) = params.kind {
            parameters.push(("kind".to_owned(), kind.to_owned()));
        }
        if let Some(min_size) = params.min_size {
            parameters.push(("min_size".to_owned(), min_size.to_string()));
        }
        if let Some(max_size) = params.max_size {
            parameters.push(("max_size".to_owned(), max_size.to_string()));
        }
        if let Some(modified_after) = params.modified_after {
            parameters.push(("modified_after".to_owned(), modified_after.to_string()));
        }
        if let Some(modified_before) = params.modified_before {
            parameters.push(("modified_before".to_owned(), modified_before.to_string()));
        }
        if let Some(is_dir) = params.is_dir {
            parameters.push(("is_dir".to_owned(), is_dir.to_string()));
        }
        self.json(
            self.auth(
                self.http
                    .get(self.endpoint("/search"))
                    .timeout(Duration::from_secs(timeout_secs.max(1))),
            )
            .query(&parameters),
        )
        .await
    }

    pub async fn thumb_warm(
        &self,
        grant: i64,
        paths: &[String],
        width: u32,
    ) -> Result<Value, PeerError> {
        self.json(
            self.auth(self.http.post(self.endpoint("/thumb-warm")))
                .json(&serde_json::json!({
                    "grant": grant,
                    "paths": paths,
                    "width": width,
                })),
        )
        .await
    }

    pub async fn audio_info(&self, grant: i64, path: &str) -> Result<Value, PeerError> {
        self.json(
            self.auth(self.http.get(self.endpoint("/audio-info")))
                .query(&[("grant", grant.to_string()), ("path", path.to_owned())]),
        )
        .await
    }

    pub async fn zip(
        &self,
        grant: i64,
        paths: &[String],
        name: Option<&str>,
    ) -> Result<reqwest::Response, PeerError> {
        let response = self
            .auth(
                self.http
                    .post(self.endpoint("/zip"))
                    .timeout(Duration::from_secs(900)),
            )
            .json(&serde_json::json!({
                "grant": grant,
                "paths": paths,
                "name": name,
            }))
            .send()
            .await
            .map_err(|error| PeerError {
                status: 0,
                code: "PEER_UNREACHABLE".to_owned(),
                message: error.to_string(),
            })?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let body = response.bytes().await.unwrap_or_default();
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        Err(PeerError {
            status: status.as_u16(),
            code: body
                .pointer("/error/code")
                .and_then(Value::as_str)
                .unwrap_or("PEER_ERROR")
                .to_owned(),
            message: body
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("peer zip failed")
                .to_owned(),
        })
    }

    pub async fn archive_zip(
        &self,
        grant: i64,
        dir: &str,
        paths: &[String],
        name: &str,
    ) -> Result<Value, PeerError> {
        self.json(
            self.auth(
                self.http
                    .post(self.endpoint("/archive-zip"))
                    .timeout(Duration::from_secs(900)),
            )
            .json(&serde_json::json!({
                "grant": grant,
                "dir": dir,
                "paths": paths,
                "name": name,
            })),
        )
        .await
    }

    pub async fn unzip(
        &self,
        grant: i64,
        path: &str,
        target: Option<&str>,
    ) -> Result<Value, PeerError> {
        let mut body = serde_json::json!({ "grant": grant, "path": path });
        if let Some(target) = target {
            body["target"] = Value::String(target.to_owned());
        }
        self.json(
            self.auth(
                self.http
                    .post(self.endpoint("/unzip"))
                    .timeout(Duration::from_secs(600)),
            )
            .json(&body),
        )
        .await
    }

    pub async fn delegate(
        &self,
        grant: i64,
        path: &str,
        peer_instance: &str,
        ttl_seconds: i64,
        mode: &str,
    ) -> Result<Value, PeerError> {
        self.write(
            "POST",
            "/delegate",
            &serde_json::json!({
                "grant": grant,
                "path": path,
                "peer_instance": peer_instance,
                "ttl_seconds": ttl_seconds,
                "mode": mode,
            }),
        )
        .await
    }

    pub async fn direct_session(
        &self,
        grant: i64,
        peer_instance: &str,
        path: Option<&str>,
        mode: Option<&str>,
    ) -> Result<Value, PeerError> {
        self.write(
            "POST",
            "/direct-session",
            &serde_json::json!({
                "grant": grant,
                "peer_instance": peer_instance,
                "path": path,
                "mode": mode,
            }),
        )
        .await
    }

    pub async fn set_mtime(&self, grant: i64, path: &str, mtime: i64) -> Result<Value, PeerError> {
        self.write(
            "POST",
            "/set-mtime",
            &serde_json::json!({
                "grant": grant,
                "path": path,
                "mtime": mtime,
            }),
        )
        .await
    }

    pub async fn dir_size(&self, grant: i64, path: &str) -> Result<Value, PeerError> {
        self.json(
            self.auth(self.http.get(self.endpoint("/dir-size")))
                .query(&[("grant", grant.to_string()), ("path", path.to_owned())]),
        )
        .await
    }

    pub async fn thumb(
        &self,
        grant: i64,
        path: &str,
        width: u32,
        edge: u32,
        fit: &str,
        timeout_secs: u64,
    ) -> Result<reqwest::Response, PeerError> {
        let request = self
            .auth(
                self.http
                    .get(self.endpoint("/thumb"))
                    .timeout(Duration::from_secs(timeout_secs.max(1))),
            )
            .query(&[
                ("grant", grant.to_string()),
                ("path", path.to_owned()),
                ("w", width.to_string()),
                ("edge", edge.to_string()),
                ("fit", fit.to_owned()),
            ]);
        let response = request.send().await.map_err(|error| PeerError {
            status: 0,
            code: "PEER_UNREACHABLE".to_owned(),
            message: error.to_string(),
        })?;
        if response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED {
            return Ok(response);
        }
        let status = response.status();
        let body = response.bytes().await.unwrap_or_default();
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        Err(PeerError {
            status: status.as_u16(),
            code: body
                .pointer("/error/code")
                .and_then(Value::as_str)
                .unwrap_or("PEER_ERROR")
                .to_owned(),
            message: body
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("peer thumbnail failed")
                .to_owned(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_upload(
        &self,
        grant: i64,
        dir: &str,
        filename: &str,
        total_size: i64,
        chunk_size: i64,
        if_match: Option<&str>,
        if_none_match: Option<&str>,
        mtime: Option<i64>,
    ) -> Result<Value, PeerError> {
        let mut body = serde_json::json!({
            "grant": grant,
            "dir": dir,
            "filename": filename,
            "total_size": total_size,
            "chunk_size": chunk_size,
        });
        if let Some(value) = if_match {
            body["if_match"] = Value::String(value.to_owned());
        }
        if let Some(value) = if_none_match {
            body["if_none_match"] = Value::String(value.to_owned());
        }
        if let Some(value) = mtime {
            body["mtime"] = Value::Number(value.into());
        }
        self.write("POST", "/uploads", &body).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_stream_upload(
        &self,
        grant: i64,
        dir: &str,
        filename: &str,
        total_size: i64,
        if_match: Option<&str>,
        if_none_match: Option<&str>,
        mtime: Option<i64>,
    ) -> Result<Value, PeerError> {
        let mut body = serde_json::json!({
            "grant": grant,
            "dir": dir,
            "filename": filename,
            "total_size": total_size,
            "stream": true,
        });
        if let Some(value) = if_match {
            body["if_match"] = Value::String(value.to_owned());
        }
        if let Some(value) = if_none_match {
            body["if_none_match"] = Value::String(value.to_owned());
        }
        if let Some(value) = mtime {
            body["mtime"] = Value::Number(value.into());
        }
        self.write("POST", "/uploads", &body).await
    }

    pub async fn patch_stream<S>(&self, id: &str, offset: u64, stream: S) -> Result<u64, PeerError>
    where
        S: futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send + 'static,
    {
        let request = self.auth(
            self.stream
                .patch(self.endpoint(&format!("/uploads/{id}")))
                .header("upload-offset", offset.to_string())
                .header("content-type", "application/offset+octet-stream")
                .header(
                    "idempotency-key",
                    format!("fh_{}", crate::auth::random_token(16)),
                )
                .body(reqwest::Body::wrap_stream(stream)),
        );
        let response = request.send().await.map_err(|error| PeerError {
            status: 0,
            code: if error.is_timeout() {
                "PEER_TIMEOUT"
            } else {
                "PEER_UNREACHABLE"
            }
            .to_owned(),
            message: error.to_string(),
        })?;
        if response.status().is_success() {
            return Ok(response
                .headers()
                .get("upload-offset")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse().ok())
                .unwrap_or(offset));
        }
        Err(peer_error(response).await)
    }

    pub async fn head_stream_upload(&self, id: &str) -> Result<(u64, u64), PeerError> {
        let response = self
            .auth(self.stream.head(self.endpoint(&format!("/uploads/{id}"))))
            .send()
            .await
            .map_err(|error| PeerError {
                status: 0,
                code: if error.is_timeout() {
                    "PEER_TIMEOUT"
                } else {
                    "PEER_UNREACHABLE"
                }
                .to_owned(),
                message: error.to_string(),
            })?;
        if !response.status().is_success() {
            return Err(peer_error(response).await);
        }
        let offset = response
            .headers()
            .get("upload-offset")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let length = response
            .headers()
            .get("upload-length")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        Ok((offset, length))
    }

    pub async fn upload_status(&self, id: &str) -> Result<Value, PeerError> {
        self.json(self.auth(self.http.get(self.endpoint(&format!("/uploads/{id}")))))
            .await
    }

    pub async fn put_chunk(&self, id: &str, index: u32, body: Vec<u8>) -> Result<(), PeerError> {
        // A chained upload waits for the next hop to store the chunk, so a
        // slow link can easily need more than the default request timeout.
        // The peer tracks chunk indices, so retrying is safe and idempotent.
        let mut last = None;
        for attempt in 0..3_u32 {
            let request = self
                .auth(
                    self.http
                        .put(self.endpoint(&format!("/uploads/{id}/chunks/{index}")))
                        .timeout(Duration::from_secs(120)),
                )
                .header(
                    "idempotency-key",
                    format!("fh_{}", crate::auth::random_token(16)),
                )
                .body(body.clone());
            match request.send().await {
                Ok(response) if response.status().is_success() => return Ok(()),
                Ok(response) => {
                    let status = response.status();
                    let payload = response.bytes().await.unwrap_or_default();
                    let payload: Value = serde_json::from_slice(&payload).unwrap_or(Value::Null);
                    let error = PeerError {
                        status: status.as_u16(),
                        code: payload
                            .pointer("/error/code")
                            .and_then(Value::as_str)
                            .unwrap_or("PEER_ERROR")
                            .to_owned(),
                        message: payload
                            .pointer("/error/message")
                            .and_then(Value::as_str)
                            .unwrap_or("peer chunk upload failed")
                            .to_owned(),
                    };
                    if !(status.is_server_error() || status.as_u16() == 429) || attempt >= 2 {
                        return Err(error);
                    }
                    last = Some(error);
                }
                Err(error) => {
                    let timed_out = error.is_timeout();
                    last = Some(PeerError {
                        status: 0,
                        code: if timed_out {
                            "PEER_TIMEOUT"
                        } else {
                            "PEER_UNREACHABLE"
                        }
                        .to_owned(),
                        message: error.to_string(),
                    });
                    if attempt >= 2 {
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(300 * u64::from(attempt + 1))).await;
        }
        Err(last.unwrap_or_else(|| PeerError::transport("chunk upload failed")))
    }

    pub async fn complete_upload(&self, id: &str) -> Result<Value, PeerError> {
        self.write(
            "POST",
            &format!("/uploads/{id}/complete"),
            &serde_json::json!({}),
        )
        .await
    }

    pub async fn cancel_upload(&self, id: &str) -> Result<(), PeerError> {
        let response = self
            .auth(self.http.delete(self.endpoint(&format!("/uploads/{id}"))))
            .send()
            .await
            .map_err(|error| PeerError {
                status: 0,
                code: "PEER_UNREACHABLE".to_owned(),
                message: error.to_string(),
            })?;
        if response.status().is_success() {
            return Ok(());
        }
        Err(PeerError {
            status: response.status().as_u16(),
            code: "PEER_ERROR".to_owned(),
            message: "peer cancel upload failed".to_owned(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn write(&self, method: &str, path: &str, body: &Value) -> Result<Value, PeerError> {
        let key = format!("fh_{}", crate::auth::random_token(16));
        let request = match method {
            "POST" => self.http.post(self.endpoint(path)),
            "PUT" => self.http.put(self.endpoint(path)),
            "DELETE" => self.http.delete(self.endpoint(path)),
            _ => self.http.post(self.endpoint(path)),
        };
        self.json(self.auth(request).header("idempotency-key", key).json(body))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeouts_are_not_reported_as_offline() {
        let timeout = PeerError {
            status: 0,
            code: "PEER_TIMEOUT".to_owned(),
            message: "operation timed out".to_owned(),
        };
        assert!(matches!(timeout.into_app(), AppError::RemoteTimeout));
    }

    #[test]
    fn peer_auth_failures_stay_remote() {
        let unauthorized = PeerError {
            status: 401,
            code: "PEER_ERROR".to_owned(),
            message: "no".to_owned(),
        };
        assert!(matches!(
            unauthorized.into_app(),
            AppError::RemoteTokenInvalid
        ));
        let revoked = PeerError {
            status: 410,
            code: "TOKEN_REVOKED".to_owned(),
            message: "no".to_owned(),
        };
        assert!(matches!(revoked.into_app(), AppError::RemoteTokenInvalid));
        let grant = PeerError {
            status: 410,
            code: "GRANT_REVOKED".to_owned(),
            message: "no".to_owned(),
        };
        assert!(matches!(grant.into_app(), AppError::RemoteGrantRevoked));
    }

    #[test]
    fn transport_failures_are_remote_offline() {
        let refused = PeerError::transport("connection refused");
        assert!(matches!(refused.into_app(), AppError::RemoteOffline));
        let timeout = PeerError {
            status: 0,
            code: "PEER_ERROR".to_owned(),
            message: "operation timed out".to_owned(),
        };
        assert!(matches!(timeout.into_app(), AppError::RemoteOffline));
    }

    #[test]
    fn peer_http_errors_are_not_offline() {
        let not_found = PeerError {
            status: 404,
            code: "NOT_FOUND".to_owned(),
            message: "missing".to_owned(),
        };
        assert!(matches!(not_found.into_app(), AppError::NotFound));
        // A peer may use its own "unreachable" code in a real HTTP error
        // response; the HTTP status must win, not the code.
        let misleading = PeerError {
            status: 404,
            code: "PEER_UNREACHABLE".to_owned(),
            message: "missing".to_owned(),
        };
        assert!(matches!(misleading.into_app(), AppError::NotFound));
        let unsupported = PeerError {
            status: 403,
            code: "REMOTE_ROOT_UNSUPPORTED".to_owned(),
            message: "nested".to_owned(),
        };
        assert!(matches!(
            unsupported.into_app(),
            AppError::RemoteUnsupported
        ));
    }
}
