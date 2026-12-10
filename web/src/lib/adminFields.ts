export type NumberField = {
  key: string;
  label: string;
  min: number;
  max: number;
  unit?: string;
  hint?: string;
};
export type ByteField = { key: string; label: string; min: number; max: number; hint?: string };
export type BoolField = { key: string; label: string; hint?: string };
export type ListField = { key: string; label: string; hint?: string; check?: boolean };

export const NUMBER_DEFAULTS: Record<string, number> = {
  'thumbnails.workers': 5,
  'thumbnails.preview_workers': 1,
  'thumbnails.video_timeout_secs': 15,
  'index.quick_scan_minutes': 60,
  'index.full_scan_hours': 24,
  'index.max_entries_per_dir': 200_000,
  'uploads.session_ttl_hours': 24,
  'uploads.concurrency_per_user': 32,
  'downloads.unzip_max_entries': 1000,
  'downloads.unzip_max_ratio': 200,
  'jobs.io_workers': 1,
  'jobs.interactive_workers': 2,
  'jobs.transfer_workers': 2,
  'jobs.dir_size_workers': 2,
  'jobs.index_workers': 2,
  'jobs.archive_workers': 2,
  'jobs.media_workers': 1,
  'jobs.archive_per_user': 2,
  'jobs.queue_max': 256,
  'jobs.thumbnail_queue_max': 64,
  'jobs.dir_size_ttl_seconds': 300,
  'jobs.dir_size_error_retry_seconds': 60,
  'jobs.usage_cache_seconds': 900,
  'jobs.audit_retention_days': 90,
  'jobs.audit_max_rows': 200_000,
  'jobs.job_retention_days': 30,
  'security.session_ttl_hours': 168,
  'security.public_rate_limit_per_minute': 240,
  max_entries_per_user: 1_000_000,
  'log.retention_days': 14,
  'symlinks.max_depth': 32,
  'symlinks.max_hops': 40,
};

export const thumbNumberFields: NumberField[] = [
  {
    key: 'thumbnails.workers',
    label: '缩略图并发',
    min: 1,
    max: 32,
    hint: '建议 4–6，视频多时降低',
  },
  { key: 'thumbnails.preview_workers', label: '预览并发', min: 1, max: 16, hint: '建议 1–2' },
  { key: 'thumbnails.video_timeout_secs', label: '视频缩略图超时', min: 1, max: 300, unit: '秒' },
];
export const thumbByteFields: ByteField[] = [
  { key: 'thumbnails.cache_max_bytes', label: '缩略图缓存上限', min: 0, max: 1024 ** 5 },
  { key: 'thumbnails.max_source_bytes', label: '源文件大小上限', min: 1, max: 1024 ** 5 },
];
export const thumbBoolFields: BoolField[] = [
  { key: 'thumbnails.video', label: '视频缩略图', hint: '需要 ffmpeg' },
  {
    key: 'thumbnails.avif',
    label: 'AVIF 缩略图',
    hint: '需要 ffmpeg；没有 ffmpeg 时与视频缩略图一致降级',
  },
  { key: 'preview.auto_panorama', label: '2:1 全景自动进入', hint: '关闭后仍可手动点击 360°' },
];

export const uploadNumberFields: NumberField[] = [
  { key: 'uploads.session_ttl_hours', label: '上传会话有效期', min: 1, max: 720, unit: '小时' },
  { key: 'uploads.concurrency_per_user', label: '每用户并发上传', min: 1, max: 256 },
];
export const uploadByteFields: ByteField[] = [
  { key: 'uploads.max_file_bytes', label: '单文件上限', min: 1, max: 1024 ** 5 },
  { key: 'uploads.chunk_size', label: '分块大小', min: 64 * 1024, max: 64 * 1024 ** 2 },
];

export const unzipNumberFields: NumberField[] = [
  { key: 'downloads.unzip_max_entries', label: '最大条目数', min: 1, max: 1_000_000 },
  {
    key: 'downloads.unzip_max_ratio',
    label: '最大压缩比',
    min: 2,
    max: 10_000,
    hint: '建议 100–500',
  },
];
export const unzipByteFields: ByteField[] = [
  { key: 'downloads.unzip_max_bytes', label: '解压总大小上限', min: 0, max: 1024 ** 5 },
  { key: 'downloads.unzip_max_entry_bytes', label: '单文件解压上限', min: 0, max: 1024 ** 5 },
  { key: 'downloads.unzip_ratio_check_bytes', label: '压缩比检查阈值', min: 0, max: 1024 ** 5 },
];

