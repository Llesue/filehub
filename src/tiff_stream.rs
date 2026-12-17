//! Strip/tile streaming for very large TIFF pages.
//!
//! The regular TIFF path decodes a whole page before resizing. A 119 MP CMYK
//! page needs roughly 476 MB for its raw samples, which is not acceptable on
//! small home servers. This module reads one strip/tile at a time and keeps
//! only the downsampled output (or the requested crop rectangle).

use std::io::BufReader;
use std::path::Path;

use image::{DynamicImage, GrayImage, RgbImage, RgbaImage};
use tiff::ColorType;
use tiff::decoder::{ChunkType, Decoder, DecodingResult};
use tokio_util::sync::CancellationToken;

use crate::imageops::{apply_orientation, source_crop};

const MAX_CROP_SOURCE_PIXELS: u64 = 32_000_000;
const MAX_CHUNKS: u32 = 1_000_000;

/// Header-only capability probe. Decodes the first strip/tile to verify that
/// the crate can actually read this layout, but never the whole page.
pub(crate) fn probe(path: &Path) -> Option<()> {
    let file = std::fs::File::open(path).ok()?;
    let mut decoder = Decoder::new(BufReader::new(file)).ok()?;
    let (width, height) = decoder.dimensions().ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let color = decoder.colortype().ok()?;
    let samples = samples(color)?;
    if !matches!(
        color,
        ColorType::Gray(8)
            | ColorType::GrayA(8)
            | ColorType::RGB(8)
            | ColorType::RGBA(8)
            | ColorType::CMYK(8)
            | ColorType::CMYKA(8)
    ) {
        return None;
    }
    let chunk_count = match decoder.get_chunk_type() {
        ChunkType::Strip => decoder.strip_count().ok()?,
        ChunkType::Tile => decoder.tile_count().ok()?,
    };
    if chunk_count == 0 || chunk_count > MAX_CHUNKS {
        return None;
    }
    let (chunk_width, chunk_height) = decoder.chunk_dimensions();
    if chunk_width == 0 || chunk_height == 0 {
        return None;
    }
    let first_dims = decoder.chunk_data_dimensions(0);
    let first = decoder.read_chunk(0).ok()?;
    let DecodingResult::U8(values) = first else {
        return None;
    };
    if values.len() < first_dims.0 as usize * first_dims.1 as usize * samples {
        // Planar TIFFs return one plane per chunk; the streaming path below
        // assumes interleaved samples.
        return None;
    }
    Some(())
}

