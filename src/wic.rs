#![allow(unsafe_code)]

//! Windows Imaging Component (WIC) fast path for large JPEG/TIFF pages.
//!
//! WIC exposes DCT-scaled decoding and region `CopyPixels`, which is exactly
//! what the lightbox needs for 100% crops. Everything here is called from
//! blocking worker threads; COM objects never cross threads.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use image::{DynamicImage, RgbImage, RgbaImage};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat32bppCMYK,
    GUID_WICPixelFormat32bppPBGRA, IWICBitmapDecoder, IWICBitmapFrameDecode, IWICBitmapFrameEncode,
    IWICBitmapSourceTransform, IWICImagingFactory, IWICStream, WICBitmapEncoderNoCache,
    WICBitmapTransformRotate0, WICDecodeMetadataCacheOnDemand, WICRect,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, IStream,
};
use windows::core::{Interface, PCWSTR};

use crate::imageops::{Fit, apply_orientation, source_crop};

struct FullCacheEntry {
    key: String,
    image: Arc<DynamicImage>,
}

// A single decoded full-resolution image. WIC's region CopyPixels fails on
// some huge JPEG/TIFF codecs; without this cache every lightbox crop would
// decode the whole image again (10-17s on a 235MP CMYK JPEG). The cache is a
// bounded, last-used single slot; it is only populated on that slow fallback.
static FULL_CACHE: Mutex<Option<FullCacheEntry>> = Mutex::new(None);

const MAX_FULL_CACHE_BYTES: u64 = 1_500_000_000;

fn full_cache_key(path: &Path, page: u32, orientation: u32) -> String {
    let metadata = std::fs::metadata(path).ok();
    let len = metadata.as_ref().map(|value| value.len()).unwrap_or(0);
    let modified = metadata
        .and_then(|value| value.modified().ok())
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    format!(
        "{}:{len}:{modified}:{page}:{orientation}",
        path.to_string_lossy()
    )
}

fn cached_full(key: &str) -> Option<Arc<DynamicImage>> {
    FULL_CACHE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .filter(|entry| entry.key == key)
        .map(|entry| Arc::clone(&entry.image))
}

fn store_full(key: String, image: Arc<DynamicImage>) {
    let bytes = u64::from(image.width())
        .saturating_mul(u64::from(image.height()))
        .saturating_mul(4);
    if bytes > MAX_FULL_CACHE_BYTES {
        return;
    }
    *FULL_CACHE.lock().unwrap_or_else(|error| error.into_inner()) =
        Some(FullCacheEntry { key, image });
}

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

struct Opened {
    _factory: IWICImagingFactory,
    _decoder: IWICBitmapDecoder,
    _stream: Option<IStream>,
    frame: IWICBitmapFrameDecode,
    _com: ComGuard,
}

fn open(path: &Path, page: u32) -> Result<Opened, String> {
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let com = ComGuard(hr.is_ok());
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| format!("WIC factory: {error}"))?;
    let wide: Vec<u16> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let decoder = unsafe {
        factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .map_err(|error| format!("WIC open: {error}"))?
    };
    open_decoder(factory, decoder, None, page, com)
}

fn open_bytes(bytes: &[u8], page: u32) -> Result<Opened, String> {
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let com = ComGuard(hr.is_ok());
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| format!("WIC factory: {error}"))?;
    let stream: IWICStream =
        unsafe { factory.CreateStream() }.map_err(|error| format!("WIC stream: {error}"))?;
    unsafe { stream.InitializeFromMemory(bytes) }
        .map_err(|error| format!("WIC stream init: {error}"))?;
    let input: IStream = stream
        .cast()
        .map_err(|error| format!("WIC IStream: {error}"))?;
    let decoder = unsafe {
        factory.CreateDecoderFromStream(&input, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
    }
    .map_err(|error| format!("WIC open bytes: {error}"))?;
    open_decoder(factory, decoder, Some(input), page, com)
}

