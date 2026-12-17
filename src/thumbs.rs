use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::Response;
use image::GenericImageView;
use image::ImageEncoder;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::auth;
use crate::authz;
use crate::error::AppError;
use crate::fsops;
use crate::jobs::{JobKind, JobOutcome};
use crate::state::AppState;

mod cache;
mod video;

pub(crate) use cache::thumb_paths;
use cache::{
    image_response, matches_etag, maybe_prune_cache, not_modified, pending_response,
    touch_cache_file_async,
};
pub(crate) use video::detect_ffmpeg;
use video::{extract_video_frame, extract_video_frame_with_fallback, video_seek_seconds_for};

const FAILURE_TTL_SECS: i64 = 10 * 60;

/// Identifies the source image in `thumbnail.ready` / `thumbnail.failed`
/// events so the browser can reload only the affected thumbnail.
#[derive(Debug, Clone)]
pub(crate) struct ThumbScope {
    pub root_id: Option<i64>,
    pub share_id: Option<i64>,
    pub item_id: Option<i64>,
    pub path: String,
}

#[derive(Debug, Deserialize)]
pub struct CropQuery {
    root: i64,
    path: String,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    scale: Option<f64>,
    page: Option<u32>,
    /// `tiles=0` keeps mobile clients from starting an expensive tile build.
    tiles: Option<u8>,
}

/// High-resolution crop for the lightbox. Coordinates are in the EXIF-oriented
/// source image; the returned image is JPEG. Local roots only for now.
#[derive(Debug, Deserialize)]
pub struct TileStatusQuery {
    root: i64,
    path: String,
    page: Option<u32>,
    tiles: Option<u8>,
}

pub async fn tile_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<TileStatusQuery>,
) -> Result<axum::Json<serde_json::Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    let root = state
        .db
        .find_root(query.root, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    if root.is_remote() {
        return Ok(axum::Json(json!({
            "state": "disabled",
            "ready": false,
            "building": false,
            "due": false,
            "pixels": 0,
            "class": "remote",
            "reason": "remote roots use the peer cache",
        })));
    }
    let resolved = authz::resolve(&state, current.user.id, root.id, &query.path, false).await?;
    let page = query.page.unwrap_or(0);
    let allow_tiles = query.tiles != Some(0);
    let tile_state = Arc::clone(&state);
    let source = resolved.absolute.clone();
    let status = tokio::task::spawn_blocking(move || {
        crate::tiles::status(&tile_state, &source, page, allow_tiles)
    })
    .await
    .map_err(|error| AppError::internal(anyhow::anyhow!("tile status task failed: {error}")))?;
    let value =
        serde_json::to_value(status).map_err(|error| AppError::internal(anyhow::anyhow!(error)))?;
    Ok(axum::Json(value))
}

#[derive(Debug, Deserialize)]
pub struct TileManifestQuery {
    root: i64,
    path: String,
    page: Option<u32>,
    tiles: Option<u8>,
}

/// Manifest for the WebGPU/WebGL virtual-texture compositor. Local roots only;
/// remote roots and disabled sites fall back to `/thumb/crop` on the client.
pub async fn tile_manifest(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<TileManifestQuery>,
) -> Result<axum::Json<serde_json::Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    let root = state
        .db
        .find_root(query.root, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    if root.is_remote() {
        return Ok(axum::Json(json!({
            "state": "disabled",
            "reason": "remote roots use the peer cache",
        })));
    }
    let settings = state.settings();
    if !settings.settings.thumbnails.enabled {
        return Err(AppError::NotFound);
    }
    let resolved = authz::resolve(&state, current.user.id, root.id, &query.path, false).await?;
    let metadata = tokio::fs::metadata(&resolved.absolute)
        .await
        .map_err(fsops::io_error)?;
    if !metadata.is_file() {
        return Err(AppError::NotFound);
    }
    let page = query.page.unwrap_or(0);
    let allow_tiles = query.tiles != Some(0);
    let tile_state = Arc::clone(&state);
    let tile_source = resolved.absolute.clone();
    let (status, ready) = tokio::task::spawn_blocking(move || {
        let status = crate::tiles::status(&tile_state, &tile_source, page, allow_tiles);
        let ready = if status.state == "ready" {
            crate::tiles::ready_tiles(&tile_state, &tile_source, page)
                .map(|(manifest, _dir, key)| (manifest, key))
        } else {
            None
        };
        (status, ready)
    })
    .await
    .map_err(|error| AppError::internal(anyhow::anyhow!("tile manifest task failed: {error}")))?;
    if status.state == "ready"
        && let Some((manifest, key)) = ready
    {
        let tile = manifest.tile.max(1);
        let cols = manifest.width.div_ceil(tile);
        let rows = manifest.height.div_ceil(tile);
        return Ok(axum::Json(json!({
            "state": "ready",
            "width": manifest.width,
            "height": manifest.height,
            "tile_size": tile,
            "cols": cols,
            "rows": rows,
            "format": if manifest.alpha { "png" } else { "jpeg" },
            "orientation": 1,
            "alpha": manifest.alpha,
            "page": manifest.page,
            "key": key,
        })));
    }
    Ok(axum::Json(json!({
        "state": status.state,
        "reason": status.reason,
        "width": 0,
        "height": 0,
        "tile_size": settings.settings.thumbnails.tile_size,
        "cols": 0,
        "rows": 0,
        "format": "",
    })))
}

#[derive(Debug, Deserialize)]
pub struct TileQuery {
    root: i64,
    path: String,
    x: u32,
    y: u32,
    page: Option<u32>,
    #[allow(dead_code)]
    v: Option<String>,
}

/// A single cached tile image (`x` column, `y` row in the manifest's grid).
pub async fn tile(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<TileQuery>,
) -> Result<Response, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    let root = state
        .db
        .find_root(query.root, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    if root.is_remote() {
        return Err(AppError::bad_request(
            "tiles are not available for remote roots",
        ));
    }
    let settings = state.settings();
    if !settings.settings.thumbnails.enabled {
        return Err(AppError::NotFound);
    }
    let resolved = authz::resolve(&state, current.user.id, root.id, &query.path, false).await?;
    let metadata = tokio::fs::metadata(&resolved.absolute)
        .await
        .map_err(fsops::io_error)?;
    if !metadata.is_file() {
        return Err(AppError::NotFound);
    }
    let page = query.page.unwrap_or(0);
    let tile_state = Arc::clone(&state);
    let tile_source = resolved.absolute.clone();
    let Some((manifest, dir, key)) = tokio::task::spawn_blocking(move || {
        crate::tiles::ready_tiles(&tile_state, &tile_source, page)
    })
    .await
    .map_err(|error| AppError::internal(anyhow::anyhow!("tile lookup task failed: {error}")))?
    else {
        return Err(AppError::NotFound);
    };
    let tile = manifest.tile.max(1);
    let cols = manifest.width.div_ceil(tile);
    let rows = manifest.height.div_ceil(tile);
    if query.x >= cols || query.y >= rows {
        return Err(AppError::bad_request("tile coordinates out of range"));
    }
    let extension = if manifest.alpha { "png" } else { "jpg" };
    let path = dir.join(format!("{}_{}.{extension}", query.x, query.y));
    let bytes = tokio::fs::read(&path).await.map_err(fsops::io_error)?;
    let etag = format!("{key}-{page}-{}-{}-{extension}", query.x, query.y);
    image_response(bytes, &etag)
}

