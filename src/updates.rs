use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::auth;
use crate::db::unix_now;
use crate::error::AppError;
use crate::state::AppState;

pub const API_URL: &str = "https://api.github.com/repos/Llesue/filehub/releases/latest";
pub const REPOSITORY: &str = "https://github.com/Llesue/filehub";
pub const RELEASES: &str = "https://github.com/Llesue/filehub/releases";
const MAX_BODY_BYTES: u64 = 256 * 1024;
const FAILURE_COOLDOWN_SECS: u64 = 300;

#[derive(Default)]
struct UpdateState {
    latest: Option<String>,
    checked_at: Option<i64>,
    attempted_at: Option<i64>,
    failed: bool,
    etag: Option<String>,
}

pub struct UpdateChecker {
    state: Mutex<UpdateState>,
    inflight: AtomicBool,
    api_url: String,
    client: reqwest::Client,
    found: AtomicBool,
}

impl UpdateChecker {
    pub fn new(api_url: impl Into<String>) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("FileHub")
            .build()?;
        Ok(Self {
            state: Mutex::new(UpdateState::default()),
            inflight: AtomicBool::new(false),
            api_url: api_url.into(),
            client,
            found: AtomicBool::new(false),
        })
    }

    pub fn snapshot(&self, enabled: bool, current: &str) -> Value {
        let guard = self.state.lock();
        let latest = guard.latest.clone();
        let update_available = latest
            .as_deref()
            .is_some_and(|latest| newer(latest, current));
        json!({
            "version": current,
            "repository": REPOSITORY,
            "releases": RELEASES,
            "check_enabled": enabled,
            "latest": latest,
            "update_available": update_available,
            "checked_at": guard.checked_at,
        })
    }

    /// Fire-and-forget refresh used by `GET /version`. Never blocks the request.
    pub fn maybe_refresh(
        self: &Arc<Self>,
        enabled: bool,
        interval_hours: i64,
        current: &str,
        events: Arc<crate::events::EventBus>,
    ) {
        if !enabled || self.found.load(Ordering::SeqCst) {
            return;
        }
        let now = unix_now();
        let due = {
            let guard = self.state.lock();
            guard.attempted_at.is_none_or(|at| {
                let elapsed = now.saturating_sub(at);
                if guard.failed {
                    // Back off after a failure without waiting the full check
                    // interval, but never retry on every /version request.
                    elapsed >= FAILURE_COOLDOWN_SECS as i64
                } else {
                    elapsed >= interval_hours.max(1) * 3600
                }
            })
        };
        if !due || self.inflight.swap(true, Ordering::SeqCst) {
            return;
        }
        let checker = Arc::clone(self);
        let current = current.to_owned();
        tokio::spawn(async move {
            match checker.refresh_once(&current).await {
                Ok(()) => {
                    if checker.available(&current) {
                        checker.publish(&events, &current);
                    }
                }
                Err(error) => tracing::debug!(error = %error, "update check failed"),
            }
            checker.inflight.store(false, Ordering::SeqCst);
        });
    }

    fn available(&self, current: &str) -> bool {
        self.snapshot(true, current)
            .get("update_available")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    fn publish(&self, events: &crate::events::EventBus, current: &str) -> bool {
        if !self.available(current) {
            return false;
        }
        if !self.found.swap(true, Ordering::SeqCst) {
            let latest = self.state.lock().latest.clone();
            events.publish_all(
                "updates.changed",
                json!({ "latest": latest, "available": true }),
            );
        }
        true
    }

    pub fn start_loop(self: &Arc<Self>, state: Arc<AppState>) {
        let checker = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                if checker.found.load(Ordering::SeqCst) {
                    break;
                }
                let settings = state.settings();
                if !settings.settings.updates.check_enabled {
                    tokio::time::sleep(Duration::from_secs(3600)).await;
                    continue;
                }
                let current = env!("CARGO_PKG_VERSION");
                let sleep_secs = if let Err(error) = checker.refresh_once(current).await {
                    tracing::debug!(error = %error, "background update check failed");
                    FAILURE_COOLDOWN_SECS
                } else {
                    if checker.publish(&state.events, current) {
                        break;
                    }
                    state
                        .settings()
                        .settings
                        .updates
                        .check_interval_hours
                        .max(1) as u64
                        * 3600
                };
                tokio::time::sleep(Duration::from_secs(sleep_secs)).await;
            }
        });
    }

    pub async fn refresh_now(&self, current: &str) -> anyhow::Result<()> {
        self.refresh_once(current).await
    }

    async fn refresh_once(&self, _current: &str) -> anyhow::Result<()> {
        let result = self.fetch_once().await;
        if result.is_err() {
            self.record_attempt();
        }
        result
    }

    async fn fetch_once(&self) -> anyhow::Result<()> {
        let etag = self.state.lock().etag.clone();
        let mut request = self
            .client
            .get(&self.api_url)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json");
        if let Some(etag) = etag {
            request = request.header(reqwest::header::IF_NONE_MATCH, etag);
        }
        let mut response = request.send().await?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_MODIFIED {
            self.record_success(None, None);
            return Ok(());
        }
        if !status.is_success() {
            anyhow::bail!("github returned {status}");
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_BODY_BYTES)
        {
            anyhow::bail!("github response too large");
        }
        let etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        // Never trust Content-Length alone: chunked responses may stream
        // without one, so enforce the cap while reading.
        let mut body_bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if body_bytes.len() as u64 + chunk.len() as u64 > MAX_BODY_BYTES {
                anyhow::bail!("github response too large");
            }
            body_bytes.extend_from_slice(&chunk);
        }
        let body: Value = serde_json::from_slice(&body_bytes)?;
        let tag = body
            .get("tag_name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Some(latest) = normalize_tag(tag) else {
            anyhow::bail!("invalid tag name");
        };
        self.record_success(Some(latest), etag);
        Ok(())
    }

    fn record_attempt(&self) {
        let mut guard = self.state.lock();
        guard.attempted_at = Some(unix_now());
        guard.failed = true;
    }

    fn record_success(&self, latest: Option<String>, etag: Option<String>) {
        let now = unix_now();
        let mut guard = self.state.lock();
        guard.attempted_at = Some(now);
        guard.checked_at = Some(now);
        guard.failed = false;
        if let Some(latest) = latest {
            guard.latest = Some(latest);
        }
        if let Some(etag) = etag {
            guard.etag = Some(etag);
        }
    }
}

