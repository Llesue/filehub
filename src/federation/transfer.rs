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

#[derive(Debug)]
struct Entry {
    relative: String,
    source: String,
    is_dir: bool,
    size: u64,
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
    if metadata.is_dir() {
        entries.push(Entry {
            relative: relative.to_owned(),
            source: source.to_owned(),
            is_dir: true,
            size: 0,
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
    if !is_dir {
        entries.push(Entry {
            relative: relative.to_owned(),
            source: path.to_owned(),
            is_dir: false,
            size: stat.get("size").and_then(Value::as_u64).unwrap_or(0),
        });
        return Ok(());
    }
    entries.push(Entry {
        relative: relative.to_owned(),
        source: path.to_owned(),
        is_dir: true,
        size: 0,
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
    let created = client
        .create_stream_upload(
            mount.grant_id,
            parent,
            filename,
            size as i64,
            None,
            None,
            None,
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
async fn copy_one(
    state: &Arc<AppState>,
    user_id: i64,
    source_root: &Root,
    dest_root: &Root,
    source_relative: &str,
    dest_relative: &str,
    size: u64,
    copied: &mut u64,
    total_bytes: u64,
    done: usize,
    total: usize,
    ctx: &JobContext,
) -> Result<(), AppError> {
    ctx.check_cancelled()?;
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

    let mut reader: Box<dyn AsyncRead + Unpin + Send> = if source_root.is_remote() {
        let (client, mount) = client_for_root(state, user_id, source_root.id).await?;
        let response = client
            .download(
                mount.grant_id,
                source_relative,
                false,
                &axum::http::HeaderMap::new(),
            )
            .await
            .map_err(|error| error.into_app())?;
        remote_reader(response)
    } else {
        let resolved =
            crate::authz::resolve(state, user_id, source_root.id, source_relative, false).await?;
        Box::new(
            tokio::fs::File::open(&resolved.absolute)
                .await
                .map_err(crate::fsops::io_error)?,
        )
    };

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
                None,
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
            &mut copied,
            total_bytes,
            done,
            total,
            &ctx,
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