pub async fn crop(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<CropQuery>,
) -> Result<Response, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    let root = state
        .db
        .find_root(query.root, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    if root.is_remote() {
        return Err(AppError::bad_request(
            "crop is not available for remote roots",
        ));
    }
    if query.w == 0 || query.h == 0 {
        return Err(AppError::bad_request("crop dimensions must be positive"));
    }
    let resolved = authz::resolve(&state, current.user.id, root.id, &query.path, false).await?;
    let settings = state.settings();
    if !settings.settings.thumbnails.enabled {
        return Err(AppError::NotFound);
    }
    let source = resolved.absolute.clone();
    let page = query.page.unwrap_or(0);
    let allow_tiles = query.tiles != Some(0);
    let scale = query
        .scale
        .filter(|scale| scale.is_finite())
        .unwrap_or(1.0)
        .clamp(0.05, 4.0);
    let metadata = tokio::fs::metadata(&source)
        .await
        .map_err(fsops::io_error)?;
    if !metadata.is_file() {
        return Err(AppError::NotFound);
    }
    let extension = source
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if extension == "avif" {
        return Err(AppError::bad_request("crop is not available for AVIF yet"));
    }
    let raw_like = crate::raw::is_raw(&source);
    let preview = if raw_like {
        let source = source.clone();
        Some(
            tokio::task::spawn_blocking(move || crate::raw::preview_jpeg(&source))
                .await
                .map_err(|error| {
                    AppError::internal(anyhow::anyhow!("RAW crop task failed: {error}"))
                })?
                .ok_or_else(|| AppError::bad_request("RAW has no embedded preview"))?,
        )
    } else {
        None
    };
    let mut guessed_format: Option<image::ImageFormat> = None;
    let (raw_width, raw_height) = if let Some(bytes) = preview.as_deref() {
        crate::raw::jpeg_dims(bytes).ok_or_else(|| AppError::bad_request("invalid RAW preview"))?
    } else {
        let reader = image::ImageReader::open(&source)
            .map_err(|_| AppError::NotFound)?
            .with_guessed_format()
            .map_err(|_| AppError::NotFound)?;
        guessed_format = reader.format();
        reader
            .into_dimensions()
            .map_err(|_| AppError::bad_request("unsupported image format"))?
    };
    let orientation = if raw_like {
        crate::raw::orientation(&source) as u32
    } else {
        crate::properties::orientation(&source)
    };
    let (width, height) = if orientation >= 5 {
        (raw_height, raw_width)
    } else {
        (raw_width, raw_height)
    };
    let x = query.x.min(width.saturating_sub(1));
    let y = query.y.min(height.saturating_sub(1));
    let w = query.w.min(width.saturating_sub(x)).max(1);
    let h = query.h.min(height.saturating_sub(y)).max(1);
    let out_w = ((f64::from(w) * scale).round() as u32).max(1);
    let out_h = ((f64::from(h) * scale).round() as u32).max(1);
    if out_w as u64 * out_h as u64 > 12_000_000 {
        return Err(AppError::too_large("crop output exceeds 12 megapixels"));
    }
    let cache_dir = settings.settings.cache_dir.join("thumbs");
    let key = crop_cache_key(&source, x, y, w, h, page, scale)?;
    let cache_path = cache_dir
        .join("crops")
        .join(&key[0..2])
        .join(format!("{key}.jpg"));
    if let Ok(bytes) = tokio::fs::read(&cache_path).await {
        return image_response(bytes, &key);
    }
    // Serialize every crop decode/composite before touching tile caches or the
    // original image. Previously tile crops ran before this permit, so a burst
    // of zoom requests could allocate hundreds of MB each in parallel.
    let _permit = state
        .thumb_preview_semaphore
        .acquire()
        .await
        .map_err(|_| AppError::internal(anyhow::anyhow!("crop worker closed")))?;
    // Another request with the same crop key may have filled the cache while
    // this one waited for the preview permit.
    if let Ok(bytes) = tokio::fs::read(&cache_path).await {
        return image_response(bytes, &key);
    }
    let header_source = source.clone();
    let header = tokio::task::spawn_blocking(move || inspect_image(&header_source))
        .await
        .map_err(|error| AppError::internal(anyhow::anyhow!("crop header task failed: {error}")))?;
    let max_pixels = settings.settings.thumbnails.max_pixels;
    let lossless = matches!(
        guessed_format,
        Some(image::ImageFormat::Png | image::ImageFormat::Bmp | image::ImageFormat::Ico)
    ) || matches!(extension.as_str(), "png" | "apng" | "bmp" | "ico");
    let extension_matches_format = match guessed_format {
        Some(image::ImageFormat::Jpeg) => matches!(extension.as_str(), "jpg" | "jpeg"),
        Some(image::ImageFormat::Png) => matches!(extension.as_str(), "png" | "apng"),
        Some(image::ImageFormat::Tiff) => matches!(extension.as_str(), "tif" | "tiff"),
        Some(image::ImageFormat::Bmp) => extension == "bmp",
        Some(image::ImageFormat::Ico) => extension == "ico",
        _ => true,
    };
    let direct_possible = match guessed_format {
        Some(image::ImageFormat::Png | image::ImageFormat::Bmp | image::ImageFormat::Ico) => header
            .is_some_and(|header| u64::from(header.width) * u64::from(header.height) <= max_pixels),
        _ => true,
    };
    let tile_due = extension_matches_format
        && header.is_some_and(|header| {
            crate::tiles::should_cache(
                &source,
                header,
                &settings.settings.thumbnails,
                &settings.settings.cache_dir,
            )
        });
    if tile_due
        && preview_crop_sufficient(
            settings.settings.thumbnails.preview_edge,
            width,
            height,
            w,
            h,
            out_w,
            out_h,
        )
        && let Some(image) = crop_from_preview(
            &cache_dir,
            settings.settings.thumbnails.preview_edge,
            &source,
            PreviewCrop {
                page,
                width,
                height,
                rect: crate::tiles::CropRect { x, y, w, h },
                out_w,
                out_h,
            },
        )
        .await?
    {
        let encoded = encode_crop_output(&image, 90, lossless)?;
        if let Some(parent) = cache_path.parent() {
            let _ = crate::platform::create_private_dir_all(parent);
        }
        let _ = crate::platform::write_private_file(&cache_path, &encoded);
        return image_response(encoded, &key);
    }
    if tile_due {
        let orientation = crate::properties::orientation(&source);
        let tile_size = settings.settings.thumbnails.tile_size;
        let tile_root = crate::tiles::tiles_root(&settings.settings.cache_dir);
        let tile_source = source.clone();
        let tile_result = tokio::task::spawn_blocking(move || {
            crate::tiles::crop(&crate::tiles::CropRequest {
                root: &tile_root,
                source: &tile_source,
                page,
                orientation,
                tile_size,
                rect: crate::tiles::CropRect { x, y, w, h },
                out_w,
                out_h,
            })
        })
        .await;
        match tile_result {
            Ok(Ok(Some(image))) => {
                tracing::debug!(path = %source.display(), "tile cache crop");
                let encoded = encode_crop_output(&image, 90, lossless)?;
                if let Some(parent) = cache_path.parent() {
                    let _ = crate::platform::create_private_dir_all(parent);
                }
                let _ = crate::platform::write_private_file(&cache_path, &encoded);
                return image_response(encoded, &key);
            }
            Ok(Ok(None)) => {}
            Ok(Err(error)) => {
                tracing::warn!(path = %source.display(), %error, "tile crop failed");
            }
            Err(error) => {
                tracing::warn!(path = %source.display(), %error, "tile crop task failed");
            }
        }
        if allow_tiles {
            let tile_state = Arc::clone(&state);
            let tile_source = source.clone();
            let _ = tokio::task::spawn_blocking(move || {
                crate::tiles::maybe_start(&tile_state, tile_source, page);
            })
            .await;
        }
        // JPEG/TIFF (and small PNG/BMP/ICO) can fall through to a direct
        // original crop. Large PNG/BMP/ICO cannot be decoded by the image
        // crate under the preview limit, so keep the preview as a loading
        // placeholder until the tile cache is ready.
        if !direct_possible {
            if let Some(image) = crop_from_preview(
                &cache_dir,
                settings.settings.thumbnails.preview_edge,
                &source,
                PreviewCrop {
                    page,
                    width,
                    height,
                    rect: crate::tiles::CropRect { x, y, w, h },
                    out_w,
                    out_h,
                },
            )
            .await?
            {
                let encoded = encode_crop_output(&image, 90, lossless)?;
                let mut response = image_response(encoded, &key)?;
                response
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                return Ok(response);
            }
            return Err(AppError::too_large(
                "preview is still being generated for this very large image",
            ));
        }
    }
    let job_source = source.clone();
    let job_preview = preview;
    let jpeg_max_pixels = settings.settings.thumbnails.jpeg_max_pixels;
    let jpeg_large = guessed_format == Some(image::ImageFormat::Jpeg)
        && !raw_like
        && header
            .is_some_and(|header| u64::from(header.width) * u64::from(header.height) > max_pixels);
    let tiff_large = guessed_format == Some(image::ImageFormat::Tiff)
        && header
            .is_some_and(|header| u64::from(header.width) * u64::from(header.height) > max_pixels)
        && crate::tiff_stream::probe(&source).is_some();
    // Decode the source large enough that the crop region itself has at least
    // the requested output resolution, instead of scaling the whole image down
    // to the crop width and then upscaling the crop.
    let needed_width = ((u64::from(width.max(1)) * u64::from(out_w)).div_ceil(u64::from(w.max(1))))
        .min(u64::from(width.max(1)))
        .max(1);
    let decode_width = needed_width as u32;
    let cancel = tokio_util::sync::CancellationToken::new();
    let _large_permit =
        if jpeg_large || tiff_large {
            Some(
                state.large_image_semaphore.acquire().await.map_err(|_| {
                    AppError::internal(anyhow::anyhow!("large image worker closed"))
                })?,
            )
        } else {
            None
        };
    let bytes = tokio::task::spawn_blocking(move || {
        if jpeg_large {
            #[cfg(windows)]
            {
                match crate::wic::crop_dynamic(&job_source, x, y, w, h, out_w, out_h, page) {
                    Ok(image) => return encode_crop_output(&image, 90, lossless),
                    Err(error) => {
                        tracing::warn!(path = %job_source.display(), %error, "WIC JPEG crop failed");
                        return Err(ThumbError::failed("decode", error));
                    }
                }
            }
            #[cfg(not(windows))]
            {
                let rgb = crate::jpeg_large::crop_rgb(&job_source, x, y, w, h, out_w, out_h)
                    .map_err(|error| ThumbError::failed("decode", error))?;
                return encode_crop_output(&image::DynamicImage::ImageRgb8(rgb), 90, lossless);
            }
        }
        if tiff_large {
            #[cfg(windows)]
            if let Ok(image) = crate::wic::crop_dynamic(&job_source, x, y, w, h, out_w, out_h, page)
            {
                return encode_crop_output(&image, 90, lossless);
            }
            let image =
                crate::tiff_stream::crop_dynamic(&job_source, x, y, w, h, out_w, out_h, page, None)
                    .map_err(|error| ThumbError::failed("decode", error))?;
            return encode_crop_output(&image, 90, lossless);
        }
        let image = if let Some(bytes) = job_preview.as_deref() {
            decode_jpeg_bytes(bytes, decode_width, Fit::Width, jpeg_max_pixels)?
        } else if guessed_format == Some(image::ImageFormat::Jpeg) {
            decode_jpeg(&job_source, decode_width, Fit::Width, jpeg_max_pixels)?
        } else if guessed_format == Some(image::ImageFormat::Tiff) {
            let icc = crate::raw::tiff_icc(&job_source);
            decode_tiff_page(&job_source, page, max_pixels, icc.as_deref())?
        } else {
            decode_image(&job_source, max_pixels)?
        };
        if cancel.is_cancelled() {
            return Err(ThumbError::Cancelled);
        }
        let image = apply_orientation(image, orientation);
        let decoded_width = image.width().max(1);
        let decoded_height = image.height().max(1);
        let sx = f64::from(decoded_width) / f64::from(width.max(1));
        let sy = f64::from(decoded_height) / f64::from(height.max(1));
        let cx = (f64::from(x) * sx)
            .round()
            .clamp(0.0, f64::from(decoded_width.saturating_sub(1))) as u32;
        let cy = (f64::from(y) * sy)
            .round()
            .clamp(0.0, f64::from(decoded_height.saturating_sub(1))) as u32;
        let cw = (f64::from(w) * sx).round().max(1.0) as u32;
        let ch = (f64::from(h) * sy).round().max(1.0) as u32;
        let cw = cw.min(decoded_width.saturating_sub(cx)).max(1);
        let ch = ch.min(decoded_height.saturating_sub(cy)).max(1);
        let crop = image.crop_imm(cx, cy, cw, ch);
        let resized = if crop.width() != out_w || crop.height() != out_h {
            crop.resize_exact(out_w, out_h, image::imageops::FilterType::Lanczos3)
        } else {
            crop
        };
        encode_crop_output(&resized, 90, lossless)
    })
    .await
    .map_err(|error| AppError::internal(anyhow::anyhow!("crop task failed: {error}")))?;
    let bytes = match bytes {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(path = %source.display(), x, y, w, h, out_w, out_h, ?error, "crop failed");
            return Err(error.into());
        }
    };
    if let Some(parent) = cache_path.parent() {
        let _ = crate::platform::create_private_dir_all(parent);
    }
    let _ = crate::platform::write_private_file(&cache_path, &bytes);
    maybe_prune_cache(&cache_dir, settings.settings.thumbnails.cache_max_bytes);
    image_response(bytes, &key)
}

