use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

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
/// Report remote copy progress more often than the old 4 MiB steps so the
/// progress card stays responsive; JobContext::report still throttles DB
/// writes to roughly once per second.
const PROGRESS_REPORT_BYTES: u64 = 512 * 1024;

/// A comparative probe must be large enough to see steady-state throughput.
/// The total is split into two equal windows after a warm-up prefix.
const PROBE_MIN_TOTAL_BYTES: u64 = 2 * 1024 * 1024;
const PROBE_MAX_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
const PROBE_MAX_WARMUP_BYTES: u64 = 2 * 1024 * 1024;
/// Negative decisions (relay won) are re-probed sooner than positive ones.
const NEGATIVE_DECISION_SECONDS: u64 = 60;

fn probe_plan(job_bytes: u64) -> (u64, u64) {
    let chunk = crate::federation::data::CHUNK as u64;
    let total = (job_bytes / 8)
        .clamp(PROBE_MIN_TOTAL_BYTES, PROBE_MAX_TOTAL_BYTES)
        .max(chunk * 3);
    let warmup = ((total / 4).clamp(chunk, PROBE_MAX_WARMUP_BYTES))
        .min(total.saturating_sub(chunk * 2))
        / chunk
        * chunk;
    let window = ((total.saturating_sub(warmup)) / 2 / chunk * chunk).max(chunk);
    (warmup, window)
}

async fn measure_path(
    session: &mut crate::federation::data::DataSession,
    for_write: bool,
    warmup: u64,
    window: u64,
    rx_probe: bool,
) -> Result<[f64; 2], AppError> {
    if for_write {
        if rx_probe {
            session.probe_upload_windows_rx(warmup, window).await
        } else {
            session.probe_upload_windows(warmup, window).await
        }
    } else {
        session.probe_download_windows(warmup, window).await
    }
}

fn average(rates: [f64; 2]) -> f64 {
    (rates[0] + rates[1]) / 2.0
}

async fn open_ws_session(
    base: &str,
    token: &str,
    grant: i64,
    allow_loopback: bool,
    allow_plaintext_lan: bool,
) -> Option<crate::federation::data::DataSession> {
    match crate::federation::data::DataSession::connect_ws(
        base,
        token,
        grant,
        allow_loopback,
        allow_plaintext_lan,
    )
    .await
    {
        Ok(session) => Some(session),
        Err(error) => {
            tracing::warn!(%error, "data websocket connect failed");
            None
        }
    }
}

async fn open_rtc_session(
    state: &Arc<AppState>,
    base: &str,
    token: &str,
    grant: i64,
    prefix: &str,
) -> Option<crate::federation::data::DataSession> {
    let settings = state.settings();
    state.transport_stats.lock().rtc_attempts += 1;
    let federation = &settings.settings.federation;

    // Prefer a public srflx path over the physical interface. A wildcard bind
    // would also collect overlay/TUN host candidates; ICE prefers those, and
    // when the overlay is itself a TCP tunnel WebRTC can never beat the
    // WebSocket relay. The wildcard attempt below remains the fallback.
    let public_stun = if federation.webrtc_public_first && !federation.stun_servers.is_empty() {
        crate::stun::select_first_cached(&federation.stun_servers, crate::stun::PROBE_TIMEOUT).await
    } else {
        None
    };
    if let Some(stun_server) = public_stun.as_ref()
        && let Some(bind) = crate::federation::webrtc::default_bind_addr()
    {
        let bind_addrs = [bind.clone()];
        let stun_list = [stun_server.clone()];
        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_secs(4),
            crate::federation::webrtc::connect(
                base,
                token,
                grant,
                &stun_list,
                Some(&bind_addrs),
                crate::federation::webrtc::PathMode::Public,
                federation.allow_loopback,
                federation.allow_plaintext_lan,
            ),
        )
        .await;
        match result {
            Ok(Ok(Some(link))) => {
                tracing::info!(
                    peer = %base,
                    path = "public",
                    bind = %bind,
                    stun = %stun_server,
                    elapsed_ms = started.elapsed().as_millis(),
                    "using webrtc data channel"
                );
                state.transport_stats.lock().rtc_connected += 1;
                return Some(crate::federation::data::DataSession::from_link(
                    link,
                    grant,
                    prefix.to_owned(),
                ));
            }
            Ok(Ok(None)) => {
                tracing::debug!(
                    peer = %base,
                    bind = %bind,
                    stun = %stun_server,
                    "public webrtc path unavailable"
                );
            }
            Ok(Err(error)) => {
                tracing::warn!(
                    peer = %base,
                    bind = %bind,
                    stun = %stun_server,
                    %error,
                    "public webrtc path failed"
                );
            }
            Err(_) => {
                tracing::warn!(
                    peer = %base,
                    bind = %bind,
                    stun = %stun_server,
                    "public webrtc path timed out"
                );
            }
        }
    } else if federation.webrtc_public_first && !federation.stun_servers.is_empty() {
        tracing::debug!(
            peer = %base,
            "no STUN server responded; skipping public webrtc path"
        );
    }

    let started = std::time::Instant::now();
    match tokio::time::timeout(
        Duration::from_secs(8),
        crate::federation::webrtc::connect(
            base,
            token,
            grant,
            &[],
            None,
            crate::federation::webrtc::PathMode::Overlay,
            federation.allow_loopback,
            federation.allow_plaintext_lan,
        ),
    )
    .await
    {
        Ok(Ok(Some(link))) => {
            tracing::info!(
                peer = %base,
                path = "overlay",
                elapsed_ms = started.elapsed().as_millis(),
                "using webrtc data channel"
            );
            state.transport_stats.lock().rtc_connected += 1;
            Some(crate::federation::data::DataSession::from_link(
                link,
                grant,
                prefix.to_owned(),
            ))
        }
        Ok(Ok(None)) => {
            tracing::debug!(peer = %base, "webrtc negotiation unavailable");
            None
        }
        Ok(Err(error)) => {
            tracing::warn!(peer = %base, %error, "webrtc negotiation failed");
            None
        }
        Err(_) => {
            tracing::warn!(peer = %base, "webrtc negotiation timed out");
            None
        }
    }
}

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
    ctx: JobContext,
    cache: std::collections::HashMap<i64, Option<crate::federation::data::DataSession>>,
    force_ws: std::collections::HashSet<i64>,
}

