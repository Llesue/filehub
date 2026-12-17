//! FFmpeg probing and frame extraction for video thumbnails.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use super::ThumbError;

pub(super) fn video_seek_seconds_for(
    ffmpeg: &Path,
    source: &Path,
    fallback_seconds: u64,
    percent: u32,
    timeout_secs: u64,
    cancel: &CancellationToken,
) -> f64 {
    if percent == 0 {
        return fallback_seconds as f64;
    }
    let Some(duration) = probe_duration(ffmpeg, source, timeout_secs.min(5), cancel) else {
        return fallback_seconds as f64;
    };
    let seek = duration * f64::from(percent) / 100.0;
    if seek.is_finite() && seek > 0.0 {
        seek
    } else {
        fallback_seconds as f64
    }
}

fn probe_duration(
    ffmpeg: &Path,
    source: &Path,
    timeout_secs: u64,
    cancel: &CancellationToken,
) -> Option<f64> {
    let mut child = Command::new(ffmpeg)
        .args(["-hide_banner", "-nostdin", "-i"])
        .arg(source)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let stderr = child.stderr.take()?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.take(1024 * 1024).read_to_end(&mut bytes);
        bytes
    });
    let deadline = Instant::now() + Duration::from_secs(timeout_secs.max(1));
    loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return None;
        }
        match child.try_wait() {
            Ok(Some(_)) => {
                let bytes = reader.join().ok()?;
                return parse_duration(&String::from_utf8_lossy(&bytes));
            }
            Ok(None) => {}
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub(super) fn parse_duration(text: &str) -> Option<f64> {
    let rest = text.split("Duration: ").nth(1)?;
    let stamp = rest.split(',').next()?.trim();
    if stamp == "N/A" {
        return None;
    }
    let mut parts = stamp.split(':');
    let hours: f64 = parts.next()?.parse().ok()?;
    let minutes: f64 = parts.next()?.parse().ok()?;
    let seconds: f64 = parts.next()?.parse().ok()?;
    Some(hours * 3600.0 + minutes * 60.0 + seconds)
}

pub(super) fn extract_video_frame_with_fallback(
    ffmpeg: &Path,
    source: &Path,
    width: u32,
    seek_seconds: f64,
    timeout_secs: u64,
    cancel: &CancellationToken,
) -> Result<image::DynamicImage, ThumbError> {
    match extract_video_frame(ffmpeg, source, width, seek_seconds, timeout_secs, cancel) {
        Err(ThumbError::Failed {
            reason: "ffmpeg", ..
        }) if seek_seconds > 0.0 => {
            extract_video_frame(ffmpeg, source, width, 0.0, timeout_secs, cancel)
        }
        other => other,
    }
}

pub(super) fn extract_video_frame(
    ffmpeg: &Path,
    source: &Path,
    width: u32,
    seek_seconds: f64,
    timeout_secs: u64,
    cancel: &CancellationToken,
) -> Result<image::DynamicImage, ThumbError> {
    let filter = format!(
        "scale=w='min(iw,{width})':h='min(ih,{width})':force_original_aspect_ratio=decrease"
    );
    extract_frame(
        ffmpeg,
        source,
        width,
        &filter,
        seek_seconds,
        true,
        timeout_secs,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
fn extract_frame(
    ffmpeg: &Path,
    source: &Path,
    width: u32,
    filter: &str,
    seek_seconds: f64,
    autorotate: bool,
    timeout_secs: u64,
    cancel: &CancellationToken,
) -> Result<image::DynamicImage, ThumbError> {
    let mut command = Command::new(ffmpeg);
    command.args(["-nostdin", "-loglevel", "error", "-max_pixels", "500000000"]);
    if !autorotate {
        command.arg("-noautorotate");
    }
    if seek_seconds > 0.0 {
        command.args(["-ss", &format!("{seek_seconds:.3}")]);
    }
    command.arg("-i").arg(source).args([
        "-frames:v",
        "1",
        "-an",
        "-vf",
        filter,
        "-f",
        "image2pipe",
        "-vcodec",
        "mjpeg",
        "pipe:1",
    ]);
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            ThumbError::failed("ffmpeg", format!("failed to start ffmpeg: {error}"))
        })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ThumbError::failed("ffmpeg", "ffmpeg stdout is unavailable"))?;
    let mut stderr = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.take(64 * 1024 * 1024).read_to_end(&mut bytes);
        bytes
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(stderr) = stderr.as_mut() {
            let _ = stderr.take(1024 * 1024).read_to_end(&mut bytes);
        }
        bytes
    });
    let deadline = Instant::now() + Duration::from_secs(timeout_secs.max(1));
    loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            let _ = stderr_reader.join();
            return Err(ThumbError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let bytes = reader.join().unwrap_or_default();
                let stderr = stderr_reader.join().unwrap_or_default();
                if !status.success() || bytes.is_empty() {
                    tracing::warn!(
                        status = %status,
                        stderr = %String::from_utf8_lossy(&stderr[..stderr.len().min(2000)]).trim(),
                        "ffmpeg frame extraction failed"
                    );
                    return Err(ThumbError::failed(
                        "ffmpeg",
                        format!("ffmpeg exited with {status}"),
                    ));
                }
                let mut limits = image::Limits::default();
                limits.max_image_width = Some(width);
                limits.max_image_height = Some(width);
                limits.max_alloc = Some(256 * 1024 * 1024);
                let reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
                    .with_guessed_format()
                    .map_err(|error| {
                        ThumbError::failed("decode", format!("invalid frame: {error}"))
                    })?;
                let mut reader = reader;
                reader.limits(limits);
                return reader.decode().map_err(|error| {
                    ThumbError::failed(
                        "decode",
                        format!("ffmpeg produced an invalid frame: {error}"),
                    )
                });
            }
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                let _ = stderr_reader.join();
                return Err(ThumbError::failed(
                    "ffmpeg",
                    format!("failed to poll ffmpeg: {error}"),
                ));
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            let _ = stderr_reader.join();
            return Err(ThumbError::failed(
                "ffmpeg_timeout",
                format!("ffmpeg exceeded {timeout_secs}s"),
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn detect_ffmpeg() -> Option<PathBuf> {
    let output = Command::new("ffmpeg").arg("-version").output().ok()?;
    output.status.success().then(|| PathBuf::from("ffmpeg"))
}