fn open_decoder(
    factory: IWICImagingFactory,
    decoder: IWICBitmapDecoder,
    stream: Option<IStream>,
    page: u32,
    com: ComGuard,
) -> Result<Opened, String> {
    let count = unsafe { decoder.GetFrameCount() }.unwrap_or(1).max(1);
    let page = page.min(count - 1);
    let frame = unsafe { decoder.GetFrame(page) }.map_err(|error| format!("WIC frame: {error}"))?;
    Ok(Opened {
        _factory: factory,
        _decoder: decoder,
        _stream: stream,
        frame,
        _com: com,
    })
}

fn dimensions(frame: &IWICBitmapFrameDecode) -> Result<(u32, u32), String> {
    let mut width = 0u32;
    let mut height = 0u32;
    unsafe { frame.GetSize(&mut width, &mut height) }
        .map_err(|error| format!("WIC size: {error}"))?;
    if width == 0 || height == 0 {
        return Err("WIC image has zero dimensions".to_owned());
    }
    Ok((width, height))
}

fn is_cmyk(frame: &IWICBitmapFrameDecode) -> bool {
    unsafe { frame.GetPixelFormat() }
        .map(|format| format == GUID_WICPixelFormat32bppCMYK)
        .unwrap_or(false)
}

fn icc_profile(path: &Path, cmyk: bool) -> Option<Vec<u8>> {
    if !cmyk {
        return None;
    }
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(extension.as_str(), "tif" | "tiff") {
        crate::raw::tiff_icc(path)
    } else {
        let mut prefix = vec![0u8; 2 * 1024 * 1024];
        let mut file = std::fs::File::open(path).ok()?;
        let count = std::io::Read::read(&mut file, &mut prefix).ok()?;
        prefix.truncate(count);
        crate::color::jpeg_icc(&prefix)
    }
}

/// Decode at approximately `target` long/short/width edge. The image is
/// returned in source orientation; the caller applies EXIF orientation.
pub(crate) fn decode_scaled(
    path: &Path,
    target: u32,
    fit: Fit,
    page: u32,
) -> Result<DynamicImage, String> {
    let opened = open(path, page)?;
    let cmyk = is_cmyk(&opened.frame);
    let icc = icc_profile(path, cmyk);
    decode_opened(opened, target, fit, icc)
}

pub(crate) fn decode_bytes(
    bytes: &[u8],
    target: u32,
    fit: Fit,
    page: u32,
) -> Result<DynamicImage, String> {
    let opened = open_bytes(bytes, page)?;
    let icc = crate::color::jpeg_icc(bytes);
    decode_opened(opened, target, fit, icc)
}

fn decode_opened(
    opened: Opened,
    target: u32,
    fit: Fit,
    icc: Option<Vec<u8>>,
) -> Result<DynamicImage, String> {
    let (source_width, source_height) = dimensions(&opened.frame)?;
    let basis = match fit {
        Fit::Width => source_width,
        Fit::Short => source_width.min(source_height),
        Fit::Long => source_width.max(source_height),
    };
    let scale = (f64::from(target.max(1)) / f64::from(basis.max(1))).min(1.0);
    let mut width = ((f64::from(source_width) * scale).round() as u32).max(1);
    let mut height = ((f64::from(source_height) * scale).round() as u32).max(1);
    let cmyk = is_cmyk(&opened.frame);
    let format = if cmyk {
        GUID_WICPixelFormat32bppCMYK
    } else {
        GUID_WICPixelFormat32bppPBGRA
    };
    let transform: IWICBitmapSourceTransform = opened
        .frame
        .cast()
        .map_err(|error| format!("WIC transform: {error}"))?;
    unsafe { transform.GetClosestSize(&mut width, &mut height) }
        .map_err(|error| format!("WIC closest size: {error}"))?;
    if width == 0 || height == 0 {
        return Err("WIC returned an empty scale".to_owned());
    }
    let stride = width
        .checked_mul(4)
        .ok_or_else(|| "WIC stride overflow".to_owned())?;
    let byte_len = u64::from(stride)
        .checked_mul(u64::from(height))
        .ok_or_else(|| "WIC buffer overflow".to_owned())?;
    if byte_len > 512 * 1024 * 1024 {
        return Err("WIC image is too large".to_owned());
    }
    let mut pixels = vec![0u8; byte_len as usize];
    unsafe {
        transform
            .CopyPixels(
                std::ptr::null(),
                width,
                height,
                &format,
                WICBitmapTransformRotate0,
                stride,
                &mut pixels,
            )
            .map_err(|error| format!("WIC scaled copy: {error}"))?;
    }
    convert(pixels, width, height, cmyk, icc.as_deref())
}