fn crop_cache_key(
    source: &Path,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    page: u32,
    scale: f64,
) -> Result<String, AppError> {
    let metadata = std::fs::metadata(source).map_err(io_error)?;
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(source.to_string_lossy().as_bytes());
    hasher.update(metadata.len().to_le_bytes());
    hasher.update(mtime.to_le_bytes());
    hasher.update(x.to_le_bytes());
    hasher.update(y.to_le_bytes());
    hasher.update(w.to_le_bytes());
    hasher.update(h.to_le_bytes());
    hasher.update(page.to_le_bytes());
    hasher.update(scale.to_bits().to_le_bytes());
    hasher.update(b"crop-v4");
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[derive(Debug, Deserialize)]
pub struct ThumbQuery {
    root: i64,
    path: String,
    w: Option<u32>,
    edge: Option<u32>,
    fit: Option<String>,
    page: Option<u32>,
    wait: Option<String>,
    panorama: Option<u8>,
}

pub(crate) use crate::imageops::{Fit, ImageHeader, apply_orientation};

pub async fn thumb(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ThumbQuery>,
) -> Result<Response, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    let root = state
        .db
        .find_root(query.root, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    let edge_cap = if query.panorama == Some(1) {
        settings_edge(&state).max(8192)
    } else {
        settings_edge(&state)
    };
    if root.is_remote() {
        let edge = query
            .edge
            .unwrap_or_else(|| query.w.unwrap_or(256))
            .clamp(16, edge_cap);
        return crate::federation::proxy::thumb(
            &state,
            current.user.id,
            &root,
            &query.path,
            query.w.unwrap_or(256),
            edge,
            Fit::from_query(query.fit.as_deref()).as_str(),
        )
        .await;
    }
    let resolved = authz::resolve(&state, current.user.id, root.id, &query.path, false).await?;
    let source = resolved.absolute.clone();
    let fit = Fit::from_query(query.fit.as_deref());
    let page = query.page.unwrap_or(0);
    let edge = query
        .edge
        .unwrap_or_else(|| query.w.unwrap_or(256))
        .clamp(16, edge_cap);
    thumbnail_response(
        &state,
        source,
        edge,
        edge,
        fit,
        page,
        current.user.id,
        &headers,
        Some(ThumbScope {
            root_id: Some(root.id),
            share_id: None,
            item_id: None,
            path: resolved.relative,
        }),
        wants_wait(query.wait.as_deref()),
    )
    .await
}

pub(crate) fn wants_wait(value: Option<&str>) -> bool {
    value.is_some_and(|value| matches!(value, "1" | "true" | "yes" | "on"))
}

fn cached_thumbnail_long(bytes: &[u8]) -> Option<u64> {
    let (cached_width, cached_height) = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    Some(u64::from(cached_width.max(cached_height)))
}

#[cfg(test)]
fn cached_thumbnail_matches(bytes: &[u8], width: u32, header: Option<ImageHeader>) -> bool {
    if width < 1024 {
        return true;
    }
    let Some(cached_long) = cached_thumbnail_long(bytes) else {
        return false;
    };
    if cached_long >= u64::from(width) {
        return true;
    }
    let Some(header) = header else {
        return true;
    };
    let source_long = u64::from(header.width.max(header.height));
    let expected_long = u64::from(width).min(source_long);
    cached_long.saturating_add(1) >= expected_long
}

fn failure_record_is_stale(value: &serde_json::Value) -> bool {
    let version = value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    if version < 4 {
        return true;
    }
    let at = value
        .get("at")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    at <= 0 || crate::db::unix_now().saturating_sub(at) > FAILURE_TTL_SECS
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn thumbnail_response(
    state: &Arc<AppState>,
    source: PathBuf,
    width: u32,
    edge: u32,
    fit: Fit,
    page: u32,
    user_id: i64,
    headers: &HeaderMap,
    scope: Option<ThumbScope>,
    wait: bool,
) -> Result<Response, AppError> {
    let settings = state.settings();
    if !settings.settings.thumbnails.enabled {
        return Err(AppError::NotFound);
    }
    if is_avif_extension(&source) && !settings.settings.thumbnails.avif {
        return Err(AppError::NotFound);
    }
    let cache_dir = settings.settings.cache_dir.join("thumbs");
    let (cache_key, cache_path, failure_path) =
        thumb_paths(&cache_dir, &source, width, fit, edge, page)?;

    if matches_etag(headers, &cache_key) {
        return not_modified(&cache_key);
    }

    if let Ok(bytes) = tokio::fs::read(&cache_path).await {
        let valid = if width < 1024 {
            true
        } else {
            match cached_thumbnail_long(&bytes) {
                Some(cached_long) if cached_long >= u64::from(width) => true,
                Some(cached_long) => {
                    // Only inspect the source header when a stale small cache
                    // file could matter. Most cache hits skip the 2 MiB JPEG
                    // prefix read entirely.
                    let header_source = source.clone();
                    let header = tokio::task::spawn_blocking(move || inspect_image(&header_source))
                        .await
                        .ok()
                        .flatten();
                    header.is_none_or(|header| {
                        let source_long = u64::from(header.width.max(header.height));
                        let expected_long = u64::from(width).min(source_long);
                        cached_long.saturating_add(1) >= expected_long
                    })
                }
                None => false,
            }
        };
        if valid {
            touch_cache_file_async(cache_path.clone()).await;
            return image_response(bytes, &cache_key);
        }
        let _ = tokio::fs::remove_file(&cache_path).await;
    }
    if let Ok(bytes) = tokio::fs::read(&failure_path).await {
        let record = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or_default();
        if failure_record_is_stale(&record) {
            let _ = tokio::fs::remove_file(&failure_path).await;
        } else {
            return Err(AppError::NotFound);
        }
    }

    let job = if let Some(job) = state.jobs.active_job_exact(JobKind::Thumbnail, &cache_key) {
        job
    } else {
        let max_source = settings.settings.thumbnails.max_source_bytes;
        let max_pixels = settings.settings.thumbnails.max_pixels;
        let jpeg_max_pixels = settings.settings.thumbnails.jpeg_max_pixels;
        let video_seek_seconds = settings.settings.thumbnails.video_seek_seconds;
        let video_seek_percent = settings.settings.thumbnails.video_seek_percent;
        let video_timeout_secs = settings.settings.thumbnails.video_timeout_secs.max(1);
        let job_state = Arc::clone(state);
        let job_source = source.clone();
        let job_cache_dir = cache_dir.clone();
        let job_cache_path = cache_path.clone();
        let job_failure_path = failure_path.clone();
        let job_cache_max_bytes = settings.settings.thumbnails.cache_max_bytes;
        let job_prune_dir = job_cache_dir.clone();
        let job_ffmpeg = state.ffmpeg.clone();
        let header_source = source.clone();
        let source_header = tokio::task::spawn_blocking(move || inspect_image(&header_source))
            .await
            .ok()
            .flatten();
        // Only the full 2048 preview reserves the single large-image slot.
        // Grid and 1024 loading thumbnails must not block it; they use the
        // list lane and usually decode from the embedded thumbnail.
        let large = width >= 2048
            && source_header.is_some_and(|header| {
                u64::from(header.width) * u64::from(header.height) > max_pixels
            });
        let job_key = cache_key.clone();
        let job_log_source = job_source.clone();
        let cancel_scope = scope.as_ref().and_then(|scope| {
            let root_id = scope.root_id?;
            let path = scope.path.replace('\\', "/");
            if width >= 1024 {
                Some(format!("file:{root_id}:{path}"))
            } else {
                let dir = path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
                Some(format!("dir:{root_id}:{dir}"))
            }
        });
        let payload = json!({
            "source": source.to_string_lossy(),
            "width": width,
            "fit": fit.as_str(),
            "edge": edge,
            "page": page,
            "cancel_scope": cancel_scope,
        });
        let outcome = state
            .jobs
            .submit(
                JobKind::Thumbnail,
                cache_key.clone(),
                user_id,
                payload,
                1,
                width >= 2048,
                move |ctx| async move {
                    let cancel = ctx.token();
                    // Select the lane by output size: a 256px list thumbnail must
                    // never occupy the reserved full-size preview lane, even for
                    // a 50MP source image.
                    let semaphore = if width >= 2048 {
                        Arc::clone(&job_state.thumb_preview_semaphore)
                    } else {
                        Arc::clone(&job_state.thumb_semaphore)
                    };
                    let _permit = semaphore.acquire().await.map_err(|_| {
                        AppError::internal(anyhow::anyhow!("thumbnail worker closed"))
                    })?;
                    if large {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        if cancel.is_cancelled() {
                            return Err(AppError::Cancelled);
                        }
                    }
                    let _large_permit = if large {
                        Some(
                            job_state
                                .large_image_semaphore
                                .acquire()
                                .await
                                .map_err(|_| {
                                    AppError::internal(anyhow::anyhow!("large image worker closed"))
                                })?,
                        )
                    } else {
                        None
                    };
                    if large && cancel.is_cancelled() {
                        return Err(AppError::Cancelled);
                    }
                    let scan_cancel = cancel.clone();
                    let started = Instant::now();
                    let result = tokio::task::spawn_blocking(move || {
                        generate_thumbnail(
                            &job_source,
                            width,
                            fit,
                            page,
                            max_source,
                            max_pixels,
                            jpeg_max_pixels,
                            job_ffmpeg.as_deref(),
                            video_seek_seconds,
                            video_seek_percent,
                            video_timeout_secs,
                            &scan_cancel,
                            &job_cache_dir,
                            &job_cache_path,
                        )
                    })
                    .await
                    .map_err(|err| {
                        AppError::internal(anyhow::anyhow!("thumbnail task failed: {err}"))
                    })?;
                    match result {
                        Ok(bytes) => {
                            let _ = std::fs::remove_file(&job_failure_path);
                            maybe_prune_cache(&job_prune_dir, job_cache_max_bytes);
                            tracing::debug!(
                                path = %job_log_source.display(),
                                width,
                                bytes = bytes.len(),
                                duration_ms = started.elapsed().as_millis() as u64,
                                "thumbnail generated"
                            );
                            Ok(JobOutcome::done(
                                json!({ "cache_key": job_key, "bytes": bytes.len() }),
                                1,
                                1,
                            ))
                        }
                        Err(ThumbError::Cancelled) => Err(AppError::Cancelled),
                        Err(ThumbError::Failed { reason, message }) => {
                            if let Some(parent) = job_failure_path.parent() {
                                let _ = crate::platform::create_private_dir_all(parent);
                            }
                            let record = json!({
                                "reason": reason,
                                "message": message,
                                "version": 5,
                                "at": crate::db::unix_now(),
                            });
                            let _ = crate::platform::write_private_file(
                                &job_failure_path,
                                record.to_string().as_bytes(),
                            );
                            tracing::warn!(
                                path = %job_log_source.display(),
                                width,
                                %reason,
                                %message,
                                duration_ms = started.elapsed().as_millis() as u64,
                                "thumbnail generation failed"
                            );
                            Err(AppError::NotFound)
                        }
                    }
                },
            )
            .await?;
        outcome.job
    };

    if !wait {
        spawn_thumb_notifier(
            Arc::clone(state),
            job.id.clone(),
            user_id,
            scope.clone(),
            edge,
        );
        return pending_response();
    }

    let finished = if job.is_finished() {
        job
    } else {
        match tokio::time::timeout(
            std::time::Duration::from_secs(120),
            state.jobs.wait_for(&job.id),
        )
        .await
        {
            Ok(Some(job)) => job,
            Ok(None) => {
                return Err(AppError::internal(anyhow::anyhow!(
                    "thumbnail job disappeared"
                )));
            }
            Err(_) => {
                return Err(AppError::internal(anyhow::anyhow!(
                    "thumbnail generation timed out"
                )));
            }
        }
    };

    match finished.status.as_str() {
        "completed" => {
            let bytes = tokio::fs::read(&cache_path)
                .await
                .map_err(|err| AppError::internal(anyhow::Error::from(err)))?;
            maybe_prune_cache(&cache_dir, settings.settings.thumbnails.cache_max_bytes);
            image_response(bytes, &cache_key)
        }
        "cancelled" => Err(AppError::NotFound),
        _ => {
            tracing::warn!(
                cache_key = %cache_key,
                error = finished.error.as_deref().unwrap_or("unknown error"),
                "thumbnail job failed"
            );
            Err(AppError::NotFound)
        }
    }
}

fn thumb_notifier_seen() -> &'static Mutex<HashSet<String>> {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(HashSet::new()))
}

fn spawn_thumb_notifier(
    state: Arc<AppState>,
    job_id: String,
    user_id: i64,
    scope: Option<ThumbScope>,
    width: u32,
) {
    let Some(scope) = scope else {
        return;
    };
    let key = format!(
        "{job_id}:{}:{}:{}:{}:{width}",
        scope.root_id.unwrap_or(0),
        scope.share_id.unwrap_or(0),
        scope.item_id.unwrap_or(0),
        scope.path
    );
    {
        let mut seen = thumb_notifier_seen()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if seen.len() > 4096 {
            seen.clear();
        }
        if !seen.insert(key.clone()) {
            return;
        }
    }
    tokio::spawn(async move {
        let Some(finished) = state.jobs.wait_for(&job_id).await else {
            thumb_notifier_seen()
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .remove(&key);
            return;
        };
        let event = match finished.status.as_str() {
            "completed" => "thumbnail.ready",
            "failed" | "cancelled" => "thumbnail.failed",
            _ => {
                thumb_notifier_seen()
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .remove(&key);
                return;
            }
        };
        publish_thumb_event(&state, event, user_id, &Some(scope), width);
        thumb_notifier_seen()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(&key);
    });
}

fn publish_thumb_event(
    state: &Arc<AppState>,
    event: &str,
    user_id: i64,
    scope: &Option<ThumbScope>,
    width: u32,
) {
    let Some(scope) = scope else {
        return;
    };
    let data = json!({
        "root": scope.root_id,
        "share": scope.share_id,
        "item": scope.item_id,
        "path": scope.path,
        "width": width,
    });
    if let Some(share_id) = scope.share_id {
        state.events.publish_share(event, share_id, data);
    } else {
        state.events.publish(event, Some(user_id), data);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn can_preview(name: &str, video_enabled: bool) -> bool {
    let lower = name.to_ascii_lowercase();
    let Some(extension) = lower.rsplit_once('.').map(|(_, extension)| extension) else {
        return false;
    };
    if matches!(
        extension,
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "tiff" | "tif" | "bmp" | "ico" | "avif"
    ) {
        return true;
    }
    if crate::raw::is_raw_name(name) {
        return true;
    }
    #[cfg(windows)]
    if matches!(extension, "psd" | "psb" | "ai" | "pdf") {
        return true;
    }
    video_enabled && matches!(extension, "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v")
}

#[derive(Debug)]
pub(crate) enum ThumbError {
    Cancelled,
    Failed {
        reason: &'static str,
        message: String,
    },
}

impl ThumbError {
    fn failed(reason: &'static str, message: impl Into<String>) -> Self {
        Self::Failed {
            reason,
            message: message.into(),
        }
    }
}

impl From<ThumbError> for AppError {
    fn from(error: ThumbError) -> Self {
        match error {
            ThumbError::Cancelled => AppError::Cancelled,
            ThumbError::Failed { .. } => AppError::NotFound,
        }
    }
}

fn is_video_extension(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        name.rsplit_once('.').map(|(_, extension)| extension),
        Some("mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v")
    )
}

fn is_avif_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("avif"))
}

