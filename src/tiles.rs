#![allow(unsafe_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use image::{DynamicImage, ImageEncoder, RgbImage, RgbaImage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::ThumbnailsSettings;

const VERSION: u32 = 1;
const KEY_PREFIX: &[u8] = b"filehub-tiles-v1";
const SAMPLE_BYTES: u64 = 1024 * 1024;
const FAILURE_TTL_SECS: u64 = 10 * 60;
const ATTEMPT_COOLDOWN_SECS: u64 = 15;
const CLEANUP_INTERVAL_SECS: u64 = 10 * 60;

/// Large images are grouped by decoder behaviour so calibration can learn a
/// per-class cost estimate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CacheClass {
    Progressive,
    Tiff,
    Png,
    Other,
}

impl CacheClass {
    pub(crate) const ALL: [Self; 4] = [Self::Progressive, Self::Tiff, Self::Png, Self::Other];

    pub(crate) fn index(self) -> usize {
        match self {
            Self::Progressive => 0,
            Self::Tiff => 1,
            Self::Png => 2,
            Self::Other => 3,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Progressive => "progressive",
            Self::Tiff => "tiff",
            Self::Png => "png",
            Self::Other => "other",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub version: u32,
    pub width: u32,
    pub height: u32,
    pub tile: u32,
    pub alpha: bool,
    pub page: u32,
    pub bytes: u64,
    pub complete: bool,
    pub created: u64,
}

pub(crate) struct Entry {
    pub dir: PathBuf,
    pub manifest: Manifest,
}

#[derive(Clone)]
struct Probe {
    len: u64,
    modified_ns: u128,
    header: crate::imageops::ImageHeader,
    orientation: u32,
    signature: [u8; 32],
}

const TILE_MEM_BUDGET: usize = 64 * 1024 * 1024;

type TileKey = (PathBuf, u32, u32, bool);

#[derive(Clone)]
enum TilePixels {
    Rgb(Arc<RgbImage>),
    Rgba(Arc<RgbaImage>),
}

impl TilePixels {
    fn bytes(&self) -> usize {
        match self {
            Self::Rgb(image) => image.width() as usize * image.height() as usize * 3,
            Self::Rgba(image) => image.width() as usize * image.height() as usize * 4,
        }
    }
}

struct TileMem {
    map: HashMap<TileKey, TilePixels>,
    order: VecDeque<TileKey>,
    bytes: usize,
}

fn tile_mem() -> &'static Mutex<TileMem> {
    static CACHE: OnceLock<Mutex<TileMem>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(TileMem {
            map: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
        })
    })
}

fn tile_mem_get(key: &TileKey) -> Option<TilePixels> {
    let mut cache = tile_mem().lock().unwrap_or_else(|error| error.into_inner());
    let pixels = cache.map.get(key)?.clone();
    if let Some(position) = cache.order.iter().position(|entry| entry == key) {
        cache.order.remove(position);
    }
    cache.order.push_back(key.clone());
    Some(pixels)
}

fn tile_mem_put(key: TileKey, pixels: TilePixels) {
    let bytes = pixels.bytes();
    if bytes > TILE_MEM_BUDGET {
        return;
    }
    let mut cache = tile_mem().lock().unwrap_or_else(|error| error.into_inner());
    if let Some(previous) = cache.map.remove(&key) {
        cache.bytes = cache.bytes.saturating_sub(previous.bytes());
        if let Some(position) = cache.order.iter().position(|entry| entry == &key) {
            cache.order.remove(position);
        }
    }
    cache.bytes = cache.bytes.saturating_add(bytes);
    cache.map.insert(key.clone(), pixels);
    cache.order.push_back(key);
    while cache.bytes > TILE_MEM_BUDGET {
        let Some(oldest) = cache.order.pop_front() else {
            break;
        };
        if let Some(removed) = cache.map.remove(&oldest) {
            cache.bytes = cache.bytes.saturating_sub(removed.bytes());
        }
    }
}

