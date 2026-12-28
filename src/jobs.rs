use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::db::{Db, JobRecord, unix_now};
use crate::error::AppError;
use crate::events::EventBus;

/// How long a cancelled job may keep running so it can abort transfers and
/// remove partial files before the runtime drops it.
const CANCELLATION_GRACE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobKind {
    DirSize,
    Copy,
    Move,
    Index,
    Thumbnail,
    Archive,
    Unzip,
    MediaTranscode,
}

impl JobKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DirSize => "dir_size",
            Self::Copy => "copy",
            Self::Move => "move",
            Self::Index => "index",
            Self::Thumbnail => "thumbnail",
            Self::Archive => "archive",
            Self::Unzip => "unzip",
            Self::MediaTranscode => "media_transcode",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "dir_size" => Some(Self::DirSize),
            "copy" => Some(Self::Copy),
            "move" => Some(Self::Move),
            "index" => Some(Self::Index),
            "thumbnail" => Some(Self::Thumbnail),
            "archive" => Some(Self::Archive),
            "unzip" => Some(Self::Unzip),
            "media_transcode" => Some(Self::MediaTranscode),
            _ => None,
        }
    }

    pub fn is_transfer(self) -> bool {
        matches!(self, Self::Copy | Self::Move)
    }

    pub fn uses_shared_io(self) -> bool {
        !matches!(self, Self::Thumbnail)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct JobFileProgress {
    pub name: String,
    pub path: String,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Job {
    pub id: String,
    pub user_id: i64,
    pub kind: String,
    #[serde(skip)]
    key: String,
    #[serde(skip)]
    cancel_scope: Option<String>,
    #[serde(skip)]
    scope_path: Option<String>,
    #[serde(skip)]
    scope_recursive: bool,
    pub status: String,
    pub progress: usize,
    pub total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// Per-file runtime progress for batch copy/move. Kept small so a job
    /// with tens of thousands of files does not grow without bound.
    pub files: Vec<JobFileProgress>,
    /// Data plane chosen for the current phase: `local`, `http`, `webrtc`.
    pub transport: Option<String>,
    /// `probe`, `connect`, `selected`, `transfer`, `fallback`, `done`, `error`.
    pub phase: Option<String>,
    pub fallback_reason: Option<String>,
    pub result: Option<Value>,
    pub error: Option<String>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

impl Job {
    pub(crate) fn from_record(record: JobRecord) -> Self {
        let payload_value = serde_json::from_str::<Value>(&record.payload).ok();
        let cancel_scope = payload_value.as_ref().and_then(|payload| {
            payload
                .get("cancel_scope")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
        let scope_path = payload_value.as_ref().and_then(|payload| {
            payload
                .get("real_path")
                .and_then(Value::as_str)
                .map(|value| value.trim_end_matches(['/', '\\']).to_owned())
        });
        let scope_recursive = payload_value
            .as_ref()
            .and_then(|payload| payload.get("recursive").and_then(Value::as_bool))
            .unwrap_or(false);
        Self {
            id: record.id,
            user_id: record.user_id,
            kind: record.kind,
            key: record.job_key,
            cancel_scope,
            scope_path,
            scope_recursive,
            status: record.status,
            progress: record.progress.max(0) as usize,
            total: record.total.max(0) as usize,
            bytes_done: record.bytes_done.max(0) as u64,
            bytes_total: record.bytes_total.max(0) as u64,
            files: Vec::new(),
            transport: None,
            phase: None,
            fallback_reason: None,
            result: record
                .result
                .and_then(|raw| serde_json::from_str(&raw).ok()),
            error: record.error,
            created_at: record.created_at,
            started_at: record.started_at,
            finished_at: record.finished_at,
        }
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn is_finished(&self) -> bool {
        matches!(self.status.as_str(), "completed" | "failed" | "cancelled")
    }
}

#[derive(Debug, Clone)]
pub struct SubmitOutcome {
    pub job: Job,
    pub created: bool,
}

#[derive(Debug, Clone)]
pub struct JobOutcome {
    pub result: Value,
    pub progress: usize,
    pub total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
}

impl JobOutcome {
    pub fn done(result: Value, progress: usize, total: usize) -> Self {
        Self {
            result,
            progress,
            total,
            bytes_done: 0,
            bytes_total: 0,
        }
    }

    /// Keep the final byte counters so progress does not snap back to zero
    /// when the job completes.
    pub fn with_bytes(mut self, bytes_done: u64, bytes_total: u64) -> Self {
        self.bytes_done = bytes_done;
        self.bytes_total = bytes_total;
        self
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct JobSummary {
    pub kind: String,
    pub queued: i64,
    pub running: i64,
}

struct Inner {
    active: HashMap<(String, String), String>,
    jobs: HashMap<String, Job>,
    cancel: HashMap<String, CancellationToken>,
    last_persist: HashMap<String, Instant>,
    last_progress: HashMap<String, Instant>,
    waiters: HashMap<String, Vec<tokio::sync::oneshot::Sender<Job>>>,
}

fn job_label(kind: JobKind, payload: &Value) -> String {
    let text = |key: &str| payload.get(key).and_then(Value::as_str);
    match kind {
        JobKind::Copy | JobKind::Move => {
            let paths = payload.get("paths").and_then(Value::as_array);
            match paths {
                Some(paths) if paths.len() == 1 => paths[0].as_str().unwrap_or_default().to_owned(),
                Some(paths) if !paths.is_empty() => {
                    format!(
                        "{} (+{} 项)",
                        paths[0].as_str().unwrap_or_default(),
                        paths.len() - 1
                    )
                }
                _ => String::new(),
            }
        }
        JobKind::Index => text("path")
            .filter(|value| !value.is_empty())
            .or_else(|| text("real_path"))
            .unwrap_or_default()
            .to_owned(),
        JobKind::DirSize => text("real_path").unwrap_or_default().to_owned(),
        JobKind::Thumbnail => text("source").unwrap_or_default().to_owned(),
        JobKind::Archive | JobKind::Unzip => text("name").unwrap_or_default().to_owned(),
        JobKind::MediaTranscode => text("path").unwrap_or_default().to_owned(),
    }
}

fn clear_active(inner: &mut Inner, kind: &str, key: &str, id: &str) {
    let map_key = (kind.to_owned(), key.to_owned());
    if inner
        .active
        .get(&map_key)
        .is_some_and(|current| current == id)
    {
        inner.active.remove(&map_key);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndexScopeRelation {
    Covered,
    Supersede,
    Unrelated,
}

fn index_scope_relation(
    new_scope: &str,
    new_recursive: bool,
    old_scope: &str,
    old_recursive: bool,
) -> IndexScopeRelation {
    let new_path = std::path::Path::new(new_scope);
    let old_path = std::path::Path::new(old_scope);
    if new_scope == old_scope {
        if new_recursive && !old_recursive {
            return IndexScopeRelation::Supersede;
        }
        return IndexScopeRelation::Covered;
    }
    if old_recursive && new_path.starts_with(old_path) {
        return IndexScopeRelation::Covered;
    }
    if new_recursive && old_path.starts_with(new_path) {
        return IndexScopeRelation::Supersede;
    }
    IndexScopeRelation::Unrelated
}

pub struct JobManager {
    db: Db,
    inner: Mutex<Inner>,
    submit_lock: tokio::sync::Mutex<()>,
    io: Arc<Semaphore>,
    interactive_io: Arc<Semaphore>,
    dir_size_io: Arc<Semaphore>,
    index_io: Arc<Semaphore>,
    archive_io: Arc<Semaphore>,
    media_io: Arc<Semaphore>,
    queue_limit: usize,
    thumbnail_queue_limit: usize,
    events: Arc<EventBus>,
    shutting_down: AtomicBool,
}

impl JobManager {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: Db,
        io_workers: usize,
        interactive_workers: usize,
        dir_size_workers: usize,
        index_workers: usize,
        archive_workers: usize,
        media_workers: usize,
        queue_limit: usize,
        thumbnail_queue_limit: usize,
        events: Arc<EventBus>,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            inner: Mutex::new(Inner {
                active: HashMap::new(),
                jobs: HashMap::new(),
                cancel: HashMap::new(),
                last_persist: HashMap::new(),
                last_progress: HashMap::new(),
                waiters: HashMap::new(),
            }),
            io: Arc::new(Semaphore::new(io_workers.max(1))),
            interactive_io: Arc::new(Semaphore::new(interactive_workers.max(1))),
            dir_size_io: Arc::new(Semaphore::new(dir_size_workers.max(1))),
            index_io: Arc::new(Semaphore::new(index_workers.max(1))),
            archive_io: Arc::new(Semaphore::new(archive_workers.max(1))),
            media_io: Arc::new(Semaphore::new(media_workers.max(1))),
            queue_limit: queue_limit.max(1),
            thumbnail_queue_limit: thumbnail_queue_limit.max(1),
            events,
            submit_lock: tokio::sync::Mutex::new(()),
            shutting_down: AtomicBool::new(false),
        })
    }

    pub async fn recover(&self) -> anyhow::Result<usize> {
        let count = self.db.recover_jobs().await?;
        if count > 0 {
            tracing::warn!(count, "marked interrupted background jobs as failed");
        }
        Ok(count)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn submit<F, Fut>(
        self: &Arc<Self>,
        kind: JobKind,
        key: String,
        user_id: i64,
        payload: Value,
        total: usize,
        priority: bool,
        run: F,
    ) -> Result<SubmitOutcome, AppError>
    where
        F: FnOnce(JobContext) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<JobOutcome, AppError>> + Send + 'static,
    {
        if self.shutting_down.load(Ordering::Relaxed) {
            return Err(AppError::Cancelled);
        }
        let _submit_guard = self.submit_lock.lock().await;
        // Deduplicate against an active in-memory job before creating a DB row
        // or queueing work. Thumbnail jobs are never persisted, so without this
        // check concurrent requests for the same cache key could start several
        // decoders and overwrite the active-key map entry.
        let existing = {
            let inner = self.inner.lock();
            inner
                .active
                .get(&(kind.as_str().to_owned(), key.clone()))
                .and_then(|id| inner.jobs.get(id))
                .filter(|job| !job.is_finished())
                .cloned()
        };
        if let Some(job) = existing {
            return Ok(SubmitOutcome {
                job,
                created: false,
            });
        }
        {
            let inner = self.inner.lock();
            let active = inner
                .jobs
                .values()
                .filter(|job| matches!(job.status.as_str(), "queued" | "running"))
                .count();
            if active >= self.queue_limit {
                // Keep a small reserved allowance for interactive transfers so
                // a full index/thumbnail queue cannot make copy/move return 503.
                let transfers = inner
                    .jobs
                    .values()
                    .filter(|job| {
                        matches!(job.kind.as_str(), "copy" | "move")
                            && matches!(job.status.as_str(), "queued" | "running")
                    })
                    .count();
                let reserve = (self.queue_limit / 8).max(4);
                if !(kind.is_transfer() && transfers < reserve) {
                    return Err(AppError::QueueFull);
                }
            }
            if kind == JobKind::Thumbnail {
                let queued_thumbnails = inner
                    .jobs
                    .values()
                    .filter(|job| {
                        job.kind == JobKind::Thumbnail.as_str()
                            && matches!(job.status.as_str(), "queued" | "running")
                    })
                    .count();
                // Full-size previews get a small reserved queue allowance so a
                // folder full of list thumbnails cannot turn them into 503s.
                let limit = self.thumbnail_queue_limit + usize::from(priority) * 2;
                if queued_thumbnails >= limit {
                    return Err(AppError::QueueFull);
                }
            }
        }

        let label = job_label(kind, &payload);
        let notify_failure = matches!(
            kind,
            JobKind::Copy
                | JobKind::Move
                | JobKind::Index
                | JobKind::Archive
                | JobKind::Unzip
                | JobKind::MediaTranscode
        ) && payload.get("auto").and_then(Value::as_bool) != Some(true);
        if matches!(kind, JobKind::Index | JobKind::DirSize)
            && let Some(scope) = payload.get("real_path").and_then(Value::as_str)
        {
            let scope = scope.trim_end_matches(['/', '\\']).to_owned();
            let new_recursive = payload
                .get("recursive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut supersede = Vec::new();
            let mut covering = None;
            {
                let inner = self.inner.lock();
                for job in inner.jobs.values() {
                    if job.kind != "index" || !matches!(job.status.as_str(), "queued" | "running") {
                        continue;
                    }
                    let Some(other) = job.scope_path.as_deref() else {
                        continue;
                    };
                    match index_scope_relation(&scope, new_recursive, other, job.scope_recursive) {
                        IndexScopeRelation::Covered => {
                            covering = Some(job.clone());
                            break;
                        }
                        IndexScopeRelation::Supersede => supersede.push(job.id.clone()),
                        IndexScopeRelation::Unrelated => {}
                    }
                }
            }
            if let Some(job) = covering {
                tracing::info!(
                    job_id = %job.id,
                    scope = %scope,
                    "index job covered by an active parent; reusing"
                );
                return Ok(SubmitOutcome {
                    job,
                    created: false,
                });
            }
            if !supersede.is_empty() {
                let inner = self.inner.lock();
                for id in &supersede {
                    if let Some(token) = inner.cancel.get(id) {
                        token.cancel();
                    }
                }
                drop(inner);
                tracing::info!(
                    scope = %scope,
                    superseded = supersede.len(),
                    "index job supersedes active descendants"
                );
            }
        }

        let id = format!("job_{}", crate::auth::random_token(12));
        let now = unix_now();
        let record = JobRecord {
            id: id.clone(),
            user_id,
            kind: kind.as_str().to_owned(),
            job_key: key.clone(),
            status: "queued".to_owned(),
            progress: 0,
            total: total.min(i64::MAX as usize) as i64,
            bytes_done: 0,
            bytes_total: 0,
            payload: payload.to_string(),
            result: None,
            error: None,
            created_at: now,
            started_at: None,
            finished_at: None,
        };
        // Thumbnail jobs are short-lived and extremely numerous. Persisting
        // every create/start/finish row turns a photo grid into a stream of
        // SQLite writes that blocks settings and metadata requests.
        let (record, created) = if kind == JobKind::Thumbnail {
            (record, true)
        } else {
            let retry_record = record.clone();
            let first = self
                .db
                .create_job(record)
                .await
                .map_err(AppError::internal)?;
            if !first.1 {
                let active_in_memory = {
                    let inner = self.inner.lock();
                    inner
                        .active
                        .values()
                        .any(|active_id| active_id == &first.0.id)
                };
                if !active_in_memory {
                    let _ = self
                        .db
                        .finish_job(
                            &first.0.id,
                            "failed",
                            None,
                            Some("stale active job replaced"),
                            None,
                            None,
                        )
                        .await;
                    self.db
                        .create_job(retry_record)
                        .await
                        .map_err(AppError::internal)?
                } else {
                    first
                }
            } else {
                first
            }
        };
        let job = Job::from_record(record);
        if !created {
            tracing::info!(
                job_id = %job.id,
                kind = kind.as_str(),
                key = %key,
                "background job already active; reusing"
            );
            return Ok(SubmitOutcome { job, created });
        }

        let token = CancellationToken::new();
        {
            let mut inner = self.inner.lock();
            inner
                .active
                .insert((kind.as_str().to_owned(), key.clone()), id.clone());
            inner.jobs.insert(id.clone(), job.clone());
            inner.cancel.insert(id.clone(), token.clone());
            inner.last_progress.insert(id.clone(), Instant::now());
        }
        tracing::info!(
            job_id = %id,
            kind = kind.as_str(),
            key = %key,
            user_id,
            "background job queued"
        );
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            manager
                .execute(id, kind, key, user_id, token, label, notify_failure, run)
                .await;
        });
        Ok(SubmitOutcome { job, created })
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute<F, Fut>(
        self: Arc<Self>,
        id: String,
        kind: JobKind,
        key: String,
        user_id: i64,
        token: CancellationToken,
        label: String,
        notify_failure: bool,
        run: F,
    ) where
        F: FnOnce(JobContext) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<JobOutcome, AppError>> + Send + 'static,
    {
        // Transfers are interactive: keep them out of the maintenance queue so a
        // long index/dir-size scan cannot make a move sit at "queued" for long.
        let semaphore = if kind.is_transfer() {
            Some(Arc::clone(&self.interactive_io))
        } else if kind == JobKind::DirSize {
            Some(Arc::clone(&self.dir_size_io))
        } else if kind == JobKind::Index {
            Some(Arc::clone(&self.index_io))
        } else if matches!(kind, JobKind::Archive | JobKind::Unzip) {
            Some(Arc::clone(&self.archive_io))
        } else if kind == JobKind::MediaTranscode {
            Some(Arc::clone(&self.media_io))
        } else if kind.uses_shared_io() {
            Some(Arc::clone(&self.io))
        } else {
            None
        };
        let permit = if let Some(semaphore) = semaphore {
            match semaphore.acquire_owned().await {
                Ok(permit) => Some(permit),
                Err(_) => {
                    if kind != JobKind::Thumbnail {
                        self.finish_row(&id, "failed", None, Some("job worker closed"))
                            .await;
                    }
                    self.remove_active(&id, kind, &key);
                    return;
                }
            }
        } else {
            None
        };
        if token.is_cancelled() {
            drop(permit);
            if kind != JobKind::Thumbnail {
                self.finish_row(&id, "cancelled", None, Some("cancelled"))
                    .await;
            }
            self.remove_active(&id, kind, &key);
            return;
        }

        if kind != JobKind::Thumbnail
            && let Err(error) = self.db.mark_job_running(&id).await
        {
            tracing::warn!(job_id = %id, error = %error, "failed to mark job running");
        }
        {
            let mut inner = self.inner.lock();
            if let Some(job) = inner.jobs.get_mut(&id) {
                job.status = "running".to_owned();
                job.started_at = Some(unix_now());
            }
            inner.last_progress.insert(id.clone(), Instant::now());
        }
        self.events.publish(
            "job.updated",
            Some(user_id),
            serde_json::json!({
                "id": id,
                "kind": kind.as_str(),
                "status": "running",
            }),
        );
        tracing::info!(job_id = %id, kind = kind.as_str(), key = %key, "job started");
        let started = Instant::now();
        let context = JobContext {
            manager: Arc::clone(&self),
            id: id.clone(),
            cancel: token.clone(),
            file_base: Arc::new(AtomicU64::new(0)),
        };
        let mut cancelled_by_user = false;
        let outcome = {
            // Job futures are large in debug builds (nested transfer, index and
            // archive state machines). Keep the state on the heap so polling a
            // deep job tree cannot exhaust a small thread stack; Clippy's local
            // pin suggestion would move this future onto the stack.
            #[allow(unknown_lints, clippy::unnecessary_box_pin)]
            let mut job = Box::pin(run(context));
            tokio::select! {
                biased;
                () = token.cancelled() => {
                    // Let the job see the token so it can abort writers and
                    // delete partial files. Force it to stop if it ignores the
                    // cancellation for too long.
                    cancelled_by_user = true;
                    match tokio::time::timeout(CANCELLATION_GRACE, job.as_mut()).await {
                        Ok(result) => result,
                        Err(_) => Err(AppError::Cancelled),
                    }
                }
                result = job.as_mut() => result,
            }
        };
        let outcome = if cancelled_by_user {
            Err(AppError::Cancelled)
        } else {
            outcome
        };
        drop(permit);
        let elapsed_ms = started.elapsed().as_millis();

        let (status, progress, total, bytes_done, bytes_total, result, error, error_code) =
            match &outcome {
                Ok(value) => (
                    "completed",
                    value.progress,
                    value.total,
                    value.bytes_done,
                    value.bytes_total,
                    Some(value.result.to_string()),
                    None,
                    None,
                ),
                Err(AppError::Cancelled) => (
                    "cancelled",
                    0,
                    0,
                    0,
                    0,
                    None,
                    Some("cancelled".to_owned()),
                    None,
                ),
                Err(err) => (
                    "failed",
                    0,
                    0,
                    0,
                    0,
                    None,
                    Some(err.to_string()),
                    Some(err.code()),
                ),
            };
        let was_cancelled = {
            let mut inner = self.inner.lock();
            let already = inner
                .jobs
                .get(&id)
                .is_some_and(|job| job.status == "cancelled");
            if let Some(job) = inner.jobs.get_mut(&id)
                && !already
            {
                job.status = status.to_owned();
                job.progress = progress;
                job.total = total;
                job.bytes_done = bytes_done;
                job.bytes_total = bytes_total;
                job.result = result
                    .as_deref()
                    .and_then(|raw| serde_json::from_str(raw).ok());
                job.error = error.clone();
                job.finished_at = Some(unix_now());
            }
            clear_active(&mut inner, kind.as_str(), &key, &id);
            inner.cancel.remove(&id);
            inner.last_persist.remove(&id);
            inner.last_progress.remove(&id);
            already
        };
        if was_cancelled {
            let final_job = {
                let mut inner = self.inner.lock();
                inner.jobs.remove(&id)
            };
            if let Some(job) = final_job {
                self.notify_waiters(&id, &job);
            }
            tracing::info!(
                job_id = %id,
                kind = kind.as_str(),
                key = %key,
                duration_ms = elapsed_ms,
                "job cancelled"
            );
            return;
        }
        if kind != JobKind::Thumbnail {
            self.finish_job_with_retry(
                &id,
                status,
                result.as_deref(),
                error.as_deref(),
                Some(bytes_done.min(i64::MAX as u64) as i64),
                Some(bytes_total.min(i64::MAX as u64) as i64),
            )
            .await;
        }
        if status == "failed"
            && notify_failure
            && let Some(error_text) = error.as_deref()
        {
            self.events.publish(
                "notification",
                Some(user_id),
                serde_json::json!({
                    "kind": "job_failed",
                    "job_kind": kind.as_str(),
                    "job_id": id,
                    "code": error_code.unwrap_or("INTERNAL_ERROR"),
                    "label": label,
                    "path": label,
                    "message": error_text,
                }),
            );
        }
        self.events.publish(
            "job.updated",
            Some(user_id),
            serde_json::json!({
                "id": id,
                "kind": kind.as_str(),
                "status": status,
                "progress": progress,
                "total": total,
                "error": error,
            }),
        );
        if status == "completed" {
            tracing::info!(
                job_id = %id,
                kind = kind.as_str(),
                key = %key,
                duration_ms = elapsed_ms,
                "job finished"
            );
        } else {
            tracing::warn!(
                job_id = %id,
                kind = kind.as_str(),
                key = %key,
                duration_ms = elapsed_ms,
                error = error.as_deref().unwrap_or("unknown error"),
                "job failed"
            );
        }
        let final_job = {
            let mut inner = self.inner.lock();
            inner.jobs.remove(&id)
        };
        if let Some(job) = final_job {
            self.notify_waiters(&id, &job);
            // Thumbnail notifiers often attach after a fast job has already
            // finished. Batch copy/move also keep their per-file rows briefly
            // so the status card does not lose the list at completion.
            let keep_seconds = if kind == JobKind::Thumbnail {
                Some(30)
            } else if !job.files.is_empty() {
                Some(60)
            } else {
                None
            };
            if let Some(seconds) = keep_seconds {
                let manager = Arc::clone(&self);
                let keep_id = id.clone();
                {
                    let mut inner = self.inner.lock();
                    inner.jobs.insert(keep_id.clone(), job);
                }
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(seconds)).await;
                    manager.inner.lock().jobs.remove(&keep_id);
                });
            }
        }
    }

    async fn finish_job_with_retry(
        &self,
        id: &str,
        status: &str,
        result: Option<&str>,
        error: Option<&str>,
        bytes_done: Option<i64>,
        bytes_total: Option<i64>,
    ) {
        let mut last_error = None;
        for attempt in 0..3 {
            match self
                .db
                .finish_job(id, status, result, error, bytes_done, bytes_total)
                .await
            {
                Ok(()) => {
                    last_error = None;
                    break;
                }
                Err(error) => {
                    last_error = Some(error);
                    if attempt < 2 {
                        tokio::time::sleep(Duration::from_millis(50 * (attempt as u64 + 1))).await;
                    }
                }
            }
        }
        if let Some(write_error) = last_error {
            tracing::warn!(job_id = %id, error = %write_error, "failed to persist job state");
        }
    }

    async fn finish_row(&self, id: &str, status: &str, result: Option<&str>, error: Option<&str>) {
        self.finish_job_with_retry(id, status, result, error, None, None)
            .await;
    }

    fn remove_active(&self, id: &str, kind: JobKind, key: &str) {
        let (job, waiters) = {
            let mut inner = self.inner.lock();
            clear_active(&mut inner, kind.as_str(), key, id);
            inner.cancel.remove(id);
            inner.last_persist.remove(id);
            inner.last_progress.remove(id);
            let job = inner.jobs.remove(id);
            let waiters = inner.waiters.remove(id).unwrap_or_default();
            (job, waiters)
        };
        if let Some(job) = job {
            for sender in waiters {
                let _ = sender.send(job.clone());
            }
        }
    }

    fn notify_waiters(&self, id: &str, job: &Job) {
        let senders = self.inner.lock().waiters.remove(id).unwrap_or_default();
        for sender in senders {
            let _ = sender.send(job.clone());
        }
    }

    pub fn active_job_exact(&self, kind: JobKind, key: &str) -> Option<Job> {
        let inner = self.inner.lock();
        let id = inner
            .active
            .get(&(kind.as_str().to_owned(), key.to_owned()))?;
        inner.jobs.get(id).cloned()
    }

    pub async fn wait_for(&self, id: &str) -> Option<Job> {
        let receiver = {
            let mut inner = self.inner.lock();
            match inner.jobs.get(id) {
                Some(job) if job.is_finished() => return Some(job.clone()),
                Some(_) => {
                    let (sender, receiver) = tokio::sync::oneshot::channel();
                    inner.waiters.entry(id.to_owned()).or_default().push(sender);
                    Some(receiver)
                }
                None => None,
            }
        };
        match receiver {
            Some(receiver) => match receiver.await {
                Ok(job) => Some(job),
                Err(_) => self.get(id).await.ok().flatten(),
            },
            None => self.get(id).await.ok().flatten(),
        }
    }

    pub fn active_job_for_path(&self, kind: JobKind, path: &str) -> Option<Job> {
        let target = path.trim_end_matches(['/', '\\']);
        let inner = self.inner.lock();
        inner
            .jobs
            .values()
            .find(|job| {
                if job.kind != kind.as_str() || !matches!(job.status.as_str(), "queued" | "running")
                {
                    return false;
                }
                let Some(scope) = job.scope_path.as_deref() else {
                    return false;
                };
                target == scope
                    || (job.scope_recursive
                        && std::path::Path::new(target).starts_with(std::path::Path::new(scope)))
                    || target == job.key
                    || target
                        .strip_prefix(&job.key)
                        .is_some_and(|rest| rest.starts_with('/') || rest.starts_with('\\'))
            })
            .cloned()
    }

    pub async fn cancel_descendants(&self, kind: JobKind, prefix: &str) -> usize {
        let targets: Vec<(String, String)> = {
            let inner = self.inner.lock();
            inner
                .jobs
                .values()
                .filter(|job| {
                    job.kind == kind.as_str()
                        && matches!(job.status.as_str(), "queued" | "running")
                        && job
                            .scope_path
                            .as_deref()
                            .unwrap_or(job.key.as_str())
                            .strip_prefix(prefix)
                            .is_some_and(|rest| rest.starts_with('/') || rest.starts_with('\\'))
                })
                .map(|job| (job.id.clone(), job.key.clone()))
                .collect()
        };
        let count = targets.len();
        for (id, key) in targets {
            let token = self.inner.lock().cancel.get(&id).cloned();
            if let Some(token) = token {
                token.cancel();
            }
            {
                let mut inner = self.inner.lock();
                clear_active(&mut inner, kind.as_str(), &key, &id);
                if let Some(job) = inner.jobs.get_mut(&id) {
                    job.status = "cancelled".to_owned();
                    job.error = Some("superseded by parent directory scan".to_owned());
                    job.finished_at = Some(unix_now());
                }
                inner.cancel.remove(&id);
                inner.last_persist.remove(&id);
            }
            self.finish_row(
                &id,
                "cancelled",
                None,
                Some("superseded by parent directory scan"),
            )
            .await;
            if let Ok(Some(job)) = self.db.find_job(&id).await {
                let parsed = Job::from_record(job);
                self.notify_waiters(&id, &parsed);
            }
            tracing::info!(job_id = %id, "cancelled nested job for parent scan");
        }
        count
    }

    pub async fn get(&self, id: &str) -> Result<Option<Job>, AppError> {
        if let Some(job) = self.inner.lock().jobs.get(id).cloned() {
            return Ok(Some(job));
        }
        let record = self.db.find_job(id).await.map_err(AppError::internal)?;
        Ok(record.map(Job::from_record))
    }

    /// Active jobs plus jobs finished after `since`, newest first. The browser
    /// uses this to re-attach to work that kept running after a reload.
    pub async fn list_for_user(&self, user_id: i64, since: i64) -> Result<Vec<Job>, AppError> {
        let records = self
            .db
            .list_jobs_for_user(user_id, since, 50)
            .await
            .map_err(AppError::internal)?;
        let memory = self.inner.lock().jobs.clone();
        Ok(records
            .into_iter()
            .map(|record| {
                memory
                    .get(&record.id)
                    .cloned()
                    .unwrap_or_else(|| Job::from_record(record))
            })
            .collect())
    }

    /// Cancels queued thumbnail jobs for a view scope (and optionally running
    /// preview jobs). Thumbnails are cache artifacts; dropping a queued job is
    /// safe and lets a newly opened directory take the workers immediately.
    pub fn cancel_thumbnail_scope(&self, scope: &str, include_running: bool) -> usize {
        let targets: Vec<(String, String, String)> = {
            let inner = self.inner.lock();
            inner
                .jobs
                .values()
                .filter(|job| {
                    job.kind == JobKind::Thumbnail.as_str()
                        && job.cancel_scope.as_deref() == Some(scope)
                        && (job.status == "queued" || (include_running && job.status == "running"))
                })
                .map(|job| (job.id.clone(), job.key.clone(), job.status.clone()))
                .collect()
        };
        let count = targets.len();
        for (id, key, _status) in targets {
            let token = self.inner.lock().cancel.get(&id).cloned();
            if let Some(token) = token {
                token.cancel();
            }
            self.remove_active(&id, JobKind::Thumbnail, &key);
        }
        count
    }

    /// Signals every queued or running job to stop. Each job checks its token
    /// at the next safe point, removes partial output and marks itself
    /// cancelled.
    pub fn cancel_all(&self) -> usize {
        self.shutting_down.store(true, Ordering::Relaxed);
        let inner = self.inner.lock();
        let mut count = 0;
        for token in inner.cancel.values() {
            token.cancel();
            count += 1;
        }
        count
    }

    /// Waits until cancelled jobs have left the active set. Blocking file
    /// operations finish at their next cancellation checkpoint.
    pub async fn wait_idle(&self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.active_count() > 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if self.active_count() > 0 {
            tracing::warn!(
                active = self.active_count(),
                "timed out waiting for cancelled jobs to stop"
            );
        }
    }

    pub async fn cancel(&self, id: &str, user_id: i64, is_admin: bool) -> Result<Job, AppError> {
        let memory_job = self.inner.lock().jobs.get(id).cloned();
        let Some(job) = memory_job else {
            let record = self.db.find_job(id).await.map_err(AppError::internal)?;
            let Some(record) = record else {
                return Err(AppError::NotFound);
            };
            if record.user_id != user_id && !is_admin {
                return Err(AppError::NotFound);
            }
            return Err(AppError::conflict(format!(
                "job is already {}",
                record.status
            )));
        };
        if job.user_id != user_id && !is_admin {
            return Err(AppError::NotFound);
        }
        if job.is_finished() {
            return Err(AppError::conflict("job has already finished"));
        }
        let token = self.inner.lock().cancel.get(id).cloned();
        if let Some(token) = token {
            token.cancel();
        }
        let cancelled = {
            let mut inner = self.inner.lock();
            inner.active.remove(&(job.kind.clone(), job.key.clone()));
            if let Some(current) = inner.jobs.get_mut(id) {
                current.status = "cancelled".to_owned();
                current.error = Some("cancelled by user".to_owned());
                current.finished_at = Some(unix_now());
            }
            inner.cancel.remove(id);
            inner.last_persist.remove(id);
            inner.jobs.get(id).cloned().unwrap_or(job)
        };
        self.finish_row(id, "cancelled", None, Some("cancelled by user"))
            .await;
        self.notify_waiters(id, &cancelled);
        tracing::info!(job_id = %id, "job cancellation requested");
        Ok(cancelled)
    }

    pub fn watchdog_candidates(
        &self,
        queue_timeout: Duration,
        stall_timeout: Duration,
    ) -> Vec<String> {
        let now = Instant::now();
        let wall = unix_now();
        let inner = self.inner.lock();
        inner
            .jobs
            .values()
            .filter(|job| {
                if job.kind != "index" && job.kind != "dir_size" {
                    return false;
                }
                if job.status == "queued" {
                    wall.saturating_sub(job.created_at) >= queue_timeout.as_secs() as i64
                } else if job.status == "running" {
                    inner
                        .last_progress
                        .get(&job.id)
                        .is_none_or(|at| now.duration_since(*at) >= stall_timeout)
                } else {
                    false
                }
            })
            .map(|job| job.id.clone())
            .collect()
    }

    pub fn summary(&self) -> Vec<JobSummary> {
        let inner = self.inner.lock();
        let mut summary: HashMap<&str, (i64, i64)> = HashMap::new();
        for job in inner.jobs.values() {
            let entry = summary.entry(job.kind.as_str()).or_insert((0, 0));
            match job.status.as_str() {
                "queued" => entry.0 += 1,
                "running" => entry.1 += 1,
                _ => {}
            }
        }
        let mut values: Vec<JobSummary> = summary
            .into_iter()
            .map(|(kind, (queued, running))| JobSummary {
                kind: kind.to_owned(),
                queued,
                running,
            })
            .collect();
        values.sort_by(|left, right| left.kind.cmp(&right.kind));
        values
    }

    pub fn active_count(&self) -> usize {
        self.inner
            .lock()
            .jobs
            .values()
            .filter(|job| matches!(job.status.as_str(), "queued" | "running"))
            .count()
    }
}

#[derive(Clone)]
pub struct JobContext {
    manager: Arc<JobManager>,
    id: String,
    cancel: CancellationToken,
    /// Global byte count when the current file started.
    file_base: Arc<AtomicU64>,
}

impl JobContext {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub fn check_cancelled(&self) -> Result<(), AppError> {
        if self.cancel.is_cancelled() {
            Err(AppError::Cancelled)
        } else {
            Ok(())
        }
    }

    pub fn report(&self, progress: usize, total: usize, bytes_done: u64, bytes_total: u64) {
        let persist = {
            let mut inner = self.manager.inner.lock();
            if let Some(job) = inner.jobs.get_mut(&self.id) {
                job.progress = progress;
                job.total = total;
                job.bytes_done = bytes_done;
                job.bytes_total = bytes_total;
                if let Some(file) = job.files.last_mut()
                    && file.status == "running"
                {
                    let base = self.file_base.load(Ordering::Relaxed);
                    file.bytes_done = bytes_done.saturating_sub(base).min(file.bytes_total);
                }
            }
            let now = Instant::now();
            inner.last_progress.insert(self.id.clone(), now);
            let due = inner
                .last_persist
                .get(&self.id)
                .is_none_or(|last| now.duration_since(*last) >= Duration::from_millis(900));
            if due {
                inner.last_persist.insert(self.id.clone(), now);
            }
            due
        };
        if !persist {
            return;
        }
        let Some(handle) = tokio::runtime::Handle::try_current().ok() else {
            return;
        };
        let db = self.manager.db.clone();
        let id = self.id.clone();
        handle.spawn(async move {
            let _ = db
                .update_job_progress(
                    &id,
                    progress.min(i64::MAX as usize) as i64,
                    total.min(i64::MAX as usize) as i64,
                    bytes_done.min(i64::MAX as u64) as i64,
                    bytes_total.min(i64::MAX as u64) as i64,
                )
                .await;
        });
    }

    /// Publish the data-plane phase without touching the persisted counters.
    /// The UI polls this alongside bytes so copy/move can show the same
    /// `HTTP/WebRTC` states as browser transfers.
    pub fn set_transport(
        &self,
        transport: Option<&str>,
        phase: &str,
        fallback_reason: Option<&str>,
    ) {
        let mut inner = self.manager.inner.lock();
        if let Some(job) = inner.jobs.get_mut(&self.id) {
            job.transport = transport.map(str::to_owned);
            job.phase = Some(phase.to_owned());
            job.fallback_reason = fallback_reason.map(str::to_owned);
        }
    }

    /// Start a per-file progress row. The aggregate `report` calls then update
    /// this row using the global byte counter minus `file_base`.
    pub fn file_started(&self, name: &str, path: &str, bytes_total: u64) {
        let base = {
            let mut inner = self.manager.inner.lock();
            let base = inner
                .jobs
                .get(&self.id)
                .map(|job| job.bytes_done)
                .unwrap_or(0);
            if let Some(job) = inner.jobs.get_mut(&self.id) {
                if job.files.len() >= 100 {
                    job.files.remove(0);
                }
                job.files.push(JobFileProgress {
                    name: name.to_owned(),
                    path: path.to_owned(),
                    bytes_done: 0,
                    bytes_total,
                    status: "running".to_owned(),
                });
            }
            base
        };
        self.file_base.store(base, Ordering::Relaxed);
    }

    pub fn file_finished(&self, status: &str) {
        let mut inner = self.manager.inner.lock();
        if let Some(job) = inner.jobs.get_mut(&self.id)
            && let Some(file) = job.files.last_mut()
        {
            file.status = status.to_owned();
            if status == "done" {
                file.bytes_done = file.bytes_total;
            }
        }
    }

    pub fn current_phase(&self) -> Option<String> {
        self.manager
            .inner
            .lock()
            .jobs
            .get(&self.id)
            .and_then(|job| job.phase.clone())
    }
}

#[cfg(test)]
mod index_scope_tests {
    use super::{IndexScopeRelation, index_scope_relation};

    #[test]
    fn scope_relations_cover_parent_child_and_siblings() {
        assert_eq!(
            index_scope_relation("/a", true, "/a/b", true),
            IndexScopeRelation::Supersede
        );
        assert_eq!(
            index_scope_relation("/a/b", true, "/a", true),
            IndexScopeRelation::Covered
        );
        assert_eq!(
            index_scope_relation("/a/c", true, "/a/b", true),
            IndexScopeRelation::Unrelated
        );
        assert_eq!(
            index_scope_relation("/a/bc", true, "/a/b", true),
            IndexScopeRelation::Unrelated
        );
        assert_eq!(
            index_scope_relation("/a", true, "/a", false),
            IndexScopeRelation::Supersede
        );
        assert_eq!(
            index_scope_relation("/a", false, "/a", true),
            IndexScopeRelation::Covered
        );
        assert_eq!(
            index_scope_relation("/a/b", false, "/a", true),
            IndexScopeRelation::Covered
        );
    }
}
