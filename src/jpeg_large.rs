#![allow(unsafe_code)]

//! JPEG decoding for the Linux build through libjpeg-turbo's TurboJPEG API.
//!
//! Windows keeps the WIC path (`src/wic.rs`); this module is only compiled for
//! non-Windows targets. TurboJPEG gives us DCT scaling, region cropping, ICC
//! extraction and bounded output buffers without the pure-Rust port.

use std::ffi::CStr;
use std::path::Path;
use std::ptr;

use image::{DynamicImage, GrayImage, RgbImage};
use turbojpeg_sys as tj;

use crate::imageops::{Fit, apply_orientation, source_crop};

fn error_text(handle: tj::tjhandle) -> String {
    let ptr = unsafe { tj::tj3GetErrorStr(handle) };
    if ptr.is_null() {
        return "unknown TurboJPEG error".to_owned();
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

struct Decoder {
    handle: tj::tjhandle,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { tj::tj3Destroy(self.handle) };
    }
}

fn set(handle: tj::tjhandle, param: tj::TJPARAM, value: i32) -> Result<(), String> {
    if unsafe { tj::tj3Set(handle, param as i32, value) } == 0 {
        Ok(())
    } else {
        Err(error_text(handle))
    }
}

fn get(handle: tj::tjhandle, param: tj::TJPARAM) -> i32 {
    unsafe { tj::tj3Get(handle, param as i32) }
}

fn open(bytes: &[u8], max_pixels: u64) -> Result<Decoder, String> {
    let handle = unsafe { tj::tj3Init(tj::TJINIT_TJINIT_DECOMPRESS as i32) };
    if handle.is_null() {
        return Err("could not create TurboJPEG decoder".to_owned());
    }
    let decoder = Decoder { handle };
    // Ask the header reader to retain APP2 ICC chunks.
    set(decoder.handle, tj::TJPARAM_TJPARAM_SAVEMARKERS, 4)?;
    if max_pixels > 0 {
        let limit = max_pixels.min(i32::MAX as u64) as i32;
        set(decoder.handle, tj::TJPARAM_TJPARAM_MAXPIXELS, limit)?;
    }
    // Large progressive JPEGs keep the full DCT coefficient buffer in memory.
    // Bound a single decode so one pathological file cannot exhaust the host.
    set(decoder.handle, tj::TJPARAM_TJPARAM_MAXMEMORY, 2048)?;
    if unsafe { tj::tj3DecompressHeader(decoder.handle, bytes.as_ptr(), bytes.len() as u64) } == 0 {
        Ok(decoder)
    } else {
        Err(error_text(decoder.handle))
    }
}

fn icc_profile(decoder: &Decoder) -> Option<Vec<u8>> {
    let mut buffer: *mut u8 = ptr::null_mut();
    let mut size: u64 = 0;
    let result = unsafe { tj::tj3GetICCProfile(decoder.handle, &mut buffer, &mut size) };
    if result != 0 || buffer.is_null() || size == 0 {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(buffer, size as usize) }.to_vec();
    unsafe { tj::tj3Free(buffer.cast()) };
    Some(bytes)
}

fn dimensions(decoder: &Decoder) -> (u32, u32) {
    let width = get(decoder.handle, tj::TJPARAM_TJPARAM_JPEGWIDTH).max(0) as u32;
    let height = get(decoder.handle, tj::TJPARAM_TJPARAM_JPEGHEIGHT).max(0) as u32;
    (width, height)
}

fn color_space(decoder: &Decoder) -> i32 {
    get(decoder.handle, tj::TJPARAM_TJPARAM_COLORSPACE)
}

fn output_pixel_format(space: i32) -> i32 {
    if space == tj::TJCS_TJCS_CMYK as i32 || space == tj::TJCS_TJCS_YCCK as i32 {
        tj::TJPF_TJPF_CMYK
    } else if space == tj::TJCS_TJCS_GRAY as i32 {
        tj::TJPF_TJPF_GRAY
    } else {
        tj::TJPF_TJPF_RGB
    }
}

fn is_cmyk(space: i32) -> bool {
    space == tj::TJCS_TJCS_CMYK as i32 || space == tj::TJCS_TJCS_YCCK as i32
}

fn is_gray(space: i32) -> bool {
    space == tj::TJCS_TJCS_GRAY as i32
}

fn scaling_factor(numerator: u32) -> Option<tj::tjscalingfactor> {
    let (num, denom) = match numerator {
        1 => (1, 8),
        2 => (1, 4),
        3 => (3, 8),
        4 => (1, 2),
        5 => (5, 8),
        6 => (3, 4),
        7 => (7, 8),
        8 => return None,
        _ => return None,
    };
    Some(tj::tjscalingfactor { num, denom })
}

fn scale_dimension(value: u32, factor: &tj::tjscalingfactor) -> u32 {
    (u64::from(value) * factor.num as u64)
        .div_ceil(factor.denom as u64)
        .max(1) as u32
}

fn set_scale(decoder: &Decoder, numerator: u32) -> Option<tj::tjscalingfactor> {
    let factor = scaling_factor(numerator)?;
    if unsafe { tj::tj3SetScalingFactor(decoder.handle, factor) } != 0 {
        return None;
    }
    Some(factor)
}

fn convert(
    data: Vec<u8>,
    width: u32,
    height: u32,
    space: i32,
    icc: Option<&[u8]>,
) -> Result<DynamicImage, String> {
    if is_cmyk(space) {
        let rgb = crate::color::jpeg_cmyk_to_rgb_owned(data, icc);
        RgbImage::from_raw(width, height, rgb)
            .map(DynamicImage::ImageRgb8)
            .ok_or_else(|| "TurboJPEG returned an unexpected CMYK buffer".to_owned())
    } else if is_gray(space) {
        GrayImage::from_raw(width, height, data)
            .map(DynamicImage::ImageLuma8)
            .ok_or_else(|| "TurboJPEG returned an unexpected grayscale buffer".to_owned())
    } else {
        let data = icc
            .and_then(|profile| crate::color::rgb_to_srgb(&data, profile))
            .unwrap_or(data);
        RgbImage::from_raw(width, height, data)
            .map(DynamicImage::ImageRgb8)
            .ok_or_else(|| "TurboJPEG returned an unexpected RGB buffer".to_owned())
    }
}

fn decompress(
    bytes: &[u8],
    target: u32,
    fit: Fit,
    max_pixels: u64,
) -> Result<DynamicImage, String> {
    let decoder = open(bytes, max_pixels)?;
    let (width, height) = dimensions(&decoder);
    if width == 0 || height == 0 {
        return Err("JPEG has zero dimensions".to_owned());
    }
    let basis = match fit {
        Fit::Width => width,
        Fit::Short => width.min(height),
        Fit::Long => width.max(height),
    };
    let numerator = ((u64::from(target) * 8).div_ceil(basis as u64)).clamp(1, 8) as u32;
    let factor = set_scale(&decoder, numerator);
    let (out_width, out_height) = factor
        .as_ref()
        .map(|factor| {
            (
                scale_dimension(width, factor),
                scale_dimension(height, factor),
            )
        })
        .unwrap_or((width, height));
    let space = color_space(&decoder);
    let icc = icc_profile(&decoder);
    let format = output_pixel_format(space);
    let bpp = match format {
        x if x == tj::TJPF_TJPF_CMYK => 4,
        x if x == tj::TJPF_TJPF_GRAY => 1,
        _ => 3,
    };
    let pitch = (out_width as usize)
        .checked_mul(bpp)
        .ok_or_else(|| "JPEG output dimensions overflow".to_owned())?;
    let size = pitch
        .checked_mul(out_height as usize)
        .ok_or_else(|| "JPEG output buffer overflow".to_owned())?;
    let mut data = vec![0u8; size];
    if unsafe {
        tj::tj3Decompress8(
            decoder.handle,
            bytes.as_ptr(),
            bytes.len() as u64,
            data.as_mut_ptr(),
            pitch as i32,
            format,
        )
    } != 0
    {
        return Err(error_text(decoder.handle));
    }
    convert(data, out_width, out_height, space, icc.as_deref())
}

/// Decode the whole image at native resolution, applying EXIF orientation.
/// Only used to build the one-time baseline proxy for huge progressive JPEGs.
pub(crate) fn decode_full(source: &Path, max_pixels: u64) -> Result<DynamicImage, String> {
    let bytes = read_source(source)?;
    let (width, height) =
        decoded_dimensions(&bytes).ok_or_else(|| "could not read JPEG dimensions".to_owned())?;
    let image = decompress(&bytes, width.max(height), Fit::Long, max_pixels)?;
    let orientation = crate::properties::orientation(source);
    Ok(crate::thumbs::apply_orientation(image, orientation))
}

fn decoded_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let decoder = open(bytes, 0).ok()?;
    Some(dimensions(&decoder))
}