fn tile_mem_remove_dir(dir: &Path) {
    let mut cache = tile_mem().lock().unwrap_or_else(|error| error.into_inner());
    cache.map.retain(|key, _| key.0.as_path() != dir);
    cache.order.retain(|key| key.0.as_path() != dir);
    cache.bytes = cache.map.values().map(TilePixels::bytes).sum();
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct BuildSettings {
    pub page: u32,
    pub tile_size: u32,
    pub max_pixels: u64,
    pub max_file_bytes: u64,
}

#[derive(Serialize)]
pub(crate) struct TileStatus {
    pub state: &'static str,
    pub ready: bool,
    pub building: bool,
    pub due: bool,
    pub pixels: u64,
    pub class: &'static str,
    pub reason: Option<String>,
}

struct Calibration {
    ms_per_mp: [f32; 4],
    samples: [u32; 4],
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct CalibrationFile {
    ms_per_mp: [f32; 4],
    samples: [u32; 4],
}

enum Pixels {
    Rgb(RgbImage),
    Rgba(RgbaImage),
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub(crate) fn tiles_root(cache_dir: &Path) -> PathBuf {
    cache_dir.join("tiles")
}

pub(crate) fn class_for(source: &Path, header: crate::thumbs::ImageHeader) -> CacheClass {
    let extension = source
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if header.jpeg && header.progressive {
        CacheClass::Progressive
    } else if matches!(extension.as_str(), "tif" | "tiff") {
        CacheClass::Tiff
    } else if matches!(extension.as_str(), "png" | "apng") {
        CacheClass::Png
    } else {
        CacheClass::Other
    }
}

pub(crate) fn cacheable_format(source: &Path) -> bool {
    let extension = source
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(extension.as_str(), "gif" | "webp" | "avif" | "svg" | "pdf") {
        return false;
    }
    if crate::raw::is_raw(source) {
        return false;
    }
    if matches!(extension.as_str(), "png" | "apng") && crate::properties::is_animated(source) {
        return false;
    }
    matches!(
        extension.as_str(),
        "jpg" | "jpeg" | "png" | "apng" | "tif" | "tiff" | "bmp" | "ico"
    )
}

pub(crate) fn should_cache(
    source: &Path,
    header: crate::thumbs::ImageHeader,
    settings: &ThumbnailsSettings,
    cache_dir: &Path,
) -> bool {
    if !settings.tile_cache || !cacheable_format(source) {
        return false;
    }
    let pixels = u64::from(header.width) * u64::from(header.height);
    if pixels < settings.tile_min_pixels || pixels > settings.tile_max_pixels {
        return false;
    }
    let class = class_for(source, header);
    let calibration = load_calibration(cache_dir, settings);
    let estimate =
        pixels as f64 / 1_000_000.0 * f64::from(calibration.ms_per_mp[class.index()].max(0.01));
    // PNG/BMP/ICO have no large-image streaming crop path. Above the preview
    // pixel limit, tile them even if the cost estimate is low; otherwise the
    // 50M+ direct crop would fail and leave the lightbox on the preview.
    let extension = source
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let force_tile = matches!(extension.as_str(), "png" | "apng" | "bmp" | "ico")
        && pixels > settings.max_pixels;
    settings.tile_trigger_ms == 0 || force_tile || estimate >= f64::from(settings.tile_trigger_ms)
}

pub(crate) fn estimated_peak_bytes(
    source: &Path,
    header: crate::thumbs::ImageHeader,
    _settings: &ThumbnailsSettings,
) -> u64 {
    let pixels = u64::from(header.width) * u64::from(header.height);
    let class = class_for(source, header);
    let components = if class == CacheClass::Progressive {
        u64::from(header.components.max(1))
    } else {
        4
    };
    let coefficients = if class == CacheClass::Progressive {
        pixels.saturating_mul(components).saturating_mul(2)
    } else {
        0
    };
    let output_bytes_per_pixel = if matches!(class, CacheClass::Progressive | CacheClass::Other) {
        4
    } else {
        8
    };
    let headroom = if matches!(class, CacheClass::Png | CacheClass::Tiff) {
        512 * 1024 * 1024
    } else {
        384 * 1024 * 1024
    };
    coefficients
        .saturating_add(pixels.saturating_mul(output_bytes_per_pixel))
        .saturating_add(headroom)
}

pub(crate) fn load_ok(peak_bytes: u64, cpu_max_percent: f32) -> bool {
    let available = available_memory_bytes().unwrap_or(u64::MAX);
    if available < peak_bytes {
        return false;
    }
    let busy = cpu_busy_percent().unwrap_or(0.0);
    busy <= cpu_max_percent
}

pub(crate) fn available_memory_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = fs::read_to_string("/proc/meminfo").ok()?;
        let mut available = None;
        for line in text.lines() {
            if let Some(value) = line.strip_prefix("MemAvailable:") {
                available = value
                    .split_whitespace()
                    .next()
                    .and_then(|value| value.parse::<u64>().ok())
                    .map(|value| value * 1024);
                break;
            }
        }
        let available = available?;
        let cgroup = cgroup_available_bytes();
        Some(cgroup.map_or(available, |limit| available.min(limit)))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
            Some(status.ullAvailPhys)
        } else {
            None
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        None
    }
}

#[cfg(target_os = "linux")]
fn cgroup_available_bytes() -> Option<u64> {
    for (limit_path, usage_path) in [
        ("/sys/fs/cgroup/memory.max", "/sys/fs/cgroup/memory.current"),
        (
            "/sys/fs/cgroup/memory/memory.limit_in_bytes",
            "/sys/fs/cgroup/memory/memory.usage_in_bytes",
        ),
    ] {
        let Ok(limit_text) = fs::read_to_string(limit_path) else {
            continue;
        };
        let Ok(limit) = limit_text.trim().parse::<u64>() else {
            continue;
        };
        if limit >= 1 << 60 {
            continue;
        }
        let usage = fs::read_to_string(usage_path)
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(0);
        return Some(limit.saturating_sub(usage));
    }
    None
}

pub(crate) fn cpu_busy_percent() -> Option<f32> {
    #[cfg(target_os = "linux")]
    {
        let first = linux_cpu_sample()?;
        std::thread::sleep(Duration::from_millis(60));
        let second = linux_cpu_sample()?;
        let total = second.0.saturating_sub(first.0);
        let idle = second.1.saturating_sub(first.1);
        if total == 0 {
            return Some(0.0);
        }
        Some((1.0 - idle as f32 / total as f32).clamp(0.0, 1.0) * 100.0)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::GetSystemTimes;
        fn value(time: FILETIME) -> u64 {
            (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
        }
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut idle1, mut kernel1, mut user1) = (zero, zero, zero);
        if unsafe { GetSystemTimes(&mut idle1, &mut kernel1, &mut user1) } == 0 {
            return None;
        }
        std::thread::sleep(Duration::from_millis(60));
        let (mut idle2, mut kernel2, mut user2) = (zero, zero, zero);
        if unsafe { GetSystemTimes(&mut idle2, &mut kernel2, &mut user2) } == 0 {
            return None;
        }
        let idle = value(idle2).saturating_sub(value(idle1));
        let kernel = value(kernel2).saturating_sub(value(kernel1));
        let user = value(user2).saturating_sub(value(user1));
        let total = kernel.saturating_add(user);
        if total == 0 {
            return Some(0.0);
        }
        Some((1.0 - idle as f32 / total as f32).clamp(0.0, 1.0) * 100.0)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        None
    }
}

#[cfg(target_os = "linux")]
fn linux_cpu_sample() -> Option<(u64, u64)> {
    let text = fs::read_to_string("/proc/stat").ok()?;
    let line = text.lines().next()?;
    let mut fields = line.split_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    let values: Vec<u64> = fields.filter_map(|value| value.parse().ok()).collect();
    if values.len() < 4 {
        return None;
    }
    let total: u64 = values.iter().sum();
    let idle = values[3] + values.get(4).copied().unwrap_or(0);
    Some((total, idle))
}

fn modified_ns(metadata: &fs::Metadata) -> u128 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or_default()
}

fn probe_source(source: &Path) -> Result<Probe, String> {
    let metadata = fs::metadata(source).map_err(|error| format!("tile probe metadata: {error}"))?;
    let len = metadata.len();
    let modified_ns = modified_ns(&metadata);
    {
        let cache = probe_cache()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(probe) = cache.get(source)
            && probe.len == len
            && probe.modified_ns == modified_ns
        {
            return Ok(probe.clone());
        }
    }
    let header = crate::imageops::image_header_from_source(source)
        .ok_or_else(|| "tile probe has no image header".to_owned())?;
    let orientation = crate::properties::orientation(source);
    let signature = content_signature(source, len)?;
    let probe = Probe {
        len,
        modified_ns,
        header,
        orientation,
        signature,
    };
    let mut cache = probe_cache()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if cache.len() > 512 {
        cache.clear();
    }
    cache.insert(source.to_path_buf(), probe.clone());
    Ok(probe)
}