/// Decode a 1:1 display-space crop with WIC's region copy. The caller gets a
/// display-oriented image resized to `out_w × out_h`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn crop_dynamic(
    path: &Path,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    out_w: u32,
    out_h: u32,
    page: u32,
) -> Result<DynamicImage, String> {
    let opened = open(path, page)?;
    let (source_width, source_height) = dimensions(&opened.frame)?;
    let orientation = crate::properties::orientation(path);
    let (source_x, source_y, source_w, source_h) =
        source_crop(x, y, w, h, source_width, source_height, orientation);
    let cmyk = is_cmyk(&opened.frame);
    let format = if cmyk {
        GUID_WICPixelFormat32bppCMYK
    } else {
        GUID_WICPixelFormat32bppPBGRA
    };
    let transform: IWICBitmapSourceTransform = opened
        .frame
        .cast()
        .map_err(|error| format!("WIC transform: {error}"))?;
    let width = source_w;
    let height = source_h;
    let rect = WICRect {
        X: source_x as i32,
        Y: source_y as i32,
        Width: source_w as i32,
        Height: source_h as i32,
    };
    let stride = width
        .checked_mul(4)
        .ok_or_else(|| "WIC crop stride overflow".to_owned())?;
    let byte_len = u64::from(stride)
        .checked_mul(u64::from(height))
        .ok_or_else(|| "WIC crop buffer overflow".to_owned())?;
    if byte_len > 512 * 1024 * 1024 {
        return Err("WIC crop is too large".to_owned());
    }
    let mut pixels = vec![0u8; byte_len as usize];
    let copied = unsafe {
        transform.CopyPixels(
            &rect,
            width,
            height,
            &format,
            WICBitmapTransformRotate0,
            stride,
            &mut pixels,
        )
    };
    if copied.is_err() {
        // Some WIC JPEG/TIFF decoders reject region CopyPixels for very large
        // images. Decode at native size once, keep it in a single-slot cache,
        // and serve subsequent crops from memory instead of re-decoding the
        // whole image (10-17s per crop for a 235MP CMYK JPEG).
        let key = full_cache_key(path, page, u32::from(orientation));
        let full = if let Some(full) = cached_full(&key) {
            full
        } else {
            let full = Arc::new(decode_scaled(
                path,
                source_width.max(source_height),
                Fit::Long,
                page,
            )?);
            store_full(key, Arc::clone(&full));
            full
        };
        let image = full.crop_imm(source_x, source_y, source_w, source_h);
        let image = apply_orientation(image, orientation);
        return if image.width() != out_w || image.height() != out_h {
            Ok(image.resize_exact(out_w, out_h, image::imageops::FilterType::Lanczos3))
        } else {
            Ok(image)
        };
    }
    let icc = icc_profile(path, cmyk);
    let image = convert(pixels, width, height, cmyk, icc.as_deref())?;
    let image = apply_orientation(image, orientation);
    if image.width() != out_w || image.height() != out_h {
        Ok(image.resize_exact(out_w, out_h, image::imageops::FilterType::Lanczos3))
    } else {
        Ok(image)
    }
}