impl DataSessions {
    fn new(
        state: Arc<AppState>,
        user_id: i64,
        instance_id: String,
        job_bytes: u64,
        ctx: JobContext,
    ) -> Self {
        Self {
            state,
            user_id,
            instance_id,
            job_bytes,
            ctx,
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
        let mut prefix = String::new();
        let mut direct = false;
        if mount.chain_depth > 0 && has_capability(&mount, "direct-session") {
            match client
                .direct_session(mount.grant_id, &self.instance_id, None, None)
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
                        prefix = value
                            .get("prefix")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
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

        let probe_upload_rx = has_capability(&mount, "probe-upload-rx");
        let mut cached = self.cached_decision(root.id, for_write);
        let may_probe = cached.is_none()
            && settings.settings.federation.webrtc
            && settings.settings.federation.webrtc_probe
            && self.job_bytes >= settings.settings.federation.webrtc_min_job_bytes
            && !self.force_ws.contains(&root.id)
            && has_capability(&mount, crate::federation::webrtc::CAPABILITY)
            && (!for_write || probe_upload_rx);
        let probe_lock = may_probe.then(|| self.state.data_probe_lock(root.id, for_write));
        let _probe_guard = match probe_lock.as_ref() {
            Some(lock) => Some(lock.lock().await),
            None => None,
        };
        if may_probe {
            cached = self.cached_decision(root.id, for_write);
        }
        if cached.is_some() {
            self.stat(|stats| stats.cache_hits += 1);
        }
        let prefer_rtc = cached.as_ref().is_some_and(|decision| decision.use_rtc);
        let cached_relay = cached.as_ref().is_some_and(|decision| !decision.use_rtc);
        let ws_possible = settings.settings.federation.data_ws
            && has_capability(&mount, crate::federation::data::CAPABILITY);
        let mut allow_rtc = settings.settings.federation.webrtc
            && self.job_bytes >= settings.settings.federation.webrtc_min_job_bytes
            && !self.force_ws.contains(&root.id)
            && !cached_relay
            && has_capability(&mount, crate::federation::webrtc::CAPABILITY)
            // Upload direction needs receiver-side timing; an older peer only
            // reports local enqueue speed, which can be wildly optimistic.
            && (!for_write || probe_upload_rx);

        if let Some(entry) = self.state.data_pool.lock().remove(&(self.user_id, root.id))
            && entry.idle_since.elapsed() <= crate::federation::data::POOL_IDLE
        {
            let kind = entry.session.kind();
            let matches_choice = match cached {
                Some(decision) => {
                    (kind == crate::federation::data::DataKind::WebRtc) == decision.use_rtc
                }
                None => true,
            };
            if matches_choice {
                let mut session = entry.session;
                session.set_limits(
                    settings.settings.federation.transfer_stall_seconds,
                    settings.settings.federation.transfer_min_kbps,
                );
                self.cache.insert(root.id, Some(session));
                self.stat(|stats| stats.reused_sessions += 1);
                self.ctx.set_transport(
                    Some(if kind == crate::federation::data::DataKind::WebRtc {
                        "webrtc"
                    } else {
                        "http"
                    }),
                    "selected",
                    None,
                );
                tracing::debug!(mount = mount.id, "reusing pooled data session");
                return true;
            }
        }

        // The relay path is the baseline. A direct path is only considered when
        // the job is large enough to amortize ICE and two probe windows.
        let mut ws = None;
        if ws_possible {
            self.ctx.set_transport(
                Some("http"),
                if allow_rtc && settings.settings.federation.webrtc_probe {
                    "probe"
                } else {
                    "connect"
                },
                None,
            );
            ws = open_ws_session(
                &base,
                &token,
                grant,
                settings.settings.federation.allow_loopback,
                settings.settings.federation.allow_plaintext_lan,
            )
            .await;
            if ws.is_none() {
                tracing::warn!(mount = mount.id, "data websocket connect failed");
            }
        }

        if ws.is_none() {
            // No relay data plane. WebRTC is the only session path; it is
            // allowed here regardless of the advantage rule.
            if !allow_rtc {
                self.cache.insert(root.id, None);
                return false;
            }
            self.ctx.set_transport(Some("webrtc"), "connect", None);
            let Some(mut rtc) = open_rtc_session(&self.state, &base, &token, grant, &prefix).await
            else {
                self.cache.insert(root.id, None);
                return false;
            };
            rtc.set_limits(
                settings.settings.federation.transfer_stall_seconds,
                settings.settings.federation.transfer_min_kbps,
            );
            self.stat(|stats| stats.rtc_selected += 1);
            self.ctx.set_transport(Some("webrtc"), "selected", None);
            self.cache.insert(root.id, Some(rtc));
            return true;
        }

        let Some(mut ws) = ws else {
            self.cache.insert(root.id, None);
            return false;
        };
        ws.set_limits(
            settings.settings.federation.transfer_stall_seconds,
            settings.settings.federation.transfer_min_kbps,
        );
        if prefer_rtc && allow_rtc {
            // A cached direct decision is trusted for its short TTL; probing
            // again on every file would cost more than the handshake saved.
            self.ctx.set_transport(Some("webrtc"), "connect", None);
            if let Some(mut rtc) =
                open_rtc_session(&self.state, &base, &token, grant, &prefix).await
            {
                rtc.set_limits(
                    settings.settings.federation.transfer_stall_seconds,
                    settings.settings.federation.transfer_min_kbps,
                );
                self.stat(|stats| stats.rtc_selected += 1);
                self.ctx.set_transport(Some("webrtc"), "selected", None);
                self.cache.insert(root.id, Some(rtc));
                return true;
            }
            allow_rtc = false;
            self.store_decision(root.id, for_write, false, 0.0, 0.0, "connect_failed");
        }
        if !allow_rtc || !settings.settings.federation.webrtc_probe {
            // WS/HTTP is the policy default. A direct-only fallback was handled
            // above; without a probe there is no evidence that RTC is faster.
            self.stat(|stats| stats.relay_selected += 1);
            self.ctx.set_transport(Some("http"), "selected", None);
            self.cache.insert(root.id, Some(ws));
            return true;
        }

        // Connect WebRTC first: when it is unavailable there is no need to
        // spend probe bandwidth on the relay. Once both paths exist, measure
        // their windows concurrently so the decision costs one probe instead
        // of two serial probes.
        self.ctx.set_transport(Some("webrtc"), "connect", None);
        let Some(mut rtc) = open_rtc_session(&self.state, &base, &token, grant, &prefix).await
        else {
            self.stat(|stats| stats.relay_selected += 1);
            self.store_decision(root.id, for_write, false, 0.0, 0.0, "connect_failed");
            self.ctx
                .set_transport(Some("http"), "fallback", Some("webrtc_connect_failed"));
            self.cache.insert(root.id, Some(ws));
            return true;
        };
        rtc.set_limits(
            settings.settings.federation.transfer_stall_seconds,
            settings.settings.federation.transfer_min_kbps,
        );
        let (warmup, window) = probe_plan(self.job_bytes);
        self.ctx.set_transport(Some("http"), "probe", None);
        let (relay_probe, rtc_probe) = tokio::join!(
            measure_path(
                &mut ws,
                for_write,
                warmup,
                window,
                for_write && probe_upload_rx,
            ),
            measure_path(
                &mut rtc,
                for_write,
                warmup,
                window,
                for_write && probe_upload_rx,
            )
        );
        let relay_rates = match relay_probe {
            Ok(rates) => Some(rates),
            Err(error) => {
                tracing::warn!(mount = mount.id, %error, "relay probe failed");
                self.stat(|stats| stats.probe_failed += 1);
                None
            }
        };
        let rtc_rates = match rtc_probe {
            Ok(rates) => rates,
            Err(error) => {
                tracing::warn!(mount = mount.id, %error, "webrtc probe failed");
                self.stat(|stats| stats.probe_failed += 1);
                self.store_decision(
                    root.id,
                    for_write,
                    false,
                    0.0,
                    relay_rates.map(average).unwrap_or_default(),
                    "probe_failed",
                );
                self.ctx
                    .set_transport(Some("http"), "fallback", Some("webrtc_probe_failed"));
                self.cache.insert(root.id, Some(ws));
                return true;
            }
        };
        self.stat(|stats| stats.probe_passed += 1);

        let relay_window = relay_rates.unwrap_or([0.0; 2]);
        let advantage = settings.settings.federation.webrtc_advantage;
        let rtc_min = settings.settings.federation.webrtc_min_mbps;
        let faster = relay_window
            .iter()
            .zip(rtc_rates.iter())
            .all(|(relay, direct)| *direct >= *relay * advantage)
            && rtc_rates.iter().all(|rate| *rate >= rtc_min);
        tracing::info!(
            mount = mount.id,
            direction = if for_write { "upload" } else { "download" },
            relay_mbps = format!("{:.2}", average(relay_window)),
            rtc_mbps = format!("{:.2}", average(rtc_rates)),
            advantage,
            faster,
            "comparative data path probe"
        );
        if faster {
            self.stat(|stats| stats.rtc_selected += 1);
            self.store_decision(
                root.id,
                for_write,
                true,
                average(rtc_rates),
                average(relay_window),
                "faster",
            );
            self.ctx.set_transport(Some("webrtc"), "selected", None);
            self.cache.insert(root.id, Some(rtc));
            return true;
        }
        self.stat(|stats| stats.probe_slow += 1);
        self.stat(|stats| stats.relay_selected += 1);
        self.store_decision(
            root.id,
            for_write,
            false,
            average(rtc_rates),
            average(relay_window),
            "not_faster",
        );
        self.ctx.set_transport(
            Some("http"),
            "selected",
            Some(if rtc_rates.iter().any(|rate| *rate < rtc_min) {
                "webrtc_too_slow"
            } else {
                "relay_faster"
            }),
        );
        self.cache.insert(root.id, Some(ws));
        true
    }

    fn cached_decision(
        &self,
        root_id: i64,
        for_write: bool,
    ) -> Option<crate::state::DirectPathDecision> {
        let ttl = self
            .state
            .settings()
            .settings
            .federation
            .direct_failure_seconds;
        if ttl == 0 {
            return None;
        }
        let cache = self.state.data_path_cache.lock();
        cache
            .get(&(root_id, for_write))
            .filter(|decision| {
                let limit = if decision.use_rtc {
                    ttl
                } else {
                    ttl.min(NEGATIVE_DECISION_SECONDS)
                };
                decision.measured_at.elapsed() < Duration::from_secs(limit)
            })
            .cloned()
    }

    fn store_decision(
        &self,
        root_id: i64,
        for_write: bool,
        use_rtc: bool,
        rtc_mbps: f64,
        relay_mbps: f64,
        reason: &'static str,
    ) {
        if self
            .state
            .settings()
            .settings
            .federation
            .direct_failure_seconds
            == 0
        {
            return;
        }
        self.state.data_path_cache.lock().insert(
            (root_id, for_write),
            crate::state::DirectPathDecision {
                use_rtc,
                rtc_mbps,
                relay_mbps,
                reason,
                measured_at: Instant::now(),
            },
        );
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

    fn note_direct_failure(&self, root_id: i64, for_write: bool, reason: &'static str) {
        self.store_decision(root_id, for_write, false, 0.0, 0.0, reason);
    }

    fn note_direct_success(&self, root_id: i64, for_write: bool) {
        self.store_decision(root_id, for_write, true, 0.0, 0.0, "healthy");
    }

    /// Drop the RTC path for this root and reconnect over the WebSocket
    /// tunnel. Returns false when the peer has no usable WS transport.
    fn disable_rtc(&mut self, root_id: i64, for_write: bool) {
        self.cache.remove(&root_id);
        self.force_ws.insert(root_id);
        self.note_direct_failure(root_id, for_write, "midstream_failed");
    }

    async fn fallback_ws(&mut self, root: &Root, for_write: bool) -> bool {
        self.disable_rtc(root.id, for_write);
        self.ensure(root, for_write).await
    }

    fn note_stall(&self, root_id: i64, for_write: bool) {
        self.stat(|stats| stats.midstream_stalls += 1);
        self.note_direct_failure(root_id, for_write, "stalled");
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
    // Walk iteratively. Child directory metadata comes from the directory
    // listing itself, so each directory costs one list request instead of an
    // extra stat request per directory.
    let mut stack = vec![(path.to_owned(), relative.to_owned(), depth)];
    while let Some((directory, dir_relative, dir_depth)) = stack.pop() {
        let mut cursor: Option<String> = None;
        loop {
            let page = client
                .list(grant, &directory, cursor.as_deref(), 1000, "name", "asc")
                .await
                .map_err(|error| error.into_app())?;
            let items = page
                .get("entries")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for item in items {
                let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
                if name.is_empty()
                    || name == "."
                    || name == ".."
                    || name.contains('/')
                    || name.contains('\\')
                    || name.contains('\0')
                {
                    return Err(AppError::invalid_path("invalid remote entry name"));
                }
                if entries.len() >= MAX_ENTRIES {
                    return Err(AppError::too_large("transfer contains too many entries"));
                }
                let child_relative = join(&dir_relative, name);
                let child_path = join(&directory, name);
                let child_modified = item
                    .get("modified")
                    .and_then(Value::as_i64)
                    .unwrap_or_default();
                if item.get("is_dir").and_then(Value::as_bool) == Some(true) {
                    if dir_depth + 1 > MAX_DEPTH {
                        return Err(AppError::bad_request("directory tree is too deep"));
                    }
                    entries.push(Entry {
                        relative: child_relative.clone(),
                        source: child_path.clone(),
                        is_dir: true,
                        size: 0,
                        modified: child_modified,
                    });
                    stack.push((child_path, child_relative, dir_depth + 1));
                } else {
                    entries.push(Entry {
                        relative: child_relative,
                        source: child_path,
                        is_dir: false,
                        size: item.get("size").and_then(Value::as_u64).unwrap_or(0),
                        modified: child_modified,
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

async fn create_local_writer(
    target: PathBuf,
    modified: Option<i64>,
) -> Result<LocalWriter, AppError> {
    let target = if target.exists() {
        crate::fsops::unique_target(&target)
    } else {
        target
    };
    let parent = target
        .parent()
        .ok_or_else(|| AppError::invalid_path("destination has no parent"))?;
    let temp = parent.join(format!(
        ".filehub-transfer-{}.part",
        crate::auth::random_token(8)
    ));
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .await
        .map_err(crate::fsops::io_error)?;
    Ok(LocalWriter {
        file,
        temp,
        target,
        written: 0,
        modified,
    })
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
        let LocalWriter {
            file,
            temp,
            target,
            written,
            modified,
        } = self;
        let result = async {
            file.sync_all().await.map_err(crate::fsops::io_error)?;
            drop(file);
            if let Some(modified) = modified
                && let Some(modified) = std::time::UNIX_EPOCH
                    .checked_add(std::time::Duration::from_secs(modified.max(0) as u64))
            {
                crate::fsops::set_mtime(&temp, modified)?;
            }
            tokio::fs::rename(&temp, &target)
                .await
                .map_err(crate::fsops::io_error)?;
            Ok::<(), AppError>(())
        }
        .await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(&temp).await;
        }
        result.map(|_| written)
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
            let settings = state.settings();
            match crate::federation::data::download(
                client.base_url(),
                token,
                mount.grant_id,
                source_relative,
                offset,
                settings.settings.federation.allow_loopback,
                settings.settings.federation.allow_plaintext_lan,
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
                let settings = state.settings();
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
                    settings.settings.federation.allow_loopback,
                    settings.settings.federation.allow_plaintext_lan,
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
        if !Box::pin(sessions.ensure(dest_root, true)).await {
            return Ok(None);
        }
        let (parent, filename) = dest_relative
            .rsplit_once('/')
            .unwrap_or(("", dest_relative));
        let mtime = preserve_mtime.then_some(modified);
        let base = *copied;
        let cancel = ctx.token();
        if source_root.is_remote() {
            if !Box::pin(sessions.ensure(source_root, false)).await {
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
                if sent.saturating_sub(last) >= PROGRESS_REPORT_BYTES || sent == size {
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
                        sessions.note_direct_success(source_root.id, false);
                    }
                    if dest_session.kind() == crate::federation::data::DataKind::WebRtc {
                        sessions.note_direct_success(dest_root.id, true);
                    }
                    sessions.restore(source_root.id, source_session);
                    sessions.restore(dest_root.id, dest_session);
                    *copied = base.saturating_add(total);
                    return Ok(Some(()));
                }
                (Err(error), _) | (_, Err(error)) => {
                    sessions.disable_rtc(source_root.id, false);
                    sessions.disable_rtc(dest_root.id, true);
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
                    if sent.saturating_sub(last) >= PROGRESS_REPORT_BYTES || sent == size {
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
                            sessions.note_direct_success(dest_root.id, true);
                        }
                        sessions.restore(dest_root.id, session);
                        *copied = base.saturating_add(total_written);
                        return Ok(Some(()));
                    }
                    Err(crate::federation::data::SessionError::Stalled {
                        offset: at,
                        upload_id: Some(upload_id),
                    }) if session.kind() == crate::federation::data::DataKind::WebRtc => {
                        sessions.note_stall(dest_root.id, true);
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
                        sessions.disable_rtc(dest_root.id, true);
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
        if !Box::pin(sessions.ensure(source_root, false)).await {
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
        let mut writer =
            create_local_writer(resolved.absolute, preserve_mtime.then_some(modified)).await?;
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
                        if bytes.saturating_sub(last) >= PROGRESS_REPORT_BYTES || bytes == size {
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
                        sessions.disable_rtc(source_root.id, false);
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
                        sessions.note_direct_success(source_root.id, false);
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
                    sessions.disable_rtc(source_root.id, false);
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
    let copied_data = Box::pin(copy_one_data(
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
    ));
    if copied_data.await?.is_some() {
        return Ok(());
    }
    if (source_root.is_remote() || dest_root.is_remote())
        && ctx.current_phase().is_none_or(|phase| phase == "probe")
    {
        ctx.set_transport(Some("http"), "selected", None);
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
        Writer::Local(
            create_local_writer(resolved.absolute, preserve_mtime.then_some(modified)).await?,
        )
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
        let resolved = crate::authz::resolve_entry(state, user_id, root.id, path, true).await?;
        tokio::task::spawn_blocking(move || {
            crate::fsops::remove_path(&resolved.entry_path, &resolved.relative)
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
    let resolved = crate::authz::resolve_entry(state, user_id, root.id, relative, true).await?;
    if resolved.leaf_symlink {
        return Ok(());
    }
    let path = resolved.entry_path;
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
    if source_root.is_remote() || dest_root.is_remote() {
        ctx.set_transport(None, "probe", None);
    } else {
        ctx.set_transport(Some("local"), "transfer", None);
    }
    let mut sessions = DataSessions::new(
        Arc::clone(&state),
        user_id,
        instance_id,
        total_bytes,
        ctx.clone(),
    );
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
        let file_name = entry.relative.rsplit('/').next().unwrap_or(&entry.relative);
        ctx.file_started(file_name, &relative, entry.size);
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
            Ok(()) => {
                ctx.file_finished("done");
                done += 1;
            }
            Err(AppError::Cancelled) => {
                ctx.file_finished("failed");
                return Err(AppError::Cancelled);
            }
            Err(error) => {
                ctx.file_finished("failed");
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

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn probe_plan_is_chunk_aligned_and_bounded() {
        let chunk = crate::federation::data::CHUNK as u64;
        for size in [16 * 1024 * 1024_u64, 64 * 1024 * 1024, 1024 * 1024 * 1024] {
            let (warmup, window) = probe_plan(size);
            assert_eq!(warmup % chunk, 0);
            assert_eq!(window % chunk, 0);
            assert!(warmup + window * 2 <= PROBE_MAX_TOTAL_BYTES + chunk);
            assert!(warmup >= chunk);
            assert!(window >= chunk);
        }
    }
}