fn content_signature(source: &Path, len: u64) -> Result<[u8; 32], String> {
    let mut file = fs::File::open(source).map_err(|error| format!("tile key open: {error}"))?;
    let mut hasher = Sha256::new();
    hasher.update(KEY_PREFIX);
    hasher.update(len.to_le_bytes());
    let mut buffer = vec![0u8; SAMPLE_BYTES as usize];
    let read = file
        .read(&mut buffer)
        .map_err(|error| format!("tile key read: {error}"))?;
    hasher.update(&buffer[..read]);
    if len > SAMPLE_BYTES {
        file.seek(SeekFrom::Start(len - SAMPLE_BYTES))
            .map_err(|error| format!("tile key seek: {error}"))?;
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("tile key tail read: {error}"))?;
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().into())
}

fn key_from_signature(signature: &[u8; 32], page: u32, orientation: u32, tile_size: u32) -> String {
    let mut hasher = Sha256::new();
    hasher.update(signature);
    hasher.update(page.to_le_bytes());
    hasher.update(orientation.to_le_bytes());
    hasher.update(tile_size.to_le_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) fn key(
    source: &Path,
    page: u32,
    orientation: u32,
    tile_size: u32,
) -> Result<String, String> {
    let probe = probe_source(source)?;
    Ok(key_from_signature(
        &probe.signature,
        page,
        orientation,
        tile_size,
    ))
}

fn probe_cache() -> &'static Mutex<HashMap<PathBuf, Probe>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Probe>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn lookup(
    root: &Path,
    source: &Path,
    page: u32,
    orientation: u32,
    tile_size: u32,
) -> Option<Entry> {
    let _ = orientation;
    let probe = probe_source(source).ok()?;
    lookup_probe(root, &probe, page, tile_size)
}

fn lookup_probe(root: &Path, probe: &Probe, page: u32, tile_size: u32) -> Option<Entry> {
    let key = key_from_signature(&probe.signature, page, probe.orientation, tile_size);
    lookup_key(root, &key, tile_size)
}

fn lookup_key(root: &Path, key: &str, tile_size: u32) -> Option<Entry> {
    let dir = root.join(key);
    let manifest = read_manifest(&dir)?;
    if manifest.version != VERSION
        || !manifest.complete
        || manifest.tile != tile_size
        || manifest.width == 0
        || manifest.height == 0
    {
        return None;
    }
    let extension = if manifest.alpha { "png" } else { "jpg" };
    if !dir.join(format!("0_0.{extension}")).is_file() {
        return None;
    }
    touch(&dir);
    Some(Entry { dir, manifest })
}

fn read_manifest(dir: &Path) -> Option<Manifest> {
    let bytes = fs::read(dir.join("manifest.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Return the ready tile manifest, its cache directory and cache key.
/// Callers must have checked `status(...).ready` (or accept the lookup miss).
pub(crate) fn ready_tiles(
    state: &Arc<crate::state::AppState>,
    source: &Path,
    page: u32,
) -> Option<(Manifest, PathBuf, String)> {
    let settings = state.settings();
    let tile_size = settings.settings.thumbnails.tile_size;
    let root = tiles_root(&settings.settings.cache_dir);
    let probe = probe_source(source).ok()?;
    let key = key_from_signature(&probe.signature, page, probe.orientation, tile_size);
    let entry = lookup_probe(&root, &probe, page, tile_size)?;
    Some((entry.manifest, entry.dir, key))
}

fn touch(dir: &Path) {
    const TOUCH_INTERVAL_SECS: u64 = 5 * 60;
    let now = now_secs();
    static LAST: OnceLock<Mutex<HashMap<PathBuf, u64>>> = OnceLock::new();
    let mut last = LAST
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if last
        .get(dir)
        .is_some_and(|previous| now.saturating_sub(*previous) < TOUCH_INTERVAL_SECS)
    {
        return;
    }
    if last.len() > 4096 {
        last.clear();
    }
    last.insert(dir.to_path_buf(), now);
    let _ = fs::write(dir.join("used"), now.to_string());
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CropRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

pub(crate) struct CropRequest<'a> {
    pub root: &'a Path,
    pub source: &'a Path,
    pub page: u32,
    pub orientation: u32,
    pub tile_size: u32,
    pub rect: CropRect,
    pub out_w: u32,
    pub out_h: u32,
}

pub(crate) fn crop(request: &CropRequest<'_>) -> Result<Option<DynamicImage>, String> {
    let CropRequest {
        root,
        source,
        page,
        orientation,
        tile_size,
        rect,
        out_w,
        out_h,
    } = *request;
    let CropRect { x, y, w, h } = rect;
    let Some(entry) = lookup(root, source, page, orientation, tile_size) else {
        return Ok(None);
    };
    let manifest = &entry.manifest;
    let tile = manifest.tile.max(1);
    let tx0 = x / tile;
    let ty0 = y / tile;
    let tx1 = (x + w.saturating_sub(1)) / tile;
    let ty1 = (y + h.saturating_sub(1)) / tile;
    let out_w = out_w.max(1);
    let out_h = out_h.max(1);
    if u64::from(out_w) * u64::from(out_h) > 12_000_000 {
        return Err("crop output exceeds 12 megapixels".to_owned());
    }
    if w == 0 || h == 0 {
        return Ok(None);
    }
    if manifest.alpha {
        let mut output = RgbaImage::new(out_w, out_h);
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let Some(TilePixels::Rgba(tile_image)) = read_tile(&entry.dir, tx, ty, true) else {
                    invalidate(&entry.dir);
                    return Ok(None);
                };
                place_tile_region(
                    &mut output,
                    tile_image.as_ref(),
                    tile,
                    tx,
                    ty,
                    x,
                    y,
                    w,
                    h,
                    out_w,
                    out_h,
                );
            }
        }
        return Ok(Some(DynamicImage::ImageRgba8(output)));
    }
    let mut output = RgbImage::new(out_w, out_h);
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            let Some(TilePixels::Rgb(tile_image)) = read_tile(&entry.dir, tx, ty, false) else {
                invalidate(&entry.dir);
                return Ok(None);
            };
            place_tile_region(
                &mut output,
                tile_image.as_ref(),
                tile,
                tx,
                ty,
                x,
                y,
                w,
                h,
                out_w,
                out_h,
            );
        }
    }
    Ok(Some(DynamicImage::ImageRgb8(output)))
}