export const indexNumberFields: NumberField[] = [
  { key: 'index.quick_scan_minutes', label: '快速扫描间隔', min: 1, max: 10_080, unit: '分钟' },
  { key: 'index.full_scan_hours', label: '全量扫描间隔', min: 1, max: 8_760, unit: '小时' },
  { key: 'index.max_entries_per_dir', label: '单目录条目上限', min: 1000, max: 2_000_000 },
];
export const indexBoolFields: BoolField[] = [
  { key: 'index.auto_index_on_browse', label: '浏览时自动索引' },
  { key: 'index.scheduled_scans', label: '定时扫描' },
];
export const indexListFields: ListField[] = [
  { key: 'index.ignore', label: '索引忽略项', hint: '每行一个目录名' },
];

export const jobResourceFields: NumberField[] = [
  { key: 'jobs.io_workers', label: '通用 IO worker', min: 1, max: 16 },
  { key: 'jobs.interactive_workers', label: '交互任务 worker', min: 1, max: 16 },
  { key: 'jobs.transfer_workers', label: '复制/移动内部线程', min: 1, max: 16 },
  { key: 'jobs.dir_size_workers', label: '目录大小 worker', min: 1, max: 16 },
  { key: 'jobs.index_workers', label: '索引 worker', min: 1, max: 16 },
  { key: 'jobs.archive_workers', label: 'ZIP/解压 worker', min: 1, max: 16 },
  { key: 'jobs.media_workers', label: '视频转码 worker', min: 1, max: 8 },
  { key: 'jobs.archive_per_user', label: '每用户 archive 上限', min: 1, max: 32 },
  { key: 'jobs.queue_max', label: '任务队列上限', min: 8, max: 10_000 },
  { key: 'jobs.thumbnail_queue_max', label: '缩略图队列上限', min: 8, max: 1000 },
];
export const jobRetentionFields: NumberField[] = [
  { key: 'jobs.dir_size_ttl_seconds', label: '目录大小缓存 TTL', min: 10, max: 86_400, unit: '秒' },
  {
    key: 'jobs.dir_size_error_retry_seconds',
    label: '目录大小失败重试',
    min: 5,
    max: 3600,
    unit: '秒',
  },
  { key: 'jobs.usage_cache_seconds', label: '用量缓存 TTL', min: 10, max: 86_400, unit: '秒' },
  { key: 'jobs.audit_retention_days', label: '审计保留天数', min: 1, max: 3650, unit: '天' },
  { key: 'jobs.audit_max_rows', label: '审计最大行数', min: 1000, max: 10_000_000 },
  { key: 'jobs.job_retention_days', label: '任务记录保留天数', min: 1, max: 3650, unit: '天' },
];

export const securityNumberFields: NumberField[] = [
  { key: 'security.session_ttl_hours', label: '登录会话有效期', min: 1, max: 8760, unit: '小时' },
  {
    key: 'security.public_rate_limit_per_minute',
    label: '公开接口每分钟上限',
    min: 1,
    max: 100_000,
  },
  {
    key: 'max_entries_per_user',
    label: '每用户条目上限',
    min: 0,
    max: 10_000_000,
    hint: '0 = 不限制，默认 100 万',
  },
  { key: 'symlinks.max_depth', label: '符号链接最大深度', min: 1, max: 128 },
  { key: 'symlinks.max_hops', label: '符号链接最大跳数', min: 1, max: 128 },
];
export const securityBoolFields: BoolField[] = [
  { key: 'security.cookie_secure', label: '仅 HTTPS Cookie', hint: 'HTTPS 部署必须开启' },
  { key: 'symlinks.allow_create', label: '允许创建符号链接' },
  { key: 'symlinks.follow_in_index', label: '索引跟随符号链接', hint: '高风险' },
  { key: 'symlinks.follow_admin_links', label: '跟随管理员信任链接', hint: '高风险' },
];
export const securityListFields: ListField[] = [
  {
    key: 'security.trusted_proxies',
    label: '可信代理 IP/CIDR',
    hint: '每行一个，仅填反向代理地址',
  },
];
export const stunListFields: ListField[] = [
  {
    key: 'federation.stun_servers',
    label: 'STUN 服务器',
    hint: '每行一个，按从上到下顺序检测，使用第一个可用的地址。',
    check: true,
  },
];