// TurboJPEG's tjMCUWidth/tjMCUHeight arrays, indexed by TJSAMP.
const MCU_WIDTH: [u32; 9] = [8, 16, 16, 8, 8, 32, 8, 32, 16];
const MCU_HEIGHT: [u32; 9] = [8, 8, 16, 8, 16, 8, 32, 16, 32];

fn mcu_size(subsamp: i32) -> Option<(u32, u32)> {
    let index = usize::try_from(subsamp).ok()?;
    Some((*MCU_WIDTH.get(index)?, *MCU_HEIGHT.get(index)?))
}

/// TurboJPEG requires crop boundaries to align to the *scaled* iMCU size.
fn scaled_extent(value: u32, factor: Option<&tj::tjscalingfactor>) -> u32 {
    factor
        .map(|factor| {
            (u64::from(value) * factor.num as u64)
                .div_ceil(factor.denom as u64)
                .max(1) as u32
        })
        .unwrap_or(value)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn crop_rgb(
    source: &Path,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    out_w: u32,
    out_h: u32,
) -> Result<RgbImage, String> {
    let bytes = read_source(source)?;
    let orientation = crate::properties::orientation(source);
    decode_crop_bytes(&bytes, orientation, x, y, w, h, out_w, out_h)
}

#[allow(clippy::too_many_arguments)]
fn decode_crop_bytes(
    bytes: &[u8],
    orientation: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    out_w: u32,
    out_h: u32,
) -> Result<RgbImage, String> {
    let decoder = open(bytes, 0)?;
    let (source_width, source_height) = dimensions(&decoder);
    if source_width == 0 || source_height == 0 {
        return Err("JPEG has zero dimensions".to_owned());
    }
    let source_rect = source_crop(x, y, w, h, source_width, source_height, orientation);
    let needed = (f64::from(out_w) / f64::from(source_rect.2.max(1)))
        .max(f64::from(out_h) / f64::from(source_rect.3.max(1)));
    let numerator = ((needed * 8.0).ceil() as u32).clamp(1, 8);
    let factor = set_scale(&decoder, numerator);
    let (scaled_width, scaled_height) = factor
        .as_ref()
        .map(|factor| {
            (
                scale_dimension(source_width, factor),
                scale_dimension(source_height, factor),
            )
        })
        .unwrap_or((source_width, source_height));
    let scale_x = |value: u32| -> u32 {
        (u64::from(value) * u64::from(scaled_width) / u64::from(source_width.max(1))) as u32
    };
    let scale_y = |value: u32| -> u32 {
        (u64::from(value) * u64::from(scaled_height) / u64::from(source_height.max(1))) as u32
    };
    let mut crop_x = scale_x(source_rect.0);
    let mut crop_y = scale_y(source_rect.1);
    let crop_w = scale_x(source_rect.2).max(1);
    let crop_h = scale_y(source_rect.3).max(1);
    let subsamp = get(decoder.handle, tj::TJPARAM_TJPARAM_SUBSAMP);
    let Some((mcu_w, mcu_h)) = mcu_size(subsamp) else {
        return Err(format!(
            "JPEG subsampling {subsamp} does not support cropping"
        ));
    };
    let scaled_mcu_w = scaled_extent(mcu_w, factor.as_ref());
    let scaled_mcu_h = scaled_extent(mcu_h, factor.as_ref());
    let align_x = crop_x % scaled_mcu_w;
    let align_y = crop_y % scaled_mcu_h;
    crop_x = crop_x.saturating_sub(align_x);
    crop_y = crop_y.saturating_sub(align_y);
    let region_w = (crop_w + align_x)
        .min(scaled_width.saturating_sub(crop_x))
        .max(1);
    let region_h = (crop_h + align_y)
        .min(scaled_height.saturating_sub(crop_y))
        .max(1);
    let region = tj::tjregion {
        x: crop_x as i32,
        y: crop_y as i32,
        w: region_w as i32,
        h: region_h as i32,
    };
    if unsafe { tj::tj3SetCroppingRegion(decoder.handle, region) } != 0 {
        return Err(error_text(decoder.handle));
    }
    let space = color_space(&decoder);
    let icc = icc_profile(&decoder);
    let format = output_pixel_format(space);
    let bpp = match format {
        x if x == tj::TJPF_TJPF_CMYK => 4,
        x if x == tj::TJPF_TJPF_GRAY => 1,
        _ => 3,
    };
    let pitch = (region_w as usize)
        .checked_mul(bpp)
        .ok_or_else(|| "JPEG crop dimensions overflow".to_owned())?;
    let size = pitch
        .checked_mul(region_h as usize)
        .ok_or_else(|| "JPEG crop buffer overflow".to_owned())?;
    let mut data = vec![0u8; size];
    if unsafe {
        tj::tj3Decompress8(
            decoder.handle,
            bytes.as_ptr(),
            bytes.len() as u64,
            data.as_mut_ptr(),
            pitch as i32,
            format,
        )
    } != 0
    {
        return Err(error_text(decoder.handle));
    }
    let image = convert(data, region_w, region_h, space, icc.as_deref())?;
    let pad_x = crop_x.saturating_sub(region.x as u32);
    let pad_y = crop_y.saturating_sub(region.y as u32);
    let image = if region_w > crop_w || region_h > crop_h {
        image.crop_imm(
            pad_x.min(region_w.saturating_sub(1)),
            pad_y.min(region_h.saturating_sub(1)),
            crop_w.min(region_w.saturating_sub(pad_x)),
            crop_h.min(region_h.saturating_sub(pad_y)),
        )
    } else {
        image
    };
    let image = apply_orientation(image, orientation);
    let image = if image.width() != out_w || image.height() != out_h {
        image.resize_exact(out_w, out_h, image::imageops::FilterType::Lanczos3)
    } else {
        image
    };
    Ok(image.to_rgb8())
}

pub(crate) fn decode_bytes(
    bytes: &[u8],
    target: u32,
    fit: Fit,
    max_pixels: u64,
) -> Result<DynamicImage, String> {
    decompress(bytes, target, fit, max_pixels)
}

pub(crate) fn read_source(source: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(source).map_err(|error| format!("failed to read JPEG: {error}"))
}

pub(crate) fn decode_scaled(
    source: &Path,
    target: u32,
    fit: Fit,
    max_pixels: u64,
) -> Result<DynamicImage, String> {
    let bytes = read_source(source)?;
    decompress(&bytes, target, fit, max_pixels)
}

#[allow(dead_code)]
pub(crate) fn probe_dimensions(source: &Path) -> Option<(u32, u32)> {
    let bytes = read_source(source).ok()?;
    decoded_dimensions(&bytes)
}

#[cfg(test)]
mod crop_alignment_tests {
    use super::*;

    #[test]
    fn scaled_mcu_uses_turbojpeg_scaled_extent() {
        let five_eighths = tj::tjscalingfactor { num: 5, denom: 8 };
        assert_eq!(scaled_extent(8, Some(&five_eighths)), 5);
        assert_eq!(scaled_extent(16, Some(&five_eighths)), 10);
        assert_eq!(scaled_extent(8, None), 8);
    }

    #[test]
    fn mcu_size_matches_turbojpeg_tables() {
        assert_eq!(mcu_size(tj::TJSAMP_TJSAMP_444), Some((8, 8)));
        assert_eq!(mcu_size(tj::TJSAMP_TJSAMP_420), Some((16, 16)));
        assert_eq!(mcu_size(tj::TJSAMP_TJSAMP_422), Some((16, 8)));
        assert_eq!(mcu_size(tj::TJSAMP_TJSAMP_411), Some((32, 8)));
        assert_eq!(mcu_size(-1), None);
    }
}