#[allow(clippy::too_many_arguments)]
fn generate_thumbnail(
    source: &Path,
    width: u32,
    fit: Fit,
    page: u32,
    max_source: u64,
    max_pixels: u64,
    jpeg_max_pixels: u64,
    ffmpeg: Option<&Path>,
    video_seek_seconds: u64,
    video_seek_percent: u32,
    video_timeout_secs: u64,
    cancel: &CancellationToken,
    cache_dir: &Path,
    cache_path: &Path,
) -> Result<Vec<u8>, ThumbError> {
    if cancel.is_cancelled() {
        return Err(ThumbError::Cancelled);
    }
    let metadata = std::fs::metadata(source)
        .map_err(|error| ThumbError::failed("io", format!("failed to read metadata: {error}")))?;
    if !metadata.is_file() {
        return Err(ThumbError::failed("unsupported", "source is not a file"));
    }
    // Video files are handled by ffmpeg and can legitimately be several GB;
    // the source-size guard only applies to images decoded in memory.
    let video_like = is_video_extension(source);
    let raw_like = crate::raw::is_raw(source);
    let avif_like = is_avif_extension(source);
    // RAW only reads an embedded JPEG and AVIF is decoded by ffmpeg, so their
    // source file can be much larger than the in-memory image limit.
    if !video_like && !raw_like && !avif_like && metadata.len() > max_source {
        return Err(ThumbError::failed(
            "max_source",
            format!(
                "source is {} bytes; limit is {max_source} bytes",
                metadata.len()
            ),
        ));
    }

    // Decide by content, not extension: downloads often carry a .jpeg name
    // while the payload is PNG/WebP and vice versa.
    let guessed = image::ImageReader::open(source)
        .ok()
        .and_then(|reader| reader.with_guessed_format().ok())
        .and_then(|reader| reader.format());
    let extension = source
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let header = inspect_image(source);
    let jpeg_large = guessed == Some(image::ImageFormat::Jpeg)
        && header
            .is_some_and(|header| u64::from(header.width) * u64::from(header.height) > max_pixels);
    let tiff_large = matches!(extension.as_str(), "tif" | "tiff")
        && header
            .is_some_and(|header| u64::from(header.width) * u64::from(header.height) > max_pixels)
        && crate::tiff_stream::probe(source).is_some();
    let embedded_thumbnail = if !raw_like
        && guessed == Some(image::ImageFormat::Jpeg)
        && ((jpeg_large && width <= 1024) || width <= 192)
    {
        crate::jpeg_probe::embedded_thumbnail(source)
    } else {
        None
    };
    let decoded = (|| -> Result<image::DynamicImage, ThumbError> {
        if let Some(bytes) = embedded_thumbnail.as_deref()
            && let Ok(image) = decode_jpeg_bytes(bytes, width, fit, jpeg_max_pixels)
        {
            return Ok(image);
        }
        Ok(if raw_like {
            let preview = crate::raw::preview_jpeg(source).ok_or_else(|| {
                ThumbError::failed("raw_preview", "RAW has no embedded JPEG preview")
            })?;
            decode_jpeg_bytes(&preview, width, fit, jpeg_max_pixels)?
        } else if matches!(extension.as_str(), "tif" | "tiff") {
            if tiff_large {
                decode_large_tiff(source, width, fit, page, cancel)?
            } else {
                let icc = crate::raw::tiff_icc(source);
                decode_tiff_page(source, page, max_pixels, icc.as_deref())?
            }
        } else if avif_like {
            let Some(ffmpeg) = ffmpeg else {
                return Err(ThumbError::failed(
                    "ffmpeg_missing",
                    "ffmpeg is required for AVIF previews",
                ));
            };
            extract_video_frame(ffmpeg, source, width, 0.0, video_timeout_secs, cancel)?
        } else if guessed == Some(image::ImageFormat::Jpeg) {
            if jpeg_large {
                decode_large_jpeg(source, width, fit, page, jpeg_max_pixels)?
            } else {
                decode_jpeg(source, width, fit, jpeg_max_pixels)?
            }
        } else if guessed.is_some() {
            decode_image(source, max_pixels)?
        } else {
            let Some(ffmpeg) = ffmpeg else {
                return Err(ThumbError::failed(
                    "unsupported",
                    "no decoder is available for this file",
                ));
            };
            let seek_seconds = video_seek_seconds_for(
                ffmpeg,
                source,
                video_seek_seconds,
                video_seek_percent,
                video_timeout_secs,
                cancel,
            );
            extract_video_frame_with_fallback(
                ffmpeg,
                source,
                width,
                seek_seconds,
                video_timeout_secs,
                cancel,
            )?
        })
    })();
    let mut shell_used = false;
    let image = match decoded {
        Ok(image) => image,
        Err(error) => {
            #[cfg(windows)]
            {
                if !video_like
                    && !raw_like
                    && let Some(image) = crate::shell_thumb::load(source, width.max(256))
                {
                    shell_used = true;
                    image
                } else {
                    return Err(error);
                }
            }
            #[cfg(not(windows))]
            {
                let _ = &mut shell_used;
                return Err(error);
            }
        }
    };
    if cancel.is_cancelled() {
        return Err(ThumbError::Cancelled);
    }
    let orientation = if shell_used {
        1
    } else if raw_like {
        crate::raw::orientation(source) as u32
    } else {
        crate::properties::orientation(source)
    };
    let image = apply_orientation(image, orientation);
    // Cap the long edge as well: `fit=short` alone would turn a panorama into
    // an absurdly large intermediate image (e.g. 10240x2048 for 5:1). The
    // 8192 request is reserved for the 360° panorama texture.
    let max_edge = if width > 4096 { 8192.0 } else { 4096.0 };
    let (source_width, source_height) = image.dimensions();
    let base = match fit {
        Fit::Short => width as f64 / source_width.min(source_height).max(1) as f64,
        Fit::Long => width as f64 / source_width.max(source_height).max(1) as f64,
        Fit::Width => width as f64 / source_width.max(1) as f64,
    };
    let scale = base
        .min(1.0)
        .min(max_edge / source_width.max(1) as f64)
        .min(max_edge / source_height.max(1) as f64);
    let target_width = ((source_width as f64 * scale).round() as u32).max(1);
    let target_height = ((source_height as f64 * scale).round() as u32).max(1);
    let thumbnail = image.thumbnail(target_width, target_height);
    // Lightbox previews are compared against 1:1 crops; keep their JPEG
    // quality close to the crop path. Small grid thumbnails stay cheap.
    let quality = if width >= 1024 { 90 } else { 82 };
    let encoded = encode_image_output(&thumbnail, quality)?;

    crate::platform::create_private_dir_all(cache_path.parent().unwrap_or(cache_dir)).map_err(
        |error| ThumbError::failed("io", format!("failed to create cache dir: {error}")),
    )?;
    crate::platform::write_private_file(cache_path, &encoded)
        .map_err(|error| ThumbError::failed("io", format!("failed to write cache: {error}")))?;
    Ok(encoded)
}