export const mediaByteFields: ByteField[] = [
  { key: 'media.audio_cache_max_bytes', label: '转码缓存上限', min: 0, max: 1024 ** 5 },
];
export const mediaBoolFields: BoolField[] = [
  { key: 'media.audio_transcode', label: '视频音频转码', hint: '需要 ffmpeg，重启生效' },
];
export const logNumberFields: NumberField[] = [
  { key: 'log.retention_days', label: '日志保留天数', min: 1, max: 365, unit: '天' },
];

export const RESTART_KEYS = new Set([
  'jobs.io_workers',
  'jobs.interactive_workers',
  'jobs.dir_size_workers',
  'jobs.index_workers',
  'jobs.archive_workers',
  'jobs.media_workers',
  'jobs.queue_max',
  'jobs.thumbnail_queue_max',
  'thumbnails.workers',
  'thumbnails.preview_workers',
  'thumbnails.video',
  'thumbnails.avif',
  'media.audio_transcode',
]);

export const FEATURE_KEYS = ['thumbnails.enabled', 'editor.enabled', 'terminal_enabled'];
export const FEDERATION_KEYS = [
  'federation.enabled_outbound',
  'federation.enabled_inbound',
  'federation.allow_plaintext_lan',
  'federation.allow_loopback',
  'federation.max_mounts_per_user',
  'federation.max_grants_per_user',
  'federation.stream_concurrency',
  'federation.max_chain_depth',
  'federation.stun_servers',
];
export const DOWNLOAD_KEYS = [
  'downloads.zip_max_bytes',
  'downloads.zip_max_files',
  'downloads.zip_concurrency',
  'default_quota_bytes',
];
export const PREVIEW_KEYS = [
  'thumbnails.preview_edge',
  'thumbnails.jpeg_max_pixels',
  'thumbnails.max_pixels',
  'thumbnails.tile_cache',
  'thumbnails.tile_trigger_ms',
  'thumbnails.tile_min_pixels',
  'thumbnails.tile_max_pixels',
  'thumbnails.tile_cache_max_bytes',
  'thumbnails.tile_cache_max_age_days',
];
export const NEW_USER_KEYS = [
  'show_hidden_default',
  'ui.default_theme',
  'ui.default_locale',
  'upload_conflict_default',
];
export const UPLOAD_KEYS = [
  'uploads.max_file_bytes',
  'uploads.chunk_size',
  'uploads.session_ttl_hours',
  'uploads.concurrency_per_user',
];
export const UNZIP_KEYS = [
  'downloads.unzip_max_entries',
  'downloads.unzip_max_bytes',
  'downloads.unzip_max_entry_bytes',
  'downloads.unzip_max_ratio',
  'downloads.unzip_ratio_check_bytes',
];
export const INDEX_KEYS = [
  'index.auto_index_on_browse',
  'index.scheduled_scans',
  'index.quick_scan_minutes',
  'index.full_scan_hours',
  'index.max_entries_per_dir',
  'index.ignore',
];
export const MEDIA_KEYS = [
  'thumbnails.workers',
  'thumbnails.preview_workers',
  'thumbnails.video_timeout_secs',
  'thumbnails.cache_max_bytes',
  'thumbnails.max_source_bytes',
  'thumbnails.video',
  'thumbnails.avif',
  'media.audio_transcode',
  'media.audio_cache_max_bytes',
];
export const JOB_KEYS = [
  'jobs.io_workers',
  'jobs.interactive_workers',
  'jobs.transfer_workers',
  'jobs.dir_size_workers',
  'jobs.index_workers',
  'jobs.archive_workers',
  'jobs.media_workers',
  'jobs.archive_per_user',
  'jobs.queue_max',
  'jobs.thumbnail_queue_max',
  'jobs.dir_size_ttl_seconds',
  'jobs.dir_size_error_retry_seconds',
  'jobs.usage_cache_seconds',
  'jobs.dir_size_use_logical',
  'jobs.audit_retention_days',
  'jobs.audit_max_rows',
  'jobs.job_retention_days',
];
export const SECURITY_KEYS = [
  'security.session_ttl_hours',
  'security.cookie_secure',
  'security.public_rate_limit_per_minute',
  'security.trusted_proxies',
  'max_entries_per_user',
  'symlinks.allow_create',
  'symlinks.follow_in_index',
  'symlinks.follow_admin_links',
  'symlinks.max_depth',
  'symlinks.max_hops',
];
export const LOG_KEYS = ['log.retention_days'];
