use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub listen: SocketAddr,
    pub db_path: PathBuf,
    pub users_root: PathBuf,
    pub cache_dir: PathBuf,
    pub thumbnails: ThumbnailsSettings,
    pub preview: PreviewSettings,
    pub symlinks: SymlinkSettings,
    pub index: IndexSettings,
    pub hash: HashSettings,
    pub uploads: UploadSettings,
    pub downloads: DownloadSettings,
    pub editor: EditorSettings,
    pub ui: UiSettings,
    pub security: SecuritySettings,
    pub jobs: JobsSettings,
    pub log: LogSettings,
    pub media: MediaSettings,
    pub federation: FederationSettings,
    pub updates: UpdatesSettings,
    pub default_quota_bytes: i64,
    /// Maximum number of files+directories per user home. 0 disables the limit.
    pub max_entries_per_user: u64,
    pub terminal_enabled: bool,
    pub show_hidden_default: bool,
    pub upload_conflict_default: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([0, 0, 0, 0], 8080)),
            db_path: crate::platform::default_data_dir().join("filehub.db"),
            users_root: crate::platform::default_data_dir().join("users"),
            cache_dir: crate::platform::default_data_dir().join("cache"),
            thumbnails: ThumbnailsSettings::default(),
            preview: PreviewSettings::default(),
            symlinks: SymlinkSettings::default(),
            index: IndexSettings::default(),
            hash: HashSettings::default(),
            uploads: UploadSettings::default(),
            downloads: DownloadSettings::default(),
            editor: EditorSettings::default(),
            ui: UiSettings::default(),
            security: SecuritySettings::default(),
            jobs: JobsSettings::default(),
            log: LogSettings::default(),
            media: MediaSettings::default(),
            federation: FederationSettings::default(),
            updates: UpdatesSettings::default(),
            default_quota_bytes: 15 * 1024 * 1024 * 1024,
            max_entries_per_user: 1_000_000,
            terminal_enabled: true,
            show_hidden_default: true,
            upload_conflict_default: "rename".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ThumbnailsSettings {
    pub enabled: bool,
    pub workers: usize,
    /// Reserved workers for full-size preview thumbnails. List thumbnails use
    /// the remaining workers, so scrolling a folder cannot block a preview.
    pub preview_workers: usize,
    /// Long-edge limit for lightbox preview thumbnails (512..=4096).
    pub preview_edge: u32,
    pub max_source_bytes: u64,
    pub max_pixels: u64,
    pub jpeg_max_pixels: u64,
    pub video: bool,
    pub avif: bool,
    pub video_seek_seconds: u64,
    pub video_seek_percent: u32,
    pub video_timeout_secs: u64,
    pub cache_max_bytes: u64,
    /// Build 1:1 tiles for images whose estimated decode cost exceeds the
    /// trigger. Tiles make huge progressive JPEG, PNG and TIFF files cheap to
    /// pan at 100%.
    pub tile_cache: bool,
    pub tile_trigger_ms: u32,
    pub tile_min_pixels: u64,
    pub tile_max_pixels: u64,
    pub tile_size: u32,
    pub tile_cache_max_bytes: u64,
    pub tile_cache_max_age_days: u64,
    pub tile_max_file_bytes: u64,
    pub tile_ms_per_mp_progressive: f32,
    pub tile_ms_per_mp_tiff: f32,
    pub tile_ms_per_mp_png: f32,
    pub tile_ms_per_mp_other: f32,
    pub tile_cpu_max_percent: f32,
}