fn decode_large_jpeg(
    source: &Path,
    width: u32,
    fit: Fit,
    page: u32,
    max_pixels: u64,
) -> Result<image::DynamicImage, ThumbError> {
    #[cfg(windows)]
    {
        let _ = max_pixels;
        if let Ok(image) = crate::wic::decode_scaled(source, width, fit, page) {
            tracing::debug!(path = %source.display(), width, "WIC JPEG decode");
            return Ok(image);
        }
        return Err(ThumbError::failed("decode", "WIC JPEG decode failed"));
    }
    #[cfg(not(windows))]
    {
        let _ = page;
        crate::jpeg_large::decode_scaled(source, width, fit, max_pixels)
            .map_err(|error| ThumbError::failed("decode", error))
    }
}

fn decode_large_tiff(
    source: &Path,
    width: u32,
    fit: Fit,
    page: u32,
    cancel: &CancellationToken,
) -> Result<image::DynamicImage, ThumbError> {
    #[cfg(windows)]
    match crate::wic::decode_scaled(source, width, fit, page) {
        Ok(image) => {
            tracing::debug!(path = %source.display(), width, "WIC TIFF decode");
            return Ok(image);
        }
        Err(error) => {
            tracing::debug!(path = %source.display(), %error, "WIC TIFF fallback");
        }
    }
    crate::tiff_stream::decode_scaled(source, width, fit, page, Some(cancel))
        .map_err(|error| ThumbError::failed("decode", error))
}

fn encode_image_output(image: &image::DynamicImage, quality: u8) -> Result<Vec<u8>, ThumbError> {
    if image.color().has_alpha() {
        let mut rgba = image.to_rgba8();
        let transparent = rgba.pixels().any(|pixel| pixel[3] < 255);
        if transparent {
            // Transparent pixels often retain the original RGB. Clear it so a
            // preview never leaks the hidden background; the original is
            // untouched.
            for pixel in rgba.pixels_mut() {
                if pixel[3] == 0 {
                    pixel[0] = 0;
                    pixel[1] = 0;
                    pixel[2] = 0;
                }
            }
            let mut encoded = Vec::new();
            image::codecs::png::PngEncoder::new(&mut encoded)
                .write_image(
                    rgba.as_raw(),
                    rgba.width(),
                    rgba.height(),
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|error| {
                    ThumbError::failed("encode", format!("PNG encode failed: {error}"))
                })?;
            return Ok(encoded);
        }
    }
    let rgb = image.to_rgb8();
    let mut encoded = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, quality)
        .encode_image(&rgb)
        .map_err(|error| ThumbError::failed("encode", format!("JPEG encode failed: {error}")))?;
    Ok(encoded)
}

fn encode_crop_output(
    image: &image::DynamicImage,
    quality: u8,
    lossless: bool,
) -> Result<Vec<u8>, ThumbError> {
    if !lossless {
        return encode_image_output(image, quality);
    }
    let mut rgba = image.to_rgba8();
    for pixel in rgba.pixels_mut() {
        if pixel[3] == 0 {
            pixel[0] = 0;
            pixel[1] = 0;
            pixel[2] = 0;
        }
    }
    let mut encoded = Vec::new();
    image::codecs::png::PngEncoder::new(&mut encoded)
        .write_image(
            rgba.as_raw(),
            rgba.width(),
            rgba.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|error| ThumbError::failed("encode", format!("PNG encode failed: {error}")))?;
    Ok(encoded)
}