fn scaled_crop_edge(value: u32, origin: u32, span: u32, target: u32) -> u32 {
    if span == 0 || target == 0 {
        return 0;
    }
    let relative = value.saturating_sub(origin).min(span);
    let numerator = u64::from(relative) * u64::from(target);
    let denominator = u64::from(span);
    ((numerator + denominator / 2) / denominator).min(u64::from(target)) as u32
}

/// Composite one tile (or its intersection with the requested rect) directly
/// into the output-sized buffer. This avoids allocating a full tile-aligned
/// canvas for huge visible regions, which previously could use >1 GiB.
#[allow(clippy::too_many_arguments)]
fn place_tile_region<P>(
    output: &mut image::ImageBuffer<P, Vec<u8>>,
    tile_image: &image::ImageBuffer<P, Vec<u8>>,
    tile: u32,
    tx: u32,
    ty: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    out_w: u32,
    out_h: u32,
) where
    P: image::Pixel<Subpixel = u8> + 'static,
{
    let tile_origin_x = tx * tile;
    let tile_origin_y = ty * tile;
    let tile_w = tile_image.width();
    let tile_h = tile_image.height();
    let ix0 = x.max(tile_origin_x);
    let iy0 = y.max(tile_origin_y);
    let ix1 = (x + w).min(tile_origin_x + tile_w);
    let iy1 = (y + h).min(tile_origin_y + tile_h);
    if ix1 <= ix0 || iy1 <= iy0 {
        return;
    }
    let dx0 = scaled_crop_edge(ix0, x, w, out_w);
    let dy0 = scaled_crop_edge(iy0, y, h, out_h);
    let dx1 = scaled_crop_edge(ix1, x, w, out_w);
    let dy1 = scaled_crop_edge(iy1, y, h, out_h);
    if dx1 <= dx0 || dy1 <= dy0 {
        return;
    }
    let sx0 = ix0 - tile_origin_x;
    let sy0 = iy0 - tile_origin_y;
    let sw = ix1 - ix0;
    let sh = iy1 - iy0;
    let dw = dx1 - dx0;
    let dh = dy1 - dy0;
    let region = image::imageops::crop_imm(tile_image, sx0, sy0, sw, sh).to_image();
    if sw == dw && sh == dh {
        image::imageops::replace(output, &region, i64::from(dx0), i64::from(dy0));
        return;
    }
    let resized = image::imageops::resize(&region, dw, dh, image::imageops::FilterType::Lanczos3);
    image::imageops::replace(output, &resized, i64::from(dx0), i64::from(dy0));
}

fn read_tile(dir: &Path, tx: u32, ty: u32, alpha: bool) -> Option<TilePixels> {
    let key = (dir.to_path_buf(), tx, ty, alpha);
    if let Some(pixels) = tile_mem_get(&key) {
        return Some(pixels);
    }
    let path = dir.join(format!("{tx}_{ty}.{}", if alpha { "png" } else { "jpg" }));
    let image = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;
    let pixels = if alpha {
        TilePixels::Rgba(Arc::new(image.into_rgba8()))
    } else {
        TilePixels::Rgb(Arc::new(image.into_rgb8()))
    };
    tile_mem_put(key, pixels.clone());
    Some(pixels)
}

fn invalidate(dir: &Path) {
    tile_mem_remove_dir(dir);
    let _ = fs::remove_dir_all(dir);
}

pub(crate) fn generate(
    root: &Path,
    source: &Path,
    settings: &BuildSettings,
) -> Result<Manifest, String> {
    let orientation = crate::properties::orientation(source);
    let key = key(source, settings.page, orientation, settings.tile_size)?;
    let final_dir = root.join(&key);
    if let Some(manifest) = read_manifest(&final_dir)
        && manifest.complete
        && manifest.tile == settings.tile_size
    {
        return Ok(manifest);
    }
    let (image, alpha) = decode_for_tiles(source, settings.page, settings.max_pixels)?;
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return Err("tile source has zero dimensions".to_owned());
    }
    let pixels = if alpha {
        Pixels::Rgba(image.into_rgba8())
    } else {
        Pixels::Rgb(image.into_rgb8())
    };
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let temp_dir = root.join(format!(".tmp-{}-{stamp}", std::process::id()));
    crate::platform::create_private_dir_all(&temp_dir)
        .map_err(|error| format!("tile cache mkdir: {error}"))?;
    let result = write_tiles(
        &temp_dir,
        &pixels,
        width,
        height,
        settings.tile_size,
        settings.max_file_bytes,
    )
    .and_then(|bytes| {
        let manifest = Manifest {
            version: VERSION,
            width,
            height,
            tile: settings.tile_size,
            alpha,
            page: settings.page,
            bytes,
            complete: true,
            created: now_secs(),
        };
        let encoded = serde_json::to_vec_pretty(&manifest)
            .map_err(|error| format!("tile manifest encode: {error}"))?;
        crate::platform::write_private_file(&temp_dir.join("manifest.json"), &encoded)
            .map_err(|error| format!("tile manifest write: {error}"))?;
        touch(&temp_dir);
        Ok(manifest)
    });
    let manifest = match result {
        Ok(manifest) => manifest,
        Err(error) => {
            let _ = fs::remove_dir_all(&temp_dir);
            return Err(error);
        }
    };
    if final_dir.exists() {
        if let Some(existing) = read_manifest(&final_dir) {
            let _ = fs::remove_dir_all(&temp_dir);
            return Ok(existing);
        }
        let _ = fs::remove_dir_all(&final_dir);
    }
    fs::rename(&temp_dir, &final_dir).map_err(|error| {
        let _ = fs::remove_dir_all(&temp_dir);
        format!("tile cache rename: {error}")
    })?;
    Ok(manifest)
}