/// Decode a page at a reduced box-filtered size. The caller applies EXIF
/// orientation afterwards, exactly like the regular thumbnail path.
pub(crate) fn decode_scaled(
    source: &Path,
    target: u32,
    fit: crate::thumbs::Fit,
    page: u32,
    cancel: Option<&CancellationToken>,
) -> Result<DynamicImage, String> {
    let file = std::fs::File::open(source).map_err(|error| format!("open TIFF: {error}"))?;
    let mut decoder =
        Decoder::new(BufReader::new(file)).map_err(|error| format!("decode TIFF: {error}"))?;
    advance_page(&mut decoder, page)?;
    let (width, height) = decoder
        .dimensions()
        .map_err(|error| format!("TIFF dimensions: {error}"))?;
    let color = decoder
        .colortype()
        .map_err(|error| format!("TIFF color type: {error}"))?;
    let channels = samples(color).ok_or_else(|| "unsupported TIFF color type".to_owned())?;
    if width == 0 || height == 0 {
        return Err("TIFF page has zero dimensions".to_owned());
    }
    let basis = match fit {
        crate::thumbs::Fit::Width => width,
        crate::thumbs::Fit::Short => width.min(height),
        crate::thumbs::Fit::Long => width.max(height),
    };
    let factor = basis.div_ceil(target.max(1)).max(1);
    let out_width = width.div_ceil(factor);
    let out_height = height.div_ceil(factor);
    let pixel_count_u64 = u64::from(out_width)
        .checked_mul(u64::from(out_height))
        .ok_or_else(|| "TIFF output dimensions overflow".to_owned())?;
    if pixel_count_u64 > 32_000_000 {
        return Err("TIFF preview output is too large".to_owned());
    }
    let pixel_count = usize::try_from(pixel_count_u64)
        .map_err(|_| "TIFF output dimensions overflow".to_owned())?;
    let sums_len = pixel_count
        .checked_mul(channels)
        .ok_or_else(|| "TIFF accumulator overflow".to_owned())?;
    let mut sums = vec![0u32; sums_len];
    let mut counts = vec![0u32; pixel_count];
    let chunk_count = match decoder.get_chunk_type() {
        ChunkType::Strip => decoder.strip_count(),
        ChunkType::Tile => decoder.tile_count(),
    }
    .map_err(|error| format!("TIFF chunk count: {error}"))?;
    let (chunk_width, chunk_height) = decoder.chunk_dimensions();
    let tiles_across = if matches!(decoder.get_chunk_type(), ChunkType::Tile) {
        width.div_ceil(chunk_width.max(1))
    } else {
        1
    };
    for index in 0..chunk_count {
        if index % 32 == 0 && cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err("cancelled".to_owned());
        }
        let (origin_x, origin_y) = chunk_origin(
            decoder.get_chunk_type(),
            index,
            tiles_across,
            chunk_width,
            chunk_height,
        );
        let (data_width, data_height) = decoder.chunk_data_dimensions(index);
        if data_width == 0 || data_height == 0 {
            continue;
        }
        let DecodingResult::U8(values) = decoder
            .read_chunk(index)
            .map_err(|error| format!("TIFF chunk {index}: {error}"))?
        else {
            return Err("TIFF chunk is not 8-bit".to_owned());
        };
        let row_bytes = values.len() / data_height as usize;
        if row_bytes < data_width as usize * channels {
            return Err("TIFF chunk is not interleaved".to_owned());
        }
        for y in 0..data_height {
            let source_y = origin_y + y;
            if source_y >= height {
                break;
            }
            let out_y = source_y / factor;
            let row = &values[y as usize * row_bytes..];
            for x in 0..data_width {
                let source_x = origin_x + x;
                if source_x >= width {
                    break;
                }
                let out_x = source_x / factor;
                let target_index = out_y as usize * out_width as usize + out_x as usize;
                let source_index = x as usize * channels;
                for channel in 0..channels {
                    sums[target_index * channels + channel] +=
                        u32::from(row[source_index + channel]);
                }
                counts[target_index] += 1;
            }
        }
    }
    let averaged = average_channels(&sums, &counts, channels);
    finish_image(source, color, out_width, out_height, averaged, channels)
}