fn decode_image(source: &Path, max_pixels: u64) -> Result<image::DynamicImage, ThumbError> {
    let reader = image::ImageReader::open(source)
        .map_err(|error| ThumbError::failed("io", format!("failed to open image: {error}")))?
        .with_guessed_format()
        .map_err(|error| {
            ThumbError::failed("decode", format!("failed to detect image format: {error}"))
        })?;
    let (width, height) = reader.into_dimensions().map_err(|error| {
        ThumbError::failed("decode", format!("failed to read image header: {error}"))
    })?;
    if width as u64 * height as u64 > max_pixels {
        return Err(ThumbError::failed(
            "too_large",
            format!("image is {width}x{height} pixels; limit is {max_pixels}"),
        ));
    }

    let mut reader = image::ImageReader::open(source)
        .map_err(|error| ThumbError::failed("io", format!("failed to open image: {error}")))?
        .with_guessed_format()
        .map_err(|error| {
            ThumbError::failed("decode", format!("failed to detect image format: {error}"))
        })?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(65_535);
    limits.max_image_height = Some(65_535);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    reader
        .decode()
        .map_err(|error| ThumbError::failed("decode", format!("image decode failed: {error}")))
}

pub(crate) fn tiff_bit_depth(path: &Path) -> Option<u32> {
    let file = std::fs::File::open(path).ok()?;
    let mut decoder = tiff::decoder::Decoder::new(std::io::BufReader::new(file)).ok()?;
    Some(u32::from(decoder.colortype().ok()?.bit_depth()))
}

pub(crate) fn tiff_page_count(path: &Path) -> Option<u32> {
    let file = std::fs::File::open(path).ok()?;
    let mut decoder = tiff::decoder::Decoder::new(std::io::BufReader::new(file)).ok()?;
    let mut count = 1u32;
    while decoder.more_images() {
        if count >= 10_000 {
            break;
        }
        decoder.next_image().ok()?;
        count += 1;
    }
    Some(count)
}

pub(crate) fn decode_image_full(
    source: &Path,
    max_pixels: u64,
) -> Result<image::DynamicImage, ThumbError> {
    let reader = image::ImageReader::open(source)
        .map_err(|error| ThumbError::failed("io", format!("failed to open image: {error}")))?
        .with_guessed_format()
        .map_err(|error| {
            ThumbError::failed("decode", format!("failed to detect image format: {error}"))
        })?;
    let (width, height) = reader.into_dimensions().map_err(|error| {
        ThumbError::failed("decode", format!("failed to read image header: {error}"))
    })?;
    if u64::from(width) * u64::from(height) > max_pixels {
        return Err(ThumbError::failed(
            "too_large",
            format!("image is {width}x{height} pixels; limit is {max_pixels}"),
        ));
    }
    let mut reader = image::ImageReader::open(source)
        .map_err(|error| ThumbError::failed("io", format!("failed to open image: {error}")))?
        .with_guessed_format()
        .map_err(|error| {
            ThumbError::failed("decode", format!("failed to detect image format: {error}"))
        })?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(65_535);
    limits.max_image_height = Some(65_535);
    limits.max_alloc = Some(
        max_pixels
            .saturating_mul(8)
            .saturating_add(512 * 1024 * 1024),
    );
    reader.limits(limits);
    reader
        .decode()
        .map_err(|error| ThumbError::failed("decode", format!("image decode failed: {error}")))
}

pub(crate) fn decode_tiff_page(
    source: &Path,
    page: u32,
    max_pixels: u64,
    icc: Option<&[u8]>,
) -> Result<image::DynamicImage, ThumbError> {
    let file = std::fs::File::open(source)
        .map_err(|error| ThumbError::failed("io", format!("failed to open TIFF: {error}")))?;
    let mut limits = tiff::decoder::Limits::default();
    limits.decoding_buffer_size = max_pixels
        .saturating_mul(8)
        .saturating_add(512 * 1024 * 1024)
        .min(usize::MAX as u64) as usize;
    limits.intermediate_buffer_size = 512 * 1024 * 1024;
    limits.ifd_value_size = 16 * 1024 * 1024;
    let mut decoder = tiff::decoder::Decoder::new(std::io::BufReader::new(file))
        .map_err(|error| ThumbError::failed("decode", format!("invalid TIFF: {error}")))?
        .with_limits(limits);
    for _ in 0..page {
        if !decoder.more_images() {
            return Err(ThumbError::failed("page", "TIFF page is out of range"));
        }
        decoder.next_image().map_err(|error| {
            ThumbError::failed("page", format!("failed to advance TIFF: {error}"))
        })?;
    }
    let (width, height) = decoder.dimensions().map_err(|error| {
        ThumbError::failed("decode", format!("TIFF dimensions failed: {error}"))
    })?;
    if u64::from(width) * u64::from(height) > max_pixels {
        return Err(ThumbError::failed(
            "too_large",
            format!("TIFF page is {width}x{height}; limit is {max_pixels}"),
        ));
    }
    let color = decoder.colortype().map_err(|error| {
        ThumbError::failed("decode", format!("TIFF color type failed: {error}"))
    })?;
    let data = decoder
        .read_image()
        .map_err(|error| ThumbError::failed("decode", format!("TIFF decode failed: {error}")))?;
    let image = match (color, data) {
        (tiff::ColorType::RGB(8), tiff::decoder::DecodingResult::U8(bytes)) => {
            let bytes = icc
                .and_then(|profile| crate::color::rgb_to_srgb(&bytes, profile))
                .unwrap_or(bytes);
            image::RgbImage::from_raw(width, height, bytes).map(image::DynamicImage::ImageRgb8)
        }
        (tiff::ColorType::RGBA(8), tiff::decoder::DecodingResult::U8(bytes)) => {
            image::RgbaImage::from_raw(width, height, bytes).map(image::DynamicImage::ImageRgba8)
        }
        (tiff::ColorType::Gray(8), tiff::decoder::DecodingResult::U8(bytes)) => {
            image::GrayImage::from_raw(width, height, bytes).map(image::DynamicImage::ImageLuma8)
        }
        (tiff::ColorType::RGB(16), tiff::decoder::DecodingResult::U16(values)) => {
            let bytes: Vec<u8> = values.iter().map(|value| (value >> 8) as u8).collect();
            image::RgbImage::from_raw(width, height, bytes).map(image::DynamicImage::ImageRgb8)
        }
        (tiff::ColorType::RGBA(16), tiff::decoder::DecodingResult::U16(values)) => {
            let bytes: Vec<u8> = values.iter().map(|value| (value >> 8) as u8).collect();
            image::RgbaImage::from_raw(width, height, bytes).map(image::DynamicImage::ImageRgba8)
        }
        (tiff::ColorType::Gray(16), tiff::decoder::DecodingResult::U16(values)) => {
            let bytes: Vec<u8> = values.iter().map(|value| (value >> 8) as u8).collect();
            image::GrayImage::from_raw(width, height, bytes).map(image::DynamicImage::ImageLuma8)
        }
        (tiff::ColorType::CMYK(8), tiff::decoder::DecodingResult::U8(bytes)) => {
            let mut cmyk = Vec::with_capacity((width * height) as usize * 4);
            for pixel in bytes.as_chunks::<4>().0 {
                cmyk.extend_from_slice(pixel);
            }
            let rgb = crate::color::cmyk_to_rgb_owned(cmyk, icc);
            image::RgbImage::from_raw(width, height, rgb).map(image::DynamicImage::ImageRgb8)
        }
        (tiff::ColorType::CMYKA(8), tiff::decoder::DecodingResult::U8(bytes)) => {
            let mut cmyk = Vec::with_capacity((width * height) as usize * 4);
            let mut alpha = Vec::with_capacity((width * height) as usize);
            for pixel in bytes.as_chunks::<5>().0 {
                cmyk.extend_from_slice(&pixel[..4]);
                alpha.push(pixel[4]);
            }
            let rgb = crate::color::cmyk_to_rgb_owned(cmyk, icc);
            let mut rgba = Vec::with_capacity((width * height) as usize * 4);
            for (pixel, alpha) in rgb.as_chunks::<3>().0.iter().zip(alpha) {
                rgba.extend_from_slice(pixel);
                rgba.push(alpha);
            }
            image::RgbaImage::from_raw(width, height, rgba).map(image::DynamicImage::ImageRgba8)
        }
        _ => None,
    };
    image.ok_or_else(|| ThumbError::failed("decode", "TIFF pixel format is not supported"))
}

/// Decode JPEG with `jpeg-decoder` so large images can use DCT scaling instead
/// of allocating the full-resolution bitmap first.
fn decode_jpeg(
    source: &Path,
    width: u32,
    fit: Fit,
    jpeg_max_pixels: u64,
) -> Result<image::DynamicImage, ThumbError> {
    #[cfg(windows)]
    {
        let _ = jpeg_max_pixels;
        return crate::wic::decode_scaled(source, width, fit, 0)
            .map_err(|error| ThumbError::failed("decode", error));
    }
    #[cfg(not(windows))]
    {
        crate::jpeg_large::decode_scaled(source, width, fit, jpeg_max_pixels)
            .map_err(|error| ThumbError::failed("decode", error))
    }
}

struct PreviewCrop {
    page: u32,
    width: u32,
    height: u32,
    rect: crate::tiles::CropRect,
    out_w: u32,
    out_h: u32,
}