fn write_tiles(
    dir: &Path,
    pixels: &Pixels,
    width: u32,
    height: u32,
    tile: u32,
    max_file_bytes: u64,
) -> Result<u64, String> {
    let tile = tile.max(1);
    let columns = width.div_ceil(tile);
    let rows = height.div_ceil(tile);
    let count = u64::from(columns)
        .checked_mul(u64::from(rows))
        .filter(|count| *count <= 1_000_000)
        .ok_or_else(|| "tile grid is too large".to_owned())?;
    let mut specs = Vec::with_capacity(count as usize);
    for ty in 0..rows {
        for tx in 0..columns {
            let x = tx * tile;
            let y = ty * tile;
            let w = tile.min(width - x);
            let h = tile.min(height - y);
            specs.push((tx, ty, x, y, w, h));
        }
    }
    let threads = std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(1)
        .min(8)
        .min(specs.len().max(1));
    let chunk = specs.len().div_ceil(threads);
    let total = AtomicU64::new(0);
    let exceeded = AtomicBool::new(false);
    let limit_message = || format!("tile cache for this image exceeds {max_file_bytes} bytes");
    std::thread::scope(|scope| -> Result<(), String> {
        let mut handles = Vec::new();
        for chunk_specs in specs.chunks(chunk) {
            let total = &total;
            let exceeded = &exceeded;
            let limit_message = &limit_message;
            handles.push(scope.spawn(move || -> Result<(), String> {
                let reserve = |bytes: u64| -> Result<(), String> {
                    let new_total = total
                        .fetch_add(bytes, Ordering::Relaxed)
                        .saturating_add(bytes);
                    if new_total > max_file_bytes {
                        exceeded.store(true, Ordering::Relaxed);
                        return Err(limit_message());
                    }
                    Ok(())
                };
                for &(tx, ty, x, y, w, h) in chunk_specs {
                    if exceeded.load(Ordering::Relaxed) {
                        return Err(limit_message());
                    }
                    let path = dir.join(format!(
                        "{tx}_{ty}.{}",
                        if matches!(pixels, Pixels::Rgba(_)) {
                            "png"
                        } else {
                            "jpg"
                        }
                    ));
                    match pixels {
                        Pixels::Rgb(image) => {
                            let crop = image::imageops::crop_imm(image, x, y, w, h).to_image();
                            #[cfg(windows)]
                            {
                                // WIC's JPEG encoder is substantially faster
                                // than the pure-Rust encoder for tile batches.
                                if crate::wic::encode_jpeg_file(&path, w, h, crop.as_raw()).is_ok()
                                {
                                    let bytes = std::fs::metadata(&path)
                                        .map(|value| value.len())
                                        .unwrap_or(0);
                                    if let Err(error) = reserve(bytes) {
                                        let _ = std::fs::remove_file(&path);
                                        return Err(error);
                                    }
                                    continue;
                                }
                            }
                            let mut bytes = Vec::new();
                            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 92)
                                .encode_image(&crop)
                                .map_err(|error| format!("tile JPEG encode: {error}"))?;
                            reserve(bytes.len() as u64)?;
                            crate::platform::write_private_file(&path, &bytes)
                                .map_err(|error| format!("tile write: {error}"))?;
                        }
                        Pixels::Rgba(image) => {
                            let mut crop = image::imageops::crop_imm(image, x, y, w, h).to_image();
                            for pixel in crop.pixels_mut() {
                                if pixel[3] == 0 {
                                    pixel[0] = 0;
                                    pixel[1] = 0;
                                    pixel[2] = 0;
                                }
                            }
                            let mut bytes = Vec::new();
                            image::codecs::png::PngEncoder::new(&mut bytes)
                                .write_image(crop.as_raw(), w, h, image::ExtendedColorType::Rgba8)
                                .map_err(|error| format!("tile PNG encode: {error}"))?;
                            reserve(bytes.len() as u64)?;
                            crate::platform::write_private_file(&path, &bytes)
                                .map_err(|error| format!("tile write: {error}"))?;
                        }
                    }
                }
                Ok(())
            }));
        }
        for handle in handles {
            handle
                .join()
                .map_err(|_| "tile worker panicked".to_owned())??;
        }
        Ok(())
    })?;
    Ok(total.load(Ordering::Relaxed))
}

fn decode_for_tiles(
    source: &Path,
    page: u32,
    max_pixels: u64,
) -> Result<(DynamicImage, bool), String> {
    let extension = source
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(extension.as_str(), "jpg" | "jpeg") {
        #[cfg(not(windows))]
        {
            let image = crate::jpeg_large::decode_full(source, max_pixels)?;
            return Ok((image, false));
        }
        #[cfg(windows)]
        {
            let (width, height) = crate::jpeg_probe::probe(source)
                .map(|probe| (probe.width, probe.height))
                .ok_or_else(|| "JPEG header missing".to_owned())?;
            let image = crate::wic::decode_scaled(
                source,
                width.max(height),
                crate::thumbs::Fit::Long,
                page,
            )?;
            let orientation = crate::properties::orientation(source);
            return Ok((crate::thumbs::apply_orientation(image, orientation), false));
        }
    }
    if matches!(extension.as_str(), "tif" | "tiff") {
        let icc = crate::raw::tiff_icc(source);
        let image = crate::thumbs::decode_tiff_page(source, page, max_pixels, icc.as_deref())
            .map_err(|error| format!("{error:?}"))?;
        let orientation = crate::properties::orientation(source);
        let image = crate::thumbs::apply_orientation(image, orientation);
        let alpha = image.color().has_alpha();
        return Ok((image, alpha));
    }
    let image = crate::thumbs::decode_image_full(source, max_pixels)
        .map_err(|error| format!("{error:?}"))?;
    let orientation = crate::properties::orientation(source);
    let image = crate::thumbs::apply_orientation(image, orientation);
    let alpha = image.color().has_alpha();
    Ok((image, alpha))
}

fn load_calibration(cache_dir: &Path, settings: &ThumbnailsSettings) -> Calibration {
    let mut calibration = Calibration {
        ms_per_mp: [
            settings.tile_ms_per_mp_progressive,
            settings.tile_ms_per_mp_tiff,
            settings.tile_ms_per_mp_png,
            settings.tile_ms_per_mp_other,
        ],
        samples: [0; 4],
    };
    let path = tiles_root(cache_dir).join("calibration.json");
    let modified = fs::metadata(&path)
        .ok()
        .map(|metadata| modified_ns(&metadata))
        .unwrap_or_default();
    let file = {
        let cache = calibration_cache()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match cache.as_ref() {
            Some((cached_path, cached_modified, file))
                if cached_path == &path && *cached_modified == modified =>
            {
                Some(*file)
            }
            _ => None,
        }
    };
    let file = file.or_else(|| {
        let bytes = fs::read(&path).ok()?;
        let file = serde_json::from_slice::<CalibrationFile>(&bytes).ok()?;
        let mut cache = calibration_cache()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *cache = Some((path.clone(), modified, file));
        Some(file)
    });
    let Some(file) = file else {
        return calibration;
    };
    for class in CacheClass::ALL {
        let index = class.index();
        if file.samples[index] > 0
            && file.ms_per_mp[index].is_finite()
            && file.ms_per_mp[index] > 0.0
        {
            calibration.ms_per_mp[index] = file.ms_per_mp[index];
            calibration.samples[index] = file.samples[index];
        }
    }
    calibration
}