/// Decode a 1:1 display-space crop. Only chunks intersecting the source
/// rectangle are read.
#[allow(clippy::too_many_arguments)]
pub(crate) fn crop_dynamic(
    source: &Path,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    out_w: u32,
    out_h: u32,
    page: u32,
    cancel: Option<&CancellationToken>,
) -> Result<DynamicImage, String> {
    if u64::from(w) * u64::from(h) > MAX_CROP_SOURCE_PIXELS {
        return Err("TIFF crop source region is too large".to_owned());
    }
    let file = std::fs::File::open(source).map_err(|error| format!("open TIFF: {error}"))?;
    let mut decoder =
        Decoder::new(BufReader::new(file)).map_err(|error| format!("decode TIFF: {error}"))?;
    advance_page(&mut decoder, page)?;
    let (width, height) = decoder
        .dimensions()
        .map_err(|error| format!("TIFF dimensions: {error}"))?;
    let orientation = crate::properties::orientation(source);
    let (source_x, source_y, source_w, source_h) =
        source_crop(x, y, w, h, width, height, orientation);
    if u64::from(source_w) * u64::from(source_h) > MAX_CROP_SOURCE_PIXELS {
        return Err("TIFF crop is too large".to_owned());
    }
    let color = decoder
        .colortype()
        .map_err(|error| format!("TIFF color type: {error}"))?;
    let channels = samples(color).ok_or_else(|| "unsupported TIFF color type".to_owned())?;
    let mut buffer = vec![0u8; source_w as usize * source_h as usize * channels];
    let chunk_count = match decoder.get_chunk_type() {
        ChunkType::Strip => decoder.strip_count(),
        ChunkType::Tile => decoder.tile_count(),
    }
    .map_err(|error| format!("TIFF chunk count: {error}"))?;
    let (chunk_width, chunk_height) = decoder.chunk_dimensions();
    let tiles_across = if matches!(decoder.get_chunk_type(), ChunkType::Tile) {
        width.div_ceil(chunk_width.max(1))
    } else {
        1
    };
    for index in 0..chunk_count {
        if index % 32 == 0 && cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err("cancelled".to_owned());
        }
        let (origin_x, origin_y) = chunk_origin(
            decoder.get_chunk_type(),
            index,
            tiles_across,
            chunk_width,
            chunk_height,
        );
        let (data_width, data_height) = decoder.chunk_data_dimensions(index);
        let source_right = source_x.saturating_add(source_w);
        let source_bottom = source_y.saturating_add(source_h);
        if origin_x >= source_right
            || origin_y >= source_bottom
            || origin_x.saturating_add(data_width) <= source_x
            || origin_y.saturating_add(data_height) <= source_y
        {
            continue;
        }
        let DecodingResult::U8(values) = decoder
            .read_chunk(index)
            .map_err(|error| format!("TIFF chunk {index}: {error}"))?
        else {
            return Err("TIFF chunk is not 8-bit".to_owned());
        };
        let row_bytes = values.len() / data_height as usize;
        if row_bytes < data_width as usize * channels {
            return Err("TIFF chunk is not interleaved".to_owned());
        }
        let copy_x0 = origin_x.max(source_x);
        let copy_y0 = origin_y.max(source_y);
        let copy_x1 = origin_x.saturating_add(data_width).min(source_right);
        let copy_y1 = origin_y.saturating_add(data_height).min(source_bottom);
        if copy_x0 >= copy_x1 || copy_y0 >= copy_y1 {
            continue;
        }
        for source_row in copy_y0..copy_y1 {
            let local_y = (source_row - origin_y) as usize;
            let row = &values[local_y * row_bytes..];
            let target_row = (source_row - source_y) as usize;
            for source_col in copy_x0..copy_x1 {
                let local_x = (source_col - origin_x) as usize;
                let target_col = (source_col - source_x) as usize;
                let from = local_x * channels;
                let to = (target_row * source_w as usize + target_col) * channels;
                buffer[to..to + channels].copy_from_slice(&row[from..from + channels]);
            }
        }
    }
    let image = finish_image(source, color, source_w, source_h, buffer, channels)?;
    let image = apply_orientation(image, orientation);
    if image.width() != out_w || image.height() != out_h {
        Ok(image.resize_exact(out_w, out_h, image::imageops::FilterType::Lanczos3))
    } else {
        Ok(image)
    }
}

fn advance_page(decoder: &mut Decoder<BufReader<std::fs::File>>, page: u32) -> Result<(), String> {
    for _ in 0..page {
        if !decoder.more_images() {
            return Err("TIFF page is out of range".to_owned());
        }
        decoder
            .next_image()
            .map_err(|error| format!("TIFF advance page: {error}"))?;
    }
    Ok(())
}

fn chunk_origin(
    chunk_type: ChunkType,
    index: u32,
    tiles_across: u32,
    chunk_width: u32,
    chunk_height: u32,
) -> (u32, u32) {
    match chunk_type {
        ChunkType::Strip => (0, index * chunk_height),
        ChunkType::Tile => (
            (index % tiles_across.max(1)) * chunk_width,
            (index / tiles_across.max(1)) * chunk_height,
        ),
    }
}

fn average_channels(sums: &[u32], counts: &[u32], channels: usize) -> Vec<u8> {
    let mut output = vec![0u8; counts.len() * channels];
    for (index, count) in counts.iter().enumerate() {
        if *count == 0 {
            continue;
        }
        for channel in 0..channels {
            output[index * channels + channel] =
                ((sums[index * channels + channel] + count / 2) / count) as u8;
        }
    }
    output
}