/// True when the cached 2048px preview has at least the requested output
/// resolution for this crop region, so compositing hundreds of tiles is
/// unnecessary (typical for low-zoom views of 100+ MP images).
fn preview_crop_sufficient(
    preview_edge: u32,
    width: u32,
    height: u32,
    w: u32,
    h: u32,
    out_w: u32,
    out_h: u32,
) -> bool {
    let long = width.max(height).max(1);
    let preview_long = u64::from(preview_edge.min(long));
    let scaled_w = ((u64::from(w) * preview_long).div_ceil(u64::from(long))).max(1);
    let scaled_h = ((u64::from(h) * preview_long).div_ceil(u64::from(long))).max(1);
    scaled_w >= u64::from(out_w.max(1)) && scaled_h >= u64::from(out_h.max(1))
}

async fn crop_from_preview(
    cache_dir: &Path,
    preview_edge: u32,
    source: &Path,
    crop: PreviewCrop,
) -> Result<Option<image::DynamicImage>, AppError> {
    let PreviewCrop {
        page,
        width,
        height,
        rect: crate::tiles::CropRect { x, y, w, h },
        out_w,
        out_h,
    } = crop;
    let (_, preview_path, _) = thumb_paths(
        cache_dir,
        source,
        preview_edge,
        Fit::Long,
        preview_edge,
        page,
    )?;
    let Ok(bytes) = tokio::fs::read(&preview_path).await else {
        return Ok(None);
    };
    let Some(preview) = tokio::task::spawn_blocking(move || image::load_from_memory(&bytes).ok())
        .await
        .ok()
        .flatten()
    else {
        return Ok(None);
    };
    let preview_width = preview.width().max(1);
    let preview_height = preview.height().max(1);
    let sx = f64::from(preview_width) / f64::from(width.max(1));
    let sy = f64::from(preview_height) / f64::from(height.max(1));
    let cx = (f64::from(x) * sx)
        .floor()
        .clamp(0.0, f64::from(preview_width.saturating_sub(1))) as u32;
    let cy = (f64::from(y) * sy)
        .floor()
        .clamp(0.0, f64::from(preview_height.saturating_sub(1))) as u32;
    let cw = (f64::from(w) * sx).ceil().max(1.0) as u32;
    let ch = (f64::from(h) * sy).ceil().max(1.0) as u32;
    let cw = cw.min(preview_width.saturating_sub(cx)).max(1);
    let ch = ch.min(preview_height.saturating_sub(cy)).max(1);
    let crop = preview.crop_imm(cx, cy, cw, ch);
    Ok(Some(crop.resize_exact(
        out_w,
        out_h,
        image::imageops::FilterType::Lanczos3,
    )))
}

fn decode_jpeg_bytes(
    bytes: &[u8],
    width: u32,
    fit: Fit,
    jpeg_max_pixels: u64,
) -> Result<image::DynamicImage, ThumbError> {
    #[cfg(windows)]
    {
        let _ = jpeg_max_pixels;
        return crate::wic::decode_bytes(bytes, width, fit, 0)
            .map_err(|error| ThumbError::failed("decode", error));
    }
    #[cfg(not(windows))]
    {
        crate::jpeg_large::decode_bytes(bytes, width, fit, jpeg_max_pixels)
            .map_err(|error| ThumbError::failed("decode", error))
    }
}

/// Reads only the image header. Used by grid-thumbnail gating and the
/// pre-open preview check; never decodes pixel data.
pub(crate) fn inspect_image(path: &Path) -> Option<ImageHeader> {
    crate::imageops::image_header_from_source(path)
}

/// Drops cached failure records so a raised pixel/byte limit takes effect
/// immediately instead of being blocked by an old `too_large` record.
pub(crate) async fn clear_failure_records(cache_dir: &Path) {
    let root = cache_dir.to_path_buf();
    let _ = tokio::task::spawn_blocking(move || {
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                match entry.file_type() {
                    Ok(file_type) if file_type.is_dir() => stack.push(path),
                    Ok(file_type)
                        if file_type.is_file()
                            && path.extension().and_then(|value| value.to_str())
                                == Some("fail") =>
                    {
                        let _ = std::fs::remove_file(path);
                    }
                    _ => {}
                }
            }
        }
    })
    .await;
}

fn settings_edge(state: &AppState) -> u32 {
    state
        .settings()
        .settings
        .thumbnails
        .preview_edge
        .clamp(512, 4096)
}

#[derive(Debug, Deserialize)]
pub struct ImageInfoQuery {
    root: i64,
    path: String,
}

/// Header-only preview feasibility check. The lightbox calls this before it
/// opens so an over-limit image never reaches the browser decoder.
pub async fn image_info(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ImageInfoQuery>,
) -> Result<axum::Json<serde_json::Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    let root = state
        .db
        .find_root(query.root, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    if root.is_remote() {
        let (client, mount) =
            crate::federation::mounts::client_for_root(&state, current.user.id, root.id).await?;
        let stat = client
            .stat(mount.grant_id, &query.path)
            .await
            .map_err(|error| error.into_app())?;
        let size = stat
            .get("size")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let settings = state.settings();
        let previewable = stat.get("is_dir").and_then(serde_json::Value::as_bool) != Some(true)
            && size <= settings.settings.thumbnails.max_source_bytes;
        return Ok(axum::Json(json!({
            "width": null,
            "height": null,
            "display_width": null,
            "display_height": null,
            "pixels": null,
            "limit": null,
            "previewable": previewable,
            "reason": if previewable { serde_json::Value::Null } else { json!("max_source") },
        })));
    }
    let resolved = authz::resolve(&state, current.user.id, root.id, &query.path, false).await?;
    let metadata = tokio::fs::metadata(&resolved.absolute)
        .await
        .map_err(fsops::io_error)?;
    if !metadata.is_file() {
        return Err(AppError::NotFound);
    }
    let settings = state.settings();
    let source = resolved.absolute.clone();
    if crate::raw::is_raw(&source) {
        let preview_source = source.clone();
        let dimensions =
            tokio::task::spawn_blocking(move || crate::raw::preview_dimensions(&preview_source))
                .await
                .map_err(|err| {
                    AppError::internal(anyhow::anyhow!("RAW preview task failed: {err}"))
                })?;
        let Some((width, height)) = dimensions else {
            return Ok(axum::Json(json!({
                "width": null,
                "height": null,
                "display_width": null,
                "display_height": null,
                "pixels": null,
                "limit": null,
                "previewable": false,
                "reason": "raw_preview",
            })));
        };
        let pixels = u64::from(width) * u64::from(height);
        let limit = settings.settings.thumbnails.max_pixels;
        let previewable = pixels <= limit;
        return Ok(axum::Json(json!({
            "width": width,
            "height": height,
            "display_width": width,
            "display_height": height,
            "pixels": pixels,
            "limit": limit,
            "previewable": previewable,
            "reason": if previewable { serde_json::Value::Null } else { json!("too_large") },
        })));
    }
    if is_avif_extension(&source) {
        let probe = source.clone();
        let dimensions =
            tokio::task::spawn_blocking(move || crate::properties::avif_dimensions(&probe))
                .await
                .map_err(|err| {
                    AppError::internal(anyhow::anyhow!("AVIF header task failed: {err}"))
                })?;
        let limit = settings.settings.thumbnails.max_pixels;
        let pixels = dimensions.map(|(width, height)| u64::from(width) * u64::from(height));
        let previewable = pixels.is_none_or(|pixels| pixels <= limit);
        return Ok(axum::Json(json!({
            "width": dimensions.map(|(width, _)| width),
            "height": dimensions.map(|(_, height)| height),
            "display_width": dimensions.map(|(width, _)| width),
            "display_height": dimensions.map(|(_, height)| height),
            "pixels": pixels,
            "limit": limit,
            "previewable": previewable,
            "reason": if previewable { serde_json::Value::Null } else { json!("too_large") },
        })));
    }
    let pages = if matches!(
        source
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "tif" | "tiff"
    ) {
        let page_source = source.clone();
        tokio::task::spawn_blocking(move || tiff_page_count(&page_source))
            .await
            .map_err(|err| AppError::internal(anyhow::anyhow!("TIFF page task failed: {err}")))?
    } else {
        None
    };
    let tiff_stream = if matches!(
        source
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "tif" | "tiff"
    ) {
        let probe = source.clone();
        tokio::task::spawn_blocking(move || crate::tiff_stream::probe(&probe).is_some())
            .await
            .map_err(|err| AppError::internal(anyhow::anyhow!("TIFF probe task failed: {err}")))?
    } else {
        false
    };
    let header_source = source.clone();
    let header = tokio::task::spawn_blocking(move || inspect_image(&header_source))
        .await
        .map_err(|err| AppError::internal(anyhow::anyhow!("image header task failed: {err}")))?;
    let Some(header) = header else {
        return Ok(axum::Json(json!({
            "width": null,
            "height": null,
            "display_width": null,
            "display_height": null,
            "pixels": null,
            "limit": null,
            "previewable": false,
            "reason": "unsupported",
        })));
    };
    let orientation_source = source.clone();
    let orientation =
        tokio::task::spawn_blocking(move || crate::properties::orientation(&orientation_source))
            .await
            .unwrap_or(1);
    let (display_width, display_height) = if orientation >= 5 {
        (header.height, header.width)
    } else {
        (header.width, header.height)
    };
    let pixels = header.width as u64 * header.height as u64;
    let limit = if header.jpeg {
        settings.settings.thumbnails.jpeg_max_pixels
    } else {
        settings.settings.thumbnails.max_pixels
    };
    let (previewable, reason) = if metadata.len() > settings.settings.thumbnails.max_source_bytes {
        (false, Some("max_source"))
    } else if header.jpeg || tiff_stream {
        if header.jpeg && pixels > limit {
            (false, Some("too_large"))
        } else {
            (true, None)
        }
    } else if pixels > limit {
        (false, Some("too_large"))
    } else {
        (true, None)
    };
    Ok(axum::Json(json!({
        "width": header.width,
        "height": header.height,
        "display_width": display_width,
        "display_height": display_height,
        "pixels": pixels,
        "limit": limit,
        "previewable": previewable,
        "reason": reason,
        "pages": pages,
    })))
}