fn convert(
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    cmyk: bool,
    icc: Option<&[u8]>,
) -> Result<DynamicImage, String> {
    if cmyk {
        let rgb = crate::color::cmyk_to_rgb_owned(pixels, icc);
        return RgbImage::from_raw(width, height, rgb)
            .map(DynamicImage::ImageRgb8)
            .ok_or_else(|| "WIC returned an unexpected CMYK buffer".to_owned());
    }
    let mut rgba = Vec::with_capacity(pixels.len());
    let mut has_alpha = false;
    for pixel in pixels.chunks_exact(4) {
        let alpha = u32::from(pixel[3]);
        if alpha == 0 {
            has_alpha = true;
            rgba.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        if alpha != 255 {
            has_alpha = true;
        }
        let unpremultiply =
            |value: u8| -> u8 { ((u32::from(value) * 255 + alpha / 2) / alpha).min(255) as u8 };
        rgba.push(unpremultiply(pixel[2]));
        rgba.push(unpremultiply(pixel[1]));
        rgba.push(unpremultiply(pixel[0]));
        rgba.push(pixel[3]);
    }
    if !has_alpha {
        let rgb: Vec<u8> = rgba
            .chunks_exact(4)
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect();
        return RgbImage::from_raw(width, height, rgb)
            .map(DynamicImage::ImageRgb8)
            .ok_or_else(|| "WIC returned an unexpected RGB buffer".to_owned());
    }
    RgbaImage::from_raw(width, height, rgba)
        .map(DynamicImage::ImageRgba8)
        .ok_or_else(|| "WIC returned an unexpected RGBA buffer".to_owned())
}

/// Encode an RGB tile through WIC's JPEG encoder. Windows' encoder is much
/// faster than the pure-Rust image encoder for hundreds of 1024px tiles.
pub(crate) fn encode_jpeg_file(
    path: &Path,
    width: u32,
    height: u32,
    rgb: &[u8],
) -> Result<(), String> {
    let expected = width as usize * height as usize * 3;
    if rgb.len() != expected {
        return Err("WIC JPEG encode: unexpected RGB buffer length".to_owned());
    }
    let result = (|| -> Result<(), String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let _com = ComGuard(hr.is_ok());
        let factory: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
                .map_err(|error| format!("WIC factory: {error}"))?;
        let mut bgra = Vec::with_capacity(width as usize * height as usize * 4);
        for pixel in rgb.chunks_exact(3) {
            bgra.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
        }
        let bitmap = unsafe {
            factory.CreateBitmapFromMemory(
                width,
                height,
                &GUID_WICPixelFormat32bppPBGRA,
                width * 4,
                &bgra,
            )
        }
        .map_err(|error| format!("WIC bitmap: {error}"))?;
        let wide: Vec<u16> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let stream =
            unsafe { factory.CreateStream() }.map_err(|error| format!("WIC stream: {error}"))?;
        unsafe { stream.InitializeFromFilename(PCWSTR(wide.as_ptr()), GENERIC_WRITE.0) }
            .map_err(|error| format!("WIC stream init: {error}"))?;
        let encoder = unsafe { factory.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null()) }
            .map_err(|error| format!("WIC JPEG encoder: {error}"))?;
        unsafe { encoder.Initialize(&stream, WICBitmapEncoderNoCache) }
            .map_err(|error| format!("WIC JPEG init: {error}"))?;
        let mut frame: Option<IWICBitmapFrameEncode> = None;
        unsafe { encoder.CreateNewFrame(&mut frame, std::ptr::null_mut()) }
            .map_err(|error| format!("WIC JPEG frame: {error}"))?;
        let frame = frame.ok_or_else(|| "WIC JPEG frame missing".to_owned())?;
        unsafe { frame.Initialize(None) }
            .map_err(|error| format!("WIC JPEG frame init: {error}"))?;
        unsafe { frame.SetSize(width, height) }
            .map_err(|error| format!("WIC JPEG size: {error}"))?;
        let mut format = GUID_WICPixelFormat32bppPBGRA;
        unsafe { frame.SetPixelFormat(&mut format) }
            .map_err(|error| format!("WIC JPEG format: {error}"))?;
        unsafe { frame.WriteSource(&bitmap, std::ptr::null()) }
            .map_err(|error| format!("WIC JPEG write: {error}"))?;
        unsafe { frame.Commit() }.map_err(|error| format!("WIC JPEG frame commit: {error}"))?;
        unsafe { encoder.Commit() }.map_err(|error| format!("WIC JPEG commit: {error}"))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}