fn calibration_cache() -> &'static Mutex<Option<(PathBuf, u128, CalibrationFile)>> {
    static CACHE: OnceLock<Mutex<Option<(PathBuf, u128, CalibrationFile)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

pub(crate) fn observe_build(
    cache_dir: &Path,
    settings: &ThumbnailsSettings,
    class: CacheClass,
    pixels: u64,
    elapsed_ms: u128,
) {
    if pixels < 1_000_000 {
        return;
    }
    let class = class.index();
    let per_mp = (elapsed_ms as f32 / (pixels as f32 / 1_000_000.0)).clamp(0.05, 1000.0);
    static LOCK: Mutex<()> = Mutex::new(());
    let Ok(_guard) = LOCK.lock() else {
        return;
    };
    let root = tiles_root(cache_dir);
    let mut calibration = load_calibration(cache_dir, settings);
    let count = calibration.samples[class];
    if count >= 2
        && (per_mp > calibration.ms_per_mp[class] * 3.0
            || per_mp < calibration.ms_per_mp[class] / 3.0)
    {
        return;
    }
    let old = calibration.ms_per_mp[class];
    let new = if count == 0 {
        per_mp
    } else {
        old * 0.72 + per_mp * 0.28
    };
    let relative = if old > 0.0 {
        (new - old).abs() / old
    } else {
        1.0
    };
    calibration.ms_per_mp[class] = new;
    calibration.samples[class] = count.saturating_add(1);
    if count > 0 && relative < 0.12 {
        return;
    }
    let file = CalibrationFile {
        ms_per_mp: calibration.ms_per_mp,
        samples: calibration.samples,
    };
    if let Ok(bytes) = serde_json::to_vec_pretty(&file) {
        let _ = crate::platform::create_private_dir_all(&root);
        let _ = crate::platform::write_private_file(&root.join("calibration.json"), &bytes);
        *calibration_cache()
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
    }
}

pub(crate) fn maybe_start(state: &Arc<crate::state::AppState>, source: PathBuf, page: u32) {
    let settings = state.settings();
    maybe_cleanup(
        &settings.settings.cache_dir,
        settings.settings.thumbnails.tile_cache_max_bytes,
        settings.settings.thumbnails.tile_cache_max_age_days,
    );
    let Ok(probe) = probe_source(&source) else {
        return;
    };
    if !should_cache(
        &source,
        probe.header,
        &settings.settings.thumbnails,
        &settings.settings.cache_dir,
    ) {
        return;
    }
    let tile_size = settings.settings.thumbnails.tile_size;
    let root = tiles_root(&settings.settings.cache_dir);
    if lookup_probe(&root, &probe, page, tile_size).is_some() {
        return;
    }
    start_build(state, source, page, probe, &settings);
}

fn start_build(
    state: &Arc<crate::state::AppState>,
    source: PathBuf,
    page: u32,
    probe: Probe,
    settings: &crate::config::Snapshot,
) {
    let tile_size = settings.settings.thumbnails.tile_size;
    let cache_key = key_from_signature(&probe.signature, page, probe.orientation, tile_size);
    if !claim_build(&cache_key) {
        return;
    }
    let root = tiles_root(&settings.settings.cache_dir);
    let class = class_for(&source, probe.header);
    let peak = estimated_peak_bytes(&source, probe.header, &settings.settings.thumbnails);
    let cpu_max = settings.settings.thumbnails.tile_cpu_max_percent;
    let build = BuildSettings {
        page,
        tile_size,
        max_pixels: settings.settings.thumbnails.tile_max_pixels.max(1_000_000),
        max_file_bytes: settings.settings.thumbnails.tile_max_file_bytes,
    };
    let state = Arc::clone(state);
    let cache_dir = settings.settings.cache_dir.clone();
    let thumb_settings = settings.settings.thumbnails.clone();
    tokio::spawn(async move {
        let _permit = state.large_image_semaphore.acquire().await;
        let source_for_build = source.clone();
        let root_for_build = root.clone();
        let build_copy = build;
        let cache_dir_for_build = cache_dir.clone();
        let thumb_settings_for_build = thumb_settings.clone();
        let result = tokio::task::spawn_blocking(move || {
            if !load_ok(peak, cpu_max) {
                return Err("deferred".to_owned());
            }
            let started = Instant::now();
            let result = generate(&root_for_build, &source_for_build, &build_copy);
            if let Ok(manifest) = &result {
                observe_build(
                    &cache_dir_for_build,
                    &thumb_settings_for_build,
                    class,
                    u64::from(manifest.width) * u64::from(manifest.height),
                    started.elapsed().as_millis(),
                );
            }
            result.map(|_| ())
        })
        .await;
        release_build(&cache_key);
        match result {
            Ok(Ok(())) => {
                tracing::debug!(path = %source.display(), "tile cache built");
                maybe_cleanup(
                    &cache_dir,
                    thumb_settings.tile_cache_max_bytes,
                    thumb_settings.tile_cache_max_age_days,
                );
            }
            Ok(Err(error)) if error == "deferred" => {
                record_attempt(&cache_key);
            }
            Ok(Err(error)) => {
                tracing::warn!(path = %source.display(), %error, "tile cache build failed");
                write_failure(&root, &cache_key, &error);
            }
            Err(error) => {
                tracing::warn!(path = %source.display(), %error, "tile cache task failed");
                write_failure(&root, &cache_key, &error.to_string());
            }
        }
    });
}