fn normalize_tag(tag: &str) -> Option<String> {
    let tag = tag.strip_prefix('v').unwrap_or(tag);
    let mut parts = tag.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next()?.parse().ok()?;
    let patch: u64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(format!("{major}.{minor}.{patch}"))
}

fn parse_version(value: &str) -> Option<(u64, u64, u64)> {
    let value = value.strip_prefix('v').unwrap_or(value);
    let mut parts = value.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next()?.parse().ok()?;
    let patch: u64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Compare `major.minor.patch` versions. Returns `None` when either side is
/// not a plain version string, so callers never guess about upgrades.
pub fn compare_versions(left: &str, right: &str) -> Option<std::cmp::Ordering> {
    Some(parse_version(left)?.cmp(&parse_version(right)?))
}

fn newer(latest: &str, current: &str) -> bool {
    let Some(latest) = parse_version(latest) else {
        return false;
    };
    let Some(current) = parse_version(current) else {
        return false;
    };
    latest > current
}

pub async fn version(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let _current = auth::current_user(&state, &headers).await?;
    let snapshot = state.settings();
    let enabled = snapshot.settings.updates.check_enabled;
    state.updates.maybe_refresh(
        enabled,
        snapshot.settings.updates.check_interval_hours,
        env!("CARGO_PKG_VERSION"),
        Arc::clone(&state.events),
    );
    Ok(Json(
        state.updates.snapshot(enabled, env!("CARGO_PKG_VERSION")),
    ))
}

pub async fn admin_check(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_admin(&current)?;
    auth::require_csrf(&current, &headers)?;
    let snapshot = state.settings();
    if !snapshot.settings.updates.check_enabled {
        return Err(AppError::Conflict("updates are disabled".to_owned()));
    }
    if let Err(error) = state.updates.refresh_now(env!("CARGO_PKG_VERSION")).await {
        tracing::warn!(error = %error, "manual update check failed");
        return Err(AppError::BadRequest("update check failed".to_owned()));
    }
    state
        .updates
        .publish(&state.events, env!("CARGO_PKG_VERSION"));
    Ok(Json(
        state.updates.snapshot(true, env!("CARGO_PKG_VERSION")),
    ))
}

#[cfg(test)]
mod tests {
    use super::{newer, normalize_tag, parse_version};

    #[test]
    fn parses_strict_versions() {
        assert_eq!(parse_version("0.2.1"), Some((0, 2, 1)));
        assert_eq!(parse_version("v1.10.3"), Some((1, 10, 3)));
        assert_eq!(parse_version("0.2.0-rc1"), None);
        assert_eq!(parse_version("0.2"), None);
        assert_eq!(parse_version("x.y.z"), None);
    }

    #[test]
    fn normalizes_tags() {
        assert_eq!(normalize_tag("v0.2.1").as_deref(), Some("0.2.1"));
        assert_eq!(normalize_tag("0.2.1").as_deref(), Some("0.2.1"));
        assert_eq!(normalize_tag("v0.2.1-rc1"), None);
    }

    #[test]
    fn compares_versions() {
        assert!(newer("0.2.1", "0.2.0"));
        assert!(newer("0.10.0", "0.9.9"));
        assert!(!newer("0.2.0", "0.2.0"));
        assert!(!newer("0.1.9", "0.2.0"));
        assert!(!newer("bad", "0.2.0"));
    }
}