fn finish_image(
    source: &Path,
    color: ColorType,
    width: u32,
    height: u32,
    data: Vec<u8>,
    channels: usize,
) -> Result<DynamicImage, String> {
    match color {
        ColorType::CMYK(8) | ColorType::CMYKA(8) => {
            let alpha = channels == 5;
            let icc = crate::raw::tiff_icc(source);
            let mut cmyk = Vec::with_capacity((width * height) as usize * 4);
            for pixel in data.chunks_exact(channels) {
                cmyk.extend_from_slice(&pixel[..4]);
            }
            let rgb = crate::color::cmyk_to_rgb(&cmyk, icc.as_deref());
            if alpha {
                let mut rgba = Vec::with_capacity((width * height) as usize * 4);
                for (index, pixel) in data.as_chunks::<5>().0.iter().enumerate() {
                    rgba.extend_from_slice(&rgb[index * 3..index * 3 + 3]);
                    rgba.push(pixel[4]);
                }
                RgbaImage::from_raw(width, height, rgba)
                    .map(DynamicImage::ImageRgba8)
                    .ok_or_else(|| "TIFF returned an unexpected RGBA buffer".to_owned())
            } else {
                RgbImage::from_raw(width, height, rgb)
                    .map(DynamicImage::ImageRgb8)
                    .ok_or_else(|| "TIFF returned an unexpected RGB buffer".to_owned())
            }
        }
        ColorType::RGB(8) | ColorType::RGBA(8) => {
            let alpha = channels == 4;
            let rgb = crate::raw::tiff_icc(source).and_then(|profile| {
                let rgb: Vec<u8> = data
                    .chunks_exact(channels)
                    .flat_map(|p| p[..3].to_vec())
                    .collect();
                crate::color::rgb_to_srgb(&rgb, &profile)
            });
            if let Some(rgb) = rgb {
                if alpha {
                    let mut rgba = Vec::with_capacity((width * height) as usize * 4);
                    for (index, pixel) in data.as_chunks::<4>().0.iter().enumerate() {
                        rgba.extend_from_slice(&rgb[index * 3..index * 3 + 3]);
                        rgba.push(pixel[3]);
                    }
                    RgbaImage::from_raw(width, height, rgba)
                        .map(DynamicImage::ImageRgba8)
                        .ok_or_else(|| "TIFF returned an unexpected RGBA buffer".to_owned())
                } else {
                    RgbImage::from_raw(width, height, rgb)
                        .map(DynamicImage::ImageRgb8)
                        .ok_or_else(|| "TIFF returned an unexpected RGB buffer".to_owned())
                }
            } else if alpha {
                RgbaImage::from_raw(width, height, data)
                    .map(DynamicImage::ImageRgba8)
                    .ok_or_else(|| "TIFF returned an unexpected RGBA buffer".to_owned())
            } else {
                RgbImage::from_raw(width, height, data)
                    .map(DynamicImage::ImageRgb8)
                    .ok_or_else(|| "TIFF returned an unexpected RGB buffer".to_owned())
            }
        }
        ColorType::Gray(8) => GrayImage::from_raw(width, height, data)
            .map(DynamicImage::ImageLuma8)
            .ok_or_else(|| "TIFF returned an unexpected grayscale buffer".to_owned()),
        ColorType::GrayA(8) => {
            let gray: Vec<u8> = data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pixel| pixel[0])
                .collect();
            let alpha: Vec<u8> = data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pixel| pixel[1])
                .collect();
            let mut pixels = Vec::with_capacity(gray.len() * 2);
            for index in 0..gray.len() {
                pixels.push(gray[index]);
                pixels.push(alpha[index]);
            }
            image::GrayAlphaImage::from_raw(width, height, pixels)
                .map(DynamicImage::ImageLumaA8)
                .ok_or_else(|| "TIFF returned an unexpected grayscale alpha buffer".to_owned())
        }
        _ => Err("unsupported TIFF color type".to_owned()),
    }
}

fn samples(color: ColorType) -> Option<usize> {
    match color {
        ColorType::Gray(8) => Some(1),
        ColorType::GrayA(8) => Some(2),
        ColorType::RGB(8) => Some(3),
        ColorType::RGBA(8) => Some(4),
        ColorType::CMYK(8) => Some(4),
        ColorType::CMYKA(8) => Some(5),
        _ => None,
    }
}