pub(crate) fn status(
    state: &Arc<crate::state::AppState>,
    source: &Path,
    page: u32,
    allow_tiles: bool,
) -> TileStatus {
    let settings = state.settings();
    maybe_cleanup(
        &settings.settings.cache_dir,
        settings.settings.thumbnails.tile_cache_max_bytes,
        settings.settings.thumbnails.tile_cache_max_age_days,
    );
    let Ok(probe) = probe_source(source) else {
        return TileStatus {
            state: "unsupported",
            ready: false,
            building: false,
            due: false,
            pixels: 0,
            class: "other",
            reason: Some("no image header".to_owned()),
        };
    };
    let header = probe.header;
    let pixels = u64::from(header.width) * u64::from(header.height);
    let class = class_for(source, header);
    let due = should_cache(
        source,
        header,
        &settings.settings.thumbnails,
        &settings.settings.cache_dir,
    );
    if !due {
        return TileStatus {
            state: if settings.settings.thumbnails.tile_cache {
                "disabled"
            } else {
                "off"
            },
            ready: false,
            building: false,
            due: false,
            pixels,
            class: class.name(),
            reason: Some("below threshold or unsupported".to_owned()),
        };
    }
    let tile_size = settings.settings.thumbnails.tile_size;
    let root = tiles_root(&settings.settings.cache_dir);
    if lookup_probe(&root, &probe, page, tile_size).is_some() {
        return TileStatus {
            state: "ready",
            ready: true,
            building: false,
            due: true,
            pixels,
            class: class.name(),
            reason: None,
        };
    }
    let cache_key = key_from_signature(&probe.signature, page, probe.orientation, tile_size);
    if is_building(&cache_key) {
        return TileStatus {
            state: "building",
            ready: false,
            building: true,
            due: true,
            pixels,
            class: class.name(),
            reason: None,
        };
    }
    if let Some(failure) = recent_failure(&root, &cache_key) {
        return TileStatus {
            state: "failed",
            ready: false,
            building: false,
            due: true,
            pixels,
            class: class.name(),
            reason: Some(failure),
        };
    }
    if allow_tiles {
        start_build(state, source.to_path_buf(), page, probe.clone(), &settings);
        if is_building(&cache_key) {
            return TileStatus {
                state: "building",
                ready: false,
                building: true,
                due: true,
                pixels,
                class: class.name(),
                reason: None,
            };
        }
        if recent_attempt(&cache_key) {
            return TileStatus {
                state: "deferred",
                ready: false,
                building: false,
                due: true,
                pixels,
                class: class.name(),
                reason: Some("waiting for CPU or memory".to_owned()),
            };
        }
    }
    TileStatus {
        state: "missing",
        ready: false,
        building: false,
        due: true,
        pixels,
        class: class.name(),
        reason: None,
    }
}

fn failure_path(root: &Path, key: &str) -> PathBuf {
    root.join(key).join("fail.json")
}

fn write_failure(root: &Path, key: &str, message: &str) {
    let dir = root.join(key);
    let _ = crate::platform::create_private_dir_all(&dir);
    let body = serde_json::json!({ "at": now_secs(), "message": message });
    if let Ok(bytes) = serde_json::to_vec(&body) {
        let _ = crate::platform::write_private_file(&failure_path(root, key), &bytes);
    }
}

fn recent_failure(root: &Path, key: &str) -> Option<String> {
    let path = failure_path(root, key);
    let metadata = fs::metadata(&path).ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs();
    if now_secs().saturating_sub(modified) > FAILURE_TTL_SECS {
        let _ = fs::remove_file(path);
        return None;
    }
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|value| {
            value
                .get("message")
                .and_then(|v| v.as_str())
                .map(str::to_owned)
        })
}

fn claim_build(key: &str) -> bool {
    let mut building = building_set()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if !building.insert(key.to_owned()) {
        return false;
    }
    if let Some(last) = attempts()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(key)
        && last.elapsed() < Duration::from_secs(ATTEMPT_COOLDOWN_SECS)
    {
        building.remove(key);
        return false;
    }
    true
}

fn is_building(key: &str) -> bool {
    building_set()
        .lock()
        .map(|building| building.contains(key))
        .unwrap_or(false)
}

fn release_build(key: &str) {
    let mut building = building_set()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    building.remove(key);
}

fn record_attempt(key: &str) {
    attempts()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(key.to_owned(), Instant::now());
}

fn recent_attempt(key: &str) -> bool {
    attempts()
        .lock()
        .map(|attempts| {
            attempts.get(key).is_some_and(|instant| {
                instant.elapsed() < Duration::from_secs(ATTEMPT_COOLDOWN_SECS)
            })
        })
        .unwrap_or(false)
}

fn building_set() -> &'static Mutex<HashSet<String>> {
    static BUILDING: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    BUILDING.get_or_init(|| Mutex::new(HashSet::new()))
}

fn attempts() -> &'static Mutex<HashMap<String, Instant>> {
    static ATTEMPTS: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    ATTEMPTS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn maybe_cleanup(cache_dir: &Path, max_bytes: u64, max_age_days: u64) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = now_secs();
    let last = LAST.load(Ordering::Relaxed);
    if now.saturating_sub(last) < CLEANUP_INTERVAL_SECS {
        return;
    }
    if LAST
        .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let root = tiles_root(cache_dir);
    tokio::task::spawn_blocking(move || cleanup(&root, max_bytes, max_age_days));
}

fn cleanup(root: &Path, max_bytes: u64, max_age_days: u64) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let now = now_secs();
    let max_age = max_age_days.saturating_mul(24 * 60 * 60);
    let mut directories = Vec::new();
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(".tmp-") {
            if let Ok(metadata) = entry.metadata()
                && let Ok(modified) = metadata.modified()
                && now.saturating_sub(
                    modified
                        .duration_since(UNIX_EPOCH)
                        .map(|duration| duration.as_secs())
                        .unwrap_or(now),
                ) > 3600
            {
                let _ = fs::remove_dir_all(&path);
            }
            continue;
        }
        let Some(manifest) = read_manifest(&path) else {
            continue;
        };
        let used = fs::read_to_string(path.join("used"))
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(manifest.created);
        if max_age > 0 && now.saturating_sub(used) > max_age {
            let _ = fs::remove_dir_all(&path);
            continue;
        }
        total = total.saturating_add(manifest.bytes);
        directories.push((used, manifest.bytes, path));
    }
    if total <= max_bytes {
        return;
    }
    directories.sort_by_key(|(used, _, _)| *used);
    for (_used, bytes, path) in directories {
        if total <= max_bytes {
            break;
        }
        if let Some(name) = path.file_name().and_then(|name| name.to_str())
            && is_building(name)
        {
            continue;
        }
        if fs::remove_dir_all(&path).is_ok() {
            total = total.saturating_sub(bytes);
        }
    }
}