pub async fn status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ThumbQuery>,
) -> Result<axum::Json<serde_json::Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    let root = state
        .db
        .find_root(query.root, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    let settings = state.settings();
    if !settings.settings.thumbnails.enabled {
        return Err(AppError::NotFound);
    }
    let resolved = authz::resolve(&state, current.user.id, root.id, &query.path, false).await?;
    let fit = Fit::from_query(query.fit.as_deref());
    let edge = query
        .edge
        .unwrap_or_else(|| query.w.unwrap_or(256))
        .clamp(16, settings_edge(&state));
    let cache_dir = settings.settings.cache_dir.join("thumbs");
    let (_key, cache_path, failure_path) =
        thumb_paths(&cache_dir, &resolved.absolute, edge, fit, edge, 0)?;
    if tokio::fs::metadata(&cache_path).await.is_ok() {
        return Ok(axum::Json(json!({ "state": "ready" })));
    }
    if let Ok(bytes) = tokio::fs::read(&failure_path).await {
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        if failure_record_is_stale(&value) {
            let _ = tokio::fs::remove_file(&failure_path).await;
        } else {
            return Ok(axum::Json(json!({
                "state": "failed",
                "reason": value.get("reason").and_then(serde_json::Value::as_str),
                "message": value.get("message").and_then(serde_json::Value::as_str),
            })));
        }
    }
    Ok(axum::Json(json!({ "state": "missing" })))
}

#[derive(Debug, Deserialize)]
pub struct ThumbRetryRequest {
    root: i64,
    path: String,
    w: Option<u32>,
    edge: Option<u32>,
    fit: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ThumbCancelRequest {
    root: i64,
    path: String,
    scope: String,
}

/// Drops queued list-thumbnail jobs when the browser leaves a directory, or
/// cancels the running preview job when the lightbox closes. Copy/move/upload
/// and index jobs are never touched here.
pub async fn cancel_scope(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::Json(request): axum::Json<ThumbCancelRequest>,
) -> Result<axum::Json<serde_json::Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    let root = state
        .db
        .find_root(request.root, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    let path = request
        .path
        .replace('\\', "/")
        .trim_matches('/')
        .to_string();
    if path.len() > 4096 || path.contains('\0') {
        return Err(AppError::invalid_path("invalid thumbnail scope"));
    }
    let scope = match request.scope.as_str() {
        "dir" => format!("dir:{}:{path}", root.id),
        "file" if !path.is_empty() => format!("file:{}:{path}", root.id),
        "file" => return Err(AppError::invalid_path("thumbnail file path is empty")),
        _ => return Err(AppError::bad_request("scope must be dir or file")),
    };
    let include_running = request.scope == "file";
    let cancelled = state.jobs.cancel_thumbnail_scope(&scope, include_running);
    Ok(axum::Json(json!({ "cancelled": cancelled })))
}

pub async fn retry(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::Json(request): axum::Json<ThumbRetryRequest>,
) -> Result<axum::Json<serde_json::Value>, AppError> {
    let current = auth::current_user(&state, &headers).await?;
    auth::require_csrf(&current, &headers)?;
    let settings = state.settings();
    if !settings.settings.thumbnails.enabled {
        return Err(AppError::NotFound);
    }
    let root = state
        .db
        .find_root(request.root, current.user.id)
        .await
        .map_err(AppError::internal)?
        .ok_or(AppError::NotFound)?;
    let resolved = authz::resolve(&state, current.user.id, root.id, &request.path, false).await?;
    let fit = Fit::from_query(request.fit.as_deref());
    let edge = request
        .edge
        .unwrap_or_else(|| request.w.unwrap_or(320))
        .clamp(16, 2048);
    let cache_dir = settings.settings.cache_dir.join("thumbs");
    let mut cleared = 0_usize;
    let mut widths = vec![edge];
    if edge != 2048 {
        widths.push(2048);
    }
    for width in widths {
        let (_key, cache_path, failure_path) =
            thumb_paths(&cache_dir, &resolved.absolute, width, fit, width, 0)?;
        if tokio::fs::remove_file(&cache_path).await.is_ok() {
            cleared += 1;
        }
        if tokio::fs::remove_file(&failure_path).await.is_ok() {
            cleared += 1;
        }
    }
    audit(
        &state,
        current.user.id,
        "thumb_retry",
        &resolved.relative,
        &headers,
    )
    .await;
    Ok(axum::Json(json!({ "cleared": cleared })))
}

async fn audit(state: &Arc<AppState>, user_id: i64, action: &str, path: &str, headers: &HeaderMap) {
    state
        .enqueue_audit(crate::db::AuditRecord {
            user_id: Some(user_id),
            action: action.to_owned(),
            path: Some(path.to_owned()),
            detail: None,
            ip: auth::client_ip(headers),
        })
        .await;
}

fn io_error(error: std::io::Error) -> AppError {
    AppError::internal(anyhow::Error::from(error))
}

#[cfg(test)]
mod image_header_tests {
    use super::inspect_image;

    #[test]
    fn reads_png_dimensions_when_extension_says_jpeg() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.jpg");
        image::RgbImage::from_pixel(8, 6, image::Rgb([10, 20, 30]))
            .save_with_format(&path, image::ImageFormat::Png)
            .unwrap();

        let header = inspect_image(&path).expect("header");
        assert_eq!((header.width, header.height), (8, 6));
        assert!(!header.jpeg);
    }

    #[test]
    fn preview_crop_sufficiency_uses_output_resolution() {
        use super::preview_crop_sufficient;
        // Whole 295 MP image at scale 0.05: preview 2048 is plenty.
        assert!(preview_crop_sufficient(
            2048, 14173, 20812, 14173, 20812, 709, 1041
        ));
        // 2x zoom region needs more pixels than the preview provides.
        assert!(!preview_crop_sufficient(
            2048, 14173, 20812, 7000, 10000, 1050, 1500
        ));
        // Small crop region with modest output is covered by the preview again.
        assert!(preview_crop_sufficient(
            2048, 14173, 20812, 2000, 3000, 150, 220
        ));
    }

    #[test]
    fn transparent_preview_keeps_alpha_and_clears_hidden_rgb() {
        use super::encode_image_output;
        let image = image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 0, 0, 255, 0, 255])
            .expect("rgba image");
        let encoded = encode_image_output(&image::DynamicImage::ImageRgba8(image), 82)
            .expect("encode preview");
        assert!(encoded.starts_with(b"\x89PNG"));
        let decoded = image::load_from_memory(&encoded)
            .expect("decode png")
            .to_rgba8();
        let transparent = decoded.get_pixel(0, 0);
        assert_eq!(transparent.0[3], 0);
        assert_eq!(&transparent.0[..3], &[0, 0, 0]);
        assert_eq!(decoded.get_pixel(1, 0).0, [0, 255, 0, 255]);
    }

    #[test]
    fn rejects_stale_small_thumbnail_for_large_preview() {
        use super::{ImageHeader, cached_thumbnail_matches};
        let encode = |width: u32, height: u32| {
            let image = image::RgbImage::from_pixel(width, height, image::Rgb([12, 34, 56]));
            let mut bytes = Vec::new();
            image::codecs::jpeg::JpegEncoder::new(&mut bytes)
                .encode_image(&image)
                .unwrap();
            bytes
        };
        let header = ImageHeader {
            width: 10_782,
            height: 5_275,
            jpeg: true,
            progressive: true,
            components: 3,
        };
        assert!(!cached_thumbnail_matches(
            &encode(159, 78),
            2048,
            Some(header)
        ));
        assert!(cached_thumbnail_matches(
            &encode(2048, 1002),
            2048,
            Some(header)
        ));
        assert!(cached_thumbnail_matches(
            &encode(159, 78),
            160,
            Some(header)
        ));
    }

    #[test]
    fn opaque_preview_stays_jpeg() {
        use super::encode_image_output;
        let image = image::RgbImage::from_raw(2, 1, vec![1, 2, 3, 4, 5, 6]).expect("rgb image");
        let encoded = encode_image_output(&image::DynamicImage::ImageRgb8(image), 82)
            .expect("encode preview");
        assert!(encoded.starts_with(b"\xFF\xD8"));
    }
}

#[cfg(test)]
mod duration_tests {
    use super::video::parse_duration;

    #[test]
    fn parses_ffmpeg_duration() {
        let stderr =
            "Input #0, mov,mp4,m4a:\n  Duration: 01:23:45.67, start: 0.000000, bitrate: 123 kb/s\n";
        assert!((parse_duration(stderr).unwrap() - 5025.67).abs() < 0.001);
    }

    #[test]
    fn rejects_unknown_duration() {
        assert!(parse_duration("Duration: N/A, start: 0.0").is_none());
        assert!(parse_duration("no duration here").is_none());
    }
}