impl Default for ThumbnailsSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            workers: 5,
            preview_workers: 1,
            preview_edge: 2048,
            max_source_bytes: 512 * 1024 * 1024,
            max_pixels: 50_000_000,
            jpeg_max_pixels: 1_000_000_000,
            video: true,
            avif: true,
            video_seek_seconds: 1,
            video_seek_percent: 33,
            video_timeout_secs: 15,
            cache_max_bytes: 2 * 1024 * 1024 * 1024,
            tile_cache: true,
            tile_trigger_ms: 500,
            tile_min_pixels: 8_000_000,
            tile_max_pixels: 300_000_000,
            tile_size: 1024,
            tile_cache_max_bytes: 5 * 1024 * 1024 * 1024,
            tile_cache_max_age_days: 7,
            tile_max_file_bytes: 1024 * 1024 * 1024,
            tile_ms_per_mp_progressive: 8.0,
            tile_ms_per_mp_tiff: 20.0,
            tile_ms_per_mp_png: 3.0,
            tile_ms_per_mp_other: 4.0,
            tile_cpu_max_percent: 65.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PreviewSettings {
    /// Enter the 360° panorama viewer automatically for 2:1 images.
    pub auto_panorama: bool,
}

impl Default for PreviewSettings {
    fn default() -> Self {
        Self {
            auto_panorama: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SymlinkSettings {
    pub allow_create: bool,
    pub follow_in_index: bool,
    pub follow_admin_links: bool,
    pub max_depth: usize,
    pub max_hops: usize,
}

impl Default for SymlinkSettings {
    fn default() -> Self {
        Self {
            allow_create: true,
            follow_in_index: false,
            follow_admin_links: true,
            max_depth: 32,
            max_hops: 40,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct IndexSettings {
    pub ignore: Vec<String>,
    pub max_entries_per_dir: usize,
    pub auto_index_on_browse: bool,
    pub scheduled_scans: bool,
    pub quick_scan_minutes: u64,
    pub full_scan_hours: u64,
    pub settle_seconds: u64,
    pub max_defer_seconds: u64,
    pub scan_budget_seconds: u64,
    pub job_stall_seconds: u64,
    pub queue_timeout_seconds: u64,
    pub hotness_ttl_seconds: u64,
    pub background_scan_hours: u64,
    pub max_pending: usize,
    pub watch_enabled: bool,
}

impl Default for IndexSettings {
    fn default() -> Self {
        Self {
            ignore: vec![".git".into(), "node_modules".into(), "@eaDir".into()],
            max_entries_per_dir: 200_000,
            auto_index_on_browse: true,
            scheduled_scans: true,
            quick_scan_minutes: 60,
            full_scan_hours: 24,
            settle_seconds: 20,
            max_defer_seconds: 600,
            scan_budget_seconds: 60,
            job_stall_seconds: 180,
            queue_timeout_seconds: 600,
            hotness_ttl_seconds: 3600,
            background_scan_hours: 24,
            max_pending: 10_000,
            watch_enabled: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HashSettings {
    pub workers: usize,
    pub max_file_bytes: u64,
    pub upload_verify_max_bytes: u64,
    pub per_user_concurrency: usize,
    pub per_user_queue: usize,
    pub queue_max: usize,
    pub wait_timeout_ms: u64,
}

impl Default for HashSettings {
    fn default() -> Self {
        Self {
            workers: 2,
            max_file_bytes: 20 * 1024 * 1024 * 1024,
            upload_verify_max_bytes: 64 * 1024 * 1024,
            per_user_concurrency: 2,
            per_user_queue: 128,
            queue_max: 512,
            wait_timeout_ms: 5000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UploadSettings {
    pub max_file_bytes: u64,
    pub chunk_size: u64,
    pub session_ttl_hours: u64,
    pub concurrency_per_user: usize,
}

impl Default for UploadSettings {
    fn default() -> Self {
        Self {
            max_file_bytes: 10 * 1024 * 1024 * 1024,
            chunk_size: 8 * 1024 * 1024,
            session_ttl_hours: 24,
            // Paused uploads keep their session, so the limit must be well above
            // the three concurrent transfers the UI runs.
            concurrency_per_user: 32,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadSettings {
    pub zip_max_bytes: u64,
    pub zip_max_files: usize,
    pub zip_concurrency: usize,
    pub unzip_max_entries: usize,
    pub unzip_max_bytes: u64,
    pub unzip_max_entry_bytes: u64,
    pub unzip_max_ratio: u64,
    pub unzip_ratio_check_bytes: u64,
}

impl Default for DownloadSettings {
    fn default() -> Self {
        Self {
            zip_max_bytes: 2 * 1024 * 1024 * 1024,
            zip_max_files: 1000,
            zip_concurrency: 1,
            unzip_max_entries: 1000,
            unzip_max_bytes: 2 * 1024 * 1024 * 1024,
            unzip_max_entry_bytes: 2 * 1024 * 1024 * 1024,
            unzip_max_ratio: 200,
            unzip_ratio_check_bytes: 64 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaSettings {
    pub audio_transcode: bool,
    pub audio_cache_max_bytes: u64,
}

impl Default for MediaSettings {
    fn default() -> Self {
        Self {
            audio_transcode: true,
            audio_cache_max_bytes: 5 * 1024 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorSettings {
    pub enabled: bool,
    pub max_file_bytes: u64,
    /// Files up to this size open in lightweight plain-text edit mode; larger
    /// text files open in the read-only chunked viewer.
    pub large_edit_max_bytes: u64,
}

impl Default for EditorSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_file_bytes: 2 * 1024 * 1024,
            large_edit_max_bytes: 8 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSettings {
    pub default_theme: String,
    pub default_locale: String,
    pub locales: Vec<String>,
    pub brand_name: String,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            default_theme: "system".into(),
            default_locale: "en".into(),
            locales: vec!["zh-CN".into(), "en".into()],
            brand_name: "FileHub".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SecuritySettings {
    pub session_ttl_hours: u64,
    pub cookie_secure: bool,
    pub trusted_proxies: Vec<String>,
    pub public_rate_limit_per_minute: u32,
}

impl Default for SecuritySettings {
    fn default() -> Self {
        Self {
            session_ttl_hours: 168,
            cookie_secure: false,
            // A reverse proxy on the same host connects over loopback. Trust
            // it by default so forwarded client addresses are not lost; only
            // processes on this machine can reach the listener through
            // loopback, so this does not let remote clients spoof the header.
            trusted_proxies: vec!["127.0.0.1/32".into(), "::1/128".into()],
            public_rate_limit_per_minute: 240,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FederationSettings {
    /// Allow users to mount directories from another FileHub instance.
    pub enabled_outbound: bool,
    /// Allow users to expose their own directories to other instances.
    pub enabled_inbound: bool,
    /// Allow plain HTTP targets on private networks.
    pub allow_plaintext_lan: bool,
    /// Allow connecting to loopback. Development only.
    pub allow_loopback: bool,
    pub max_mounts_per_user: u32,
    pub max_grants_per_user: u32,
    /// Maximum chained-sharing depth. 0 means unlimited, capped at 32 in code.
    pub max_chain_depth: u32,
    /// Concurrent streams per mount.
    pub stream_concurrency: usize,
    /// Debounce for background directory revalidation.
    pub revalidate_seconds: i64,
    /// Global metadata cache budget, in entries.
    pub cache_entries: usize,
    pub request_timeout_seconds: u64,
    pub thumb_timeout_seconds: u64,
    pub search_timeout_seconds: u64,
    /// Per-peer budget for interactive search fan-out.
    pub search_interactive_timeout_ms: u64,
    pub thumb_warm: bool,
    pub warm_batch: usize,
    /// Use the dedicated WebSocket data plane when the peer supports it.
    pub data_ws: bool,
    /// Try a direct WebRTC data channel before the WebSocket tunnel.
    pub webrtc: bool,
    /// Probe actual WebRTC goodput before using it for a large transfer.
    pub webrtc_probe: bool,
    /// Try a public srflx path over the default-route interface before falling
    /// back to the wildcard bind used for LAN and overlay host candidates.
    /// Requires at least one STUN server.
    pub webrtc_public_first: bool,
    /// Jobs below this size never probe or use WebRTC; WS/HTTP is cheaper.
    pub webrtc_min_job_bytes: u64,
    /// How much faster the direct WebRTC path must be than the best relay
    /// path before it is selected. Both probe windows must clear this ratio.
    pub webrtc_advantage: f64,
    /// Minimum WebRTC goodput in MiB/s before falling back to WS/HTTP.
    pub webrtc_min_mbps: f64,
    /// Abort a WebRTC stream after this many seconds without progress.
    pub transfer_stall_seconds: u64,
    /// Abort a WebRTC stream when its rolling goodput drops below this KiB/s.
    pub transfer_min_kbps: u64,
    /// Cache measured direct/relay decisions (including slow direct paths and
    /// failures) for this many seconds. 0 disables the cache.
    pub direct_failure_seconds: u64,
    /// STUN servers used for ICE. Empty means host candidates only.
    pub stun_servers: Vec<String>,
    /// Allow public-share visitors to use a direct data channel to the origin.
    /// Disable this when the origin must stay hidden behind the share
    /// instance's reverse proxy.
    pub public_share_direct: bool,
    /// Upper bound for temporary spooling (unzip, transcode).
    pub max_spool_bytes: u64,
}

impl Default for FederationSettings {
    fn default() -> Self {
        Self {
            enabled_outbound: true,
            enabled_inbound: true,
            allow_plaintext_lan: true,
            allow_loopback: false,
            max_mounts_per_user: 10,
            max_grants_per_user: 10,
            max_chain_depth: 0,
            stream_concurrency: 3,
            revalidate_seconds: 15,
            cache_entries: 20_000,
            request_timeout_seconds: 30,
            thumb_timeout_seconds: 180,
            search_timeout_seconds: 10,
            search_interactive_timeout_ms: 2000,
            thumb_warm: true,
            warm_batch: 100,
            data_ws: true,
            webrtc: true,
            webrtc_probe: true,
            webrtc_public_first: true,
            webrtc_min_job_bytes: 16 * 1024 * 1024,
            webrtc_advantage: 1.3,
            webrtc_min_mbps: 1.0,
            transfer_stall_seconds: 15,
            transfer_min_kbps: 128,
            direct_failure_seconds: 600,
            stun_servers: vec![
                "stun:stun.miwifi.com:3478".to_owned(),
                "stun:stun.cloudflare.com:3478".to_owned(),
            ],
            public_share_direct: true,
            max_spool_bytes: 2 * 1024 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdatesSettings {
    pub check_enabled: bool,
    pub check_interval_hours: i64,
}

impl Default for UpdatesSettings {
    fn default() -> Self {
        Self {
            check_enabled: true,
            check_interval_hours: 1,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct JobsSettings {
    pub io_workers: usize,
    pub interactive_workers: usize,
    pub transfer_workers: usize,
    pub dir_size_workers: usize,
    pub index_workers: usize,
    pub archive_workers: usize,
    pub media_workers: usize,
    pub archive_per_user: usize,
    pub queue_max: usize,
    pub thumbnail_queue_max: usize,
    pub dir_size_ttl_seconds: u64,
    pub dir_size_error_retry_seconds: u64,
    pub usage_cache_seconds: u64,
    pub dir_size_use_logical: bool,
    pub audit_retention_days: u64,
    pub audit_max_rows: u64,
    pub job_retention_days: u64,
}

impl Default for JobsSettings {
    fn default() -> Self {
        Self {
            io_workers: 1,
            interactive_workers: 2,
            transfer_workers: 2,
            dir_size_workers: 2,
            index_workers: 2,
            archive_workers: 2,
            media_workers: 1,
            archive_per_user: 2,
            queue_max: 256,
            thumbnail_queue_max: 64,
            dir_size_ttl_seconds: 300,
            dir_size_error_retry_seconds: 60,
            usage_cache_seconds: 900,
            dir_size_use_logical: true,
            audit_retention_days: 90,
            audit_max_rows: 200_000,
            job_retention_days: 30,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LogSettings {
    pub level: String,
    pub format: String,
    pub retention_days: u64,
}

impl Default for LogSettings {
    fn default() -> Self {
        Self {
            level: "info".into(),
            format: "text".into(),
            retention_days: 14,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.thumbnails.workers == 0 {
            bail!("thumbnails.workers must be greater than zero");
        }
        if self.thumbnails.preview_workers == 0 {
            bail!("thumbnails.preview_workers must be greater than zero");
        }
        if !(512..=4096).contains(&self.thumbnails.preview_edge) {
            bail!("thumbnails.preview_edge must be between 512 and 4096");
        }
        if self.thumbnails.video_seek_percent > 100 {
            bail!("thumbnails.video_seek_percent must be between 0 and 100");
        }
        if !(256..=4096).contains(&self.thumbnails.tile_size) {
            bail!("thumbnails.tile_size must be between 256 and 4096");
        }
        if self.thumbnails.tile_max_pixels < self.thumbnails.tile_min_pixels {
            bail!("thumbnails.tile_max_pixels must be at least tile_min_pixels");
        }
        if self.thumbnails.tile_trigger_ms > 30_000 {
            bail!("thumbnails.tile_trigger_ms must be at most 30000");
        }
        if self.thumbnails.tile_cache_max_age_days == 0 {
            bail!("thumbnails.tile_cache_max_age_days must be greater than zero");
        }
        if !(0.0..=100.0).contains(&self.thumbnails.tile_cpu_max_percent) {
            bail!("thumbnails.tile_cpu_max_percent must be between 0 and 100");
        }
        if self.uploads.chunk_size == 0 || self.uploads.chunk_size > 64 * 1024 * 1024 {
            bail!("uploads.chunk_size must be between 1 byte and 64 MiB");
        }
        if self.uploads.session_ttl_hours == 0 {
            bail!("uploads.session_ttl_hours must be greater than zero");
        }
        if self.downloads.zip_concurrency == 0 {
            bail!("downloads.zip_concurrency must be greater than zero");
        }
        if self.federation.stream_concurrency == 0 {
            bail!("federation.stream_concurrency must be greater than zero");
        }
        if !(1..=3600).contains(&self.federation.revalidate_seconds) {
            bail!("federation.revalidate_seconds must be between 1 and 3600");
        }
        if self.federation.cache_entries < 100 {
            bail!("federation.cache_entries must be at least 100");
        }
        if !(1..=500).contains(&self.federation.warm_batch) {
            bail!("federation.warm_batch must be between 1 and 500");
        }
        if self.federation.max_chain_depth > 32 {
            bail!("federation.max_chain_depth must be between 0 and 32");
        }
        if self.federation.request_timeout_seconds == 0
            || self.federation.thumb_timeout_seconds == 0
            || self.federation.search_timeout_seconds == 0
            || self.federation.search_interactive_timeout_ms == 0
            || self.federation.search_interactive_timeout_ms > 10_000
        {
            bail!("federation timeouts must be greater than zero");
        }
        if self.federation.max_spool_bytes == 0 {
            bail!("federation.max_spool_bytes must be greater than zero");
        }
        if !self.federation.webrtc_min_mbps.is_finite()
            || self.federation.webrtc_min_mbps <= 0.0
            || self.federation.webrtc_min_mbps > 10_000.0
        {
            bail!("federation.webrtc_min_mbps must be between 0 and 10000");
        }
        if self.federation.webrtc_min_job_bytes < 1024 * 1024
            || self.federation.webrtc_min_job_bytes > 1024_u64 * 1024 * 1024 * 1024
        {
            bail!("federation.webrtc_min_job_bytes must be between 1 MiB and 1 TiB");
        }
        if !self.federation.webrtc_advantage.is_finite()
            || self.federation.webrtc_advantage < 1.0
            || self.federation.webrtc_advantage > 10.0
        {
            bail!("federation.webrtc_advantage must be between 1.0 and 10.0");
        }
        if self.federation.transfer_stall_seconds == 0
            || self.federation.transfer_stall_seconds > 600
        {
            bail!("federation.transfer_stall_seconds must be between 1 and 600");
        }
        if self.federation.transfer_min_kbps == 0 || self.federation.transfer_min_kbps > 1_000_000 {
            bail!("federation.transfer_min_kbps must be between 1 and 1000000");
        }
        if self.federation.direct_failure_seconds > 86_400 {
            bail!("federation.direct_failure_seconds must be between 0 and 86400");
        }
        if self.federation.stun_servers.len() > 10 {
            bail!("federation.stun_servers may contain at most 10 entries");
        }
        for server in &self.federation.stun_servers {
            crate::stun::parse_url(server).map_err(|error| {
                anyhow::anyhow!("invalid federation.stun_servers entry {server}: {error}")
            })?;
        }
        if !(1..=168).contains(&self.updates.check_interval_hours) {
            bail!("updates.check_interval_hours must be between 1 and 168");
        }
        if self.security.session_ttl_hours == 0 {
            bail!("security.session_ttl_hours must be greater than zero");
        }
        if self.log.retention_days > 3650 {
            bail!("log.retention_days must not exceed 3650");
        }
        let brand_name = self.ui.brand_name.trim();
        if brand_name.is_empty() {
            bail!("ui.brand_name must not be empty");
        }
        if brand_name.chars().count() > 64 {
            bail!("ui.brand_name must not exceed 64 characters");
        }
        for rule in &self.security.trusted_proxies {
            if !crate::auth::valid_ip_rule(rule) {
                bail!("security.trusted_proxies contains an invalid IP or CIDR: {rule}");
            }
        }
        if self.jobs.io_workers == 0 {
            bail!("jobs.io_workers must be greater than zero");
        }
        if self.jobs.interactive_workers == 0 {
            bail!("jobs.interactive_workers must be greater than zero");
        }
        if self.jobs.transfer_workers == 0 {
            bail!("jobs.transfer_workers must be greater than zero");
        }
        if self.jobs.dir_size_workers == 0 {
            bail!("jobs.dir_size_workers must be greater than zero");
        }
        if self.jobs.archive_workers == 0 {
            bail!("jobs.archive_workers must be greater than zero");
        }
        if self.jobs.media_workers == 0 {
            bail!("jobs.media_workers must be greater than zero");
        }
        if self.jobs.queue_max == 0 {
            bail!("jobs.queue_max must be greater than zero");
        }
        if self.jobs.thumbnail_queue_max == 0 {
            bail!("jobs.thumbnail_queue_max must be greater than zero");
        }
        if self.index.scheduled_scans {
            if self.index.quick_scan_minutes == 0 {
                bail!("index.quick_scan_minutes must be greater than zero");
            }
            if self.index.full_scan_hours == 0 {
                bail!("index.full_scan_hours must be greater than zero");
            }
        }
        if self.index.scan_budget_seconds == 0 {
            bail!("index.scan_budget_seconds must be greater than zero");
        }
        if self.index.job_stall_seconds == 0 {
            bail!("index.job_stall_seconds must be greater than zero");
        }
        if self.index.background_scan_hours == 0 {
            bail!("index.background_scan_hours must be greater than zero");
        }
        if self.index.max_pending == 0 {
            bail!("index.max_pending must be greater than zero");
        }
        if self.hash.workers == 0 {
            bail!("hash.workers must be greater than zero");
        }
        if self.hash.per_user_concurrency == 0 {
            bail!("hash.per_user_concurrency must be greater than zero");
        }
        if self.hash.per_user_queue == 0 || self.hash.queue_max == 0 {
            bail!("hash queues must be greater than zero");
        }
        if self.hash.wait_timeout_ms == 0 {
            bail!("hash.wait_timeout_ms must be greater than zero");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Default,
    Config,
    Db,
}

#[derive(Debug, Clone)]
pub struct ConfigFile {
    pub value: Value,
    pub keys: BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub settings: Settings,
    pub effective: Value,
    pub sources: BTreeMap<String, Source>,
    pub restart_required: Vec<String>,
}

pub fn default_value() -> Value {
    serde_json::to_value(Settings::default()).unwrap_or_else(|_| Value::Object(Map::new()))
}

pub fn load_config_file(path: Option<&Path>) -> anyhow::Result<ConfigFile> {
    let path = match path {
        Some(path) => Some(path.to_path_buf()),
        None => {
            let default = crate::platform::default_config_path();
            default.exists().then_some(default)
        }
    };

    let value = match path {
        Some(path) => {
            let raw = std::fs::read_to_string(&path)
                .with_context(|| format!("failed to read config file {}", path.display()))?;
            let value: Value = serde_json::from_str(&raw)
                .with_context(|| format!("failed to parse config file {}", path.display()))?;
            if !value.is_object() {
                bail!("config file must contain a JSON object");
            }
            value
        }
        None => Value::Object(Map::new()),
    };

    let mut keys = BTreeSet::new();
    flatten_keys(&value, "", &mut keys);

    Ok(ConfigFile { value, keys })
}

pub fn build_snapshot(
    config: &ConfigFile,
    overrides: &[(String, String)],
) -> anyhow::Result<Snapshot> {
    let defaults = default_value();
    let mut effective = defaults.clone();
    merge_value(&mut effective, &config.value);
    apply_overrides(&mut effective, overrides)?;

    let settings: Settings =
        serde_json::from_value(effective.clone()).context("invalid effective settings")?;
    settings.validate()?;

    let db_keys: BTreeSet<String> = overrides
        .iter()
        .map(|(key, _)| key.clone())
        .filter(|key| !is_bootstrap_key(key))
        .collect();
    let sources = compute_sources(&defaults, &config.keys, &db_keys);
    let restart_keys = [
        "listen",
        "thumbnails.workers",
        "thumbnails.preview_workers",
        "thumbnails.video",
        "thumbnails.avif",
        "media.audio_transcode",
        "jobs.io_workers",
        "jobs.interactive_workers",
        "jobs.transfer_workers",
        "jobs.dir_size_workers",
        "jobs.index_workers",
        "jobs.archive_workers",
        "jobs.media_workers",
        "jobs.queue_max",
        "jobs.thumbnail_queue_max",
        "hash.workers",
        "hash.queue_max",
        "hash.per_user_queue",
        "federation.stream_concurrency",
    ];
    let restart_required = restart_keys
        .iter()
        .filter(|key| db_keys.contains(**key))
        .map(|key| (*key).to_owned())
        .collect();

    Ok(Snapshot {
        settings,
        effective,
        sources,
        restart_required,
    })
}

pub fn ensure_directories(snapshot: &Snapshot) -> anyhow::Result<()> {
    let settings = &snapshot.settings;
    if let Some(parent) = settings
        .db_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        ensure_directory(parent, "database directory", false)?;
    }

    #[cfg(unix)]
    {
        // Linux deployments must be able to start with an empty data root.
        ensure_directory(&settings.users_root, "users root", true)?;
        ensure_directory(&settings.cache_dir, "cache directory", true)?;
    }

    #[cfg(not(unix))]
    {
        ensure_directory(&settings.cache_dir, "cache directory", false)?;
        let users_root_is_default = snapshot
            .sources
            .get("users_root")
            .is_some_and(|source| *source == Source::Default);
        if users_root_is_default {
            ensure_directory(&settings.users_root, "users root", false)?;
        } else {
            let metadata = std::fs::metadata(&settings.users_root).with_context(|| {
                format!(
                    "users root does not exist: {}",
                    settings.users_root.display()
                )
            })?;
            if !metadata.is_dir() {
                bail!(
                    "users root is not a directory: {}",
                    settings.users_root.display()
                );
            }
        }
    }

    Ok(())
}

fn ensure_directory(path: &Path, label: &str, private: bool) -> anyhow::Result<()> {
    match std::fs::metadata(path) {
        Ok(metadata) if !metadata.is_dir() => {
            bail!("{label} is not a directory: {}", path.display());
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(path).with_context(|| {
                format!(
                    "failed to create {label} {}; check ownership and permissions",
                    path.display()
                )
            })?;
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to access {label} {}", path.display()));
        }
    }

    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("failed to secure {label} {}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = private;

    Ok(())
}

pub fn is_known_key(key: &str) -> bool {
    get_dotted(&default_value(), key).is_some()
}

pub fn is_bootstrap_key(key: &str) -> bool {
    key == "db_path" || key == "log.level" || key == "log.format"
}

fn merge_value(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(base), Value::Object(overlay)) => {
            for (key, value) in overlay {
                match base.get_mut(key) {
                    Some(existing) => merge_value(existing, value),
                    None => {
                        base.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        (base, overlay) => {
            *base = overlay.clone();
        }
    }
}

fn apply_overrides(base: &mut Value, overrides: &[(String, String)]) -> anyhow::Result<()> {
    for (key, raw) in overrides {
        if is_bootstrap_key(key) {
            continue;
        }

        let value = serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.clone()));
        set_dotted(base, key, value)
            .with_context(|| format!("invalid settings override key {key}"))?;
    }
    Ok(())
}

fn set_dotted(root: &mut Value, path: &str, value: Value) -> anyhow::Result<()> {
    let parts: Vec<&str> = path.split('.').filter(|part| !part.is_empty()).collect();
    if parts.is_empty() {
        bail!("empty settings key");
    }
    set_dotted_parts(root, &parts, value)
}

fn set_dotted_parts(current: &mut Value, parts: &[&str], value: Value) -> anyhow::Result<()> {
    let Some((head, tail)) = parts.split_first() else {
        bail!("empty settings key");
    };

    let object = current
        .as_object_mut()
        .context("settings path parent is not an object")?;

    if tail.is_empty() {
        object.insert((*head).to_owned(), value);
        return Ok(());
    }

    let next = object
        .entry((*head).to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    set_dotted_parts(next, tail, value)
}

fn get_dotted<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = value;
    for part in path.split('.').filter(|part| !part.is_empty()) {
        current = current.as_object()?.get(part)?;
    }
    Some(current)
}

fn flatten_keys(value: &Value, prefix: &str, out: &mut BTreeSet<String>) {
    match value {
        Value::Object(object) if !object.is_empty() => {
            for (key, value) in object {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten_keys(value, &path, out);
            }
        }
        _ if !prefix.is_empty() => {
            out.insert(prefix.to_owned());
        }
        _ => {}
    }
}

fn compute_sources(
    defaults: &Value,
    config_keys: &BTreeSet<String>,
    db_keys: &BTreeSet<String>,
) -> BTreeMap<String, Source> {
    let mut default_keys = BTreeSet::new();
    flatten_keys(defaults, "", &mut default_keys);

    let all_keys: BTreeSet<String> = default_keys
        .into_iter()
        .chain(config_keys.iter().cloned())
        .chain(db_keys.iter().cloned())
        .collect();

    all_keys
        .into_iter()
        .map(|key| {
            let source = if db_keys.contains(&key) {
                Source::Db
            } else if config_keys.contains(&key) {
                Source::Config
            } else {
                Source::Default
            };
            (key, source)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::Settings;

    #[test]
    fn federation_mount_and_share_are_enabled_by_default() {
        let settings = Settings::default();
        assert!(settings.federation.enabled_outbound);
        assert!(settings.federation.enabled_inbound);
    }
}