pub fn generate_cli(
    source: &Path,
    cache_dir: &Path,
    page: u32,
    tile_size: Option<u32>,
) -> Result<PathBuf, String> {
    let settings = ThumbnailsSettings::default();
    let root = tiles_root(cache_dir);
    let build = BuildSettings {
        page,
        tile_size: tile_size.unwrap_or(settings.tile_size),
        max_pixels: 1_000_000_000,
        max_file_bytes: settings.tile_max_file_bytes,
    };
    generate(&root, source, &build)?;
    let orientation = crate::properties::orientation(source);
    let key = key(source, page, orientation, build.tile_size)?;
    Ok(root.join(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_for(
        path: &Path,
        page: u32,
        orientation: u32,
        tile: u32,
    ) -> Result<String, std::io::Error> {
        key(path, page, orientation, tile).map_err(std::io::Error::other)
    }

    #[test]
    fn tile_memory_cache_reuses_and_drops_invalidated_dirs() {
        let dir = PathBuf::from("/tmp/filehub-tile-mem-test");
        let key = (dir.clone(), 0, 0, false);
        let image = Arc::new(RgbImage::from_pixel(4, 4, image::Rgb([1, 2, 3])));
        tile_mem_put(key.clone(), TilePixels::Rgb(Arc::clone(&image)));
        assert!(matches!(tile_mem_get(&key), Some(TilePixels::Rgb(_))));
        tile_mem_remove_dir(&dir);
        assert!(tile_mem_get(&key).is_none());
    }

    #[test]
    fn tile_key_is_content_addressed_and_page_aware() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let first = dir.path().join("first.jpg");
        let second = dir.path().join("second.jpg");
        image::RgbImage::new(1, 1).save_with_format(&first, image::ImageFormat::Png)?;
        image::RgbImage::new(1, 1).save_with_format(&second, image::ImageFormat::Png)?;
        let a = key_for(&first, 0, 1, 2048)?;
        let b = key_for(&second, 0, 1, 2048)?;
        assert_eq!(a, b);
        assert_ne!(a, key_for(&first, 1, 1, 2048)?);
        assert_ne!(a, key_for(&first, 0, 1, 1024)?);
        assert_ne!(a, key_for(&first, 0, 6, 2048)?);
        Ok(())
    }

    #[test]
    fn tile_roundtrip_crops_across_tile_boundaries() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source.png");
        let mut image = RgbImage::new(4000, 3000);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            *pixel = image::Rgb([(x % 251) as u8, (y % 241) as u8, ((x + y) % 239) as u8]);
        }
        DynamicImage::ImageRgb8(image).save(&source)?;
        let root = dir.path().join("tiles");
        let build = BuildSettings {
            page: 0,
            tile_size: 2048,
            max_pixels: 50_000_000,
            max_file_bytes: 1024 * 1024 * 1024,
        };
        let manifest = generate(&root, &source, &build)?;
        assert_eq!((manifest.width, manifest.height), (4000, 3000));
        let orientation = crate::properties::orientation(&source);
        let cropped = crop(&CropRequest {
            root: &root,
            source: &source,
            page: 0,
            orientation,
            tile_size: 2048,
            rect: CropRect {
                x: 1200,
                y: 1000,
                w: 900,
                h: 640,
            },
            out_w: 900,
            out_h: 640,
        })?;
        let cropped = cropped.ok_or("tile crop missed")?;
        assert_eq!((cropped.width(), cropped.height()), (900, 640));
        Ok(())
    }

    #[test]
    fn streaming_crop_matches_pixels_across_tile_boundaries()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("stream.png");
        let mut image = RgbaImage::new(1200, 700);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            *pixel = image::Rgba([(x % 251) as u8, (y % 241) as u8, ((x + y) % 239) as u8, 255]);
        }
        DynamicImage::ImageRgba8(image).save(&source)?;
        let root = dir.path().join("tiles");
        let build = BuildSettings {
            page: 0,
            tile_size: 512,
            max_pixels: 50_000_000,
            max_file_bytes: 1024 * 1024 * 1024,
        };
        generate(&root, &source, &build)?;
        let orientation = crate::properties::orientation(&source);
        let cropped = crop(&CropRequest {
            root: &root,
            source: &source,
            page: 0,
            orientation,
            tile_size: 512,
            rect: CropRect {
                x: 400,
                y: 200,
                w: 600,
                h: 400,
            },
            out_w: 600,
            out_h: 400,
        })?
        .ok_or("tile crop missed")?;
        assert_eq!((cropped.width(), cropped.height()), (600, 400));
        let rgba = cropped.to_rgba8();
        for &(px, py) in &[(0u32, 0u32), (111, 0), (112, 150), (599, 399)] {
            let sx = 400 + px;
            let sy = 200 + py;
            let expected = [
                (sx % 251) as u8,
                (sy % 241) as u8,
                ((sx + sy) % 239) as u8,
                255,
            ];
            assert_eq!(rgba.get_pixel(px, py).0, expected);
        }
        Ok(())
    }

    #[test]
    fn should_cache_uses_pixels_and_progressive_class() -> Result<(), Box<dyn std::error::Error>> {
        let settings = ThumbnailsSettings::default();
        let dir = tempfile::tempdir()?;
        let progressive = crate::thumbs::ImageHeader {
            width: 20_000,
            height: 10_000,
            jpeg: true,
            progressive: true,
            components: 4,
        };
        assert!(should_cache(
            Path::new("large.jpg"),
            progressive,
            &settings,
            dir.path()
        ));
        let small = crate::thumbs::ImageHeader {
            width: 2_000,
            height: 1_000,
            jpeg: true,
            progressive: true,
            components: 4,
        };
        assert!(!should_cache(
            Path::new("small.jpg"),
            small,
            &settings,
            dir.path()
        ));
        let baseline = crate::thumbs::ImageHeader {
            width: 20_000,
            height: 10_000,
            jpeg: true,
            progressive: false,
            components: 4,
        };
        let mut slow_baseline = settings;
        slow_baseline.tile_ms_per_mp_other = 10.0;
        assert!(should_cache(
            Path::new("large.jpg"),
            baseline,
            &slow_baseline,
            dir.path()
        ));
        Ok(())
    }
}
