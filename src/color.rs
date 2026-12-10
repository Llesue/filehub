#![allow(unsafe_code)]

//! ICC / CMYK color conversion for server-rendered previews.

use lcms2::{Intent, PixelFormat, Profile, Transform};

const ICC_SIGNATURE: &[u8] = b"ICC_PROFILE\0";

pub fn jpeg_icc(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut chunks: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut total = 0u8;
    let mut i = 2usize;
    while i + 4 <= data.len() {
        if data[i] != 0xFF {
            break;
        }
        let marker = data[i + 1];
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        let length = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if length < 2 || i + 2 + length > data.len() {
            break;
        }
        if marker == 0xE2 && length >= 16 && data[i + 4..i + 16] == *ICC_SIGNATURE {
            let sequence = data[i + 16];
            total = data[i + 17];
            let payload = &data[i + 18..i + 2 + length];
            if !payload.is_empty() {
                chunks.push((sequence, payload.to_vec()));
            }
        }
        i += 2 + length;
    }
    if chunks.is_empty() || total == 0 {
        return None;
    }
    chunks.sort_by_key(|(sequence, _)| *sequence);
    let mut out = Vec::new();
    for (_, chunk) in chunks {
        out.extend_from_slice(&chunk);
    }
    Some(out)
}

pub fn cmyk_to_rgb(data: &[u8], icc: Option<&[u8]>) -> Vec<u8> {
    cmyk_to_rgb_owned(data.to_vec(), icc)
}

/// Convert a CMYK buffer to RGB without the extra source/output copies used by
/// the slice version. This is the hot path for 200+ MP JPEG and TIFF files.
pub fn cmyk_to_rgb_owned(data: Vec<u8>, icc: Option<&[u8]>) -> Vec<u8> {
    if !data.len().is_multiple_of(4) {
        return Vec::new();
    }
    let count = data.len() / 4;
    let source: &[[u8; 4]] =
        unsafe { std::slice::from_raw_parts(data.as_ptr() as *const [u8; 4], count) };
    if let Some(icc) = icc {
        let mut output = vec![[0u8; 3]; count];
        if convert_rgb_parallel(source, &mut output, icc) {
            return rgb_output_bytes(output);
        }
        if convert_rgb_single(source, &mut output, icc) {
            return rgb_output_bytes(output);
        }
    }
    let mut out = Vec::with_capacity(count * 3);
    for pixel in source {
        let c = u32::from(pixel[0]);
        let m = u32::from(pixel[1]);
        let y = u32::from(pixel[2]);
        let k = u32::from(pixel[3]);
        out.push((((255 - c) * (255 - k)) / 255) as u8);
        out.push((((255 - m) * (255 - k)) / 255) as u8);
        out.push((((255 - y) * (255 - k)) / 255) as u8);
    }
    out
}

fn rgb_output_bytes(mut output: Vec<[u8; 3]>) -> Vec<u8> {
    let bytes = output.len() * 3;
    let capacity = output.capacity() * 3;
    let pointer = output.as_mut_ptr() as *mut u8;
    std::mem::forget(output);
    unsafe { Vec::from_raw_parts(pointer, bytes, capacity) }
}

fn convert_rgb_single(source: &[[u8; 4]], output: &mut [[u8; 3]], icc: &[u8]) -> bool {
    let Ok(input) = Profile::new_icc(icc) else {
        return false;
    };
    let srgb = Profile::new_srgb();
    let Ok(transform) = Transform::<[u8; 4], [u8; 3]>::new(
        &input,
        PixelFormat::CMYK_8,
        &srgb,
        PixelFormat::RGB_8,
        Intent::Perceptual,
    ) else {
        return false;
    };
    transform.transform_pixels(source, output);
    true
}

fn convert_rgb_parallel(source: &[[u8; 4]], output: &mut [[u8; 3]], icc: &[u8]) -> bool {
    let threads = std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(1)
        .min(16);
    if threads <= 1 || source.len() < 4_000_000 {
        return false;
    }
    let chunk = source.len().div_ceil(threads);
    let mut ok = true;
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for (source_chunk, output_chunk) in source.chunks(chunk).zip(output.chunks_mut(chunk)) {
            handles.push(scope.spawn(move || convert_rgb_single(source_chunk, output_chunk, icc)));
        }
        for handle in handles {
            if !handle.join().unwrap_or(false) {
                ok = false;
            }
        }
    });
    ok
}

/// JPEG CMYK/YCCK stores Adobe's complement form: 0 means full ink and 255
/// means no ink. Convert to the ink convention used by ICC profiles and TIFF
/// before running the normal conversion.
pub fn jpeg_cmyk_to_rgb(data: &[u8], icc: Option<&[u8]>) -> Vec<u8> {
    jpeg_cmyk_to_rgb_owned(data.to_vec(), icc)
}

pub fn jpeg_cmyk_to_rgb_owned(mut data: Vec<u8>, icc: Option<&[u8]>) -> Vec<u8> {
    for value in &mut data {
        *value = 255 - *value;
    }
    cmyk_to_rgb_owned(data, icc)
}

pub fn rgb_to_srgb(data: &[u8], icc: &[u8]) -> Option<Vec<u8>> {
    if !data.len().is_multiple_of(3) {
        return None;
    }
    let input = Profile::new_icc(icc).ok()?;
    let srgb = Profile::new_srgb();
    let transform = Transform::<[u8; 3], [u8; 3]>::new(
        &input,
        PixelFormat::RGB_8,
        &srgb,
        PixelFormat::RGB_8,
        Intent::Perceptual,
    )
    .ok()?;
    let source: Vec<[u8; 3]> = data.as_chunks::<3>().0.to_vec();
    let mut output = vec![[0u8; 3]; source.len()];
    transform.transform_pixels(&source, &mut output);
    Some(output.into_iter().flatten().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn naive_cmyk_handles_black_and_white() {
        assert_eq!(cmyk_to_rgb(&[0, 0, 0, 255], None), vec![0, 0, 0]);
        assert_eq!(cmyk_to_rgb(&[0, 0, 0, 0], None), vec![255, 255, 255]);
    }

    #[test]
    fn jpeg_cmyk_handles_adobe_complement() {
        // Adobe CMYK stores 0 as full ink and 255 as no ink.
        assert_eq!(jpeg_cmyk_to_rgb(&[0, 0, 0, 255], None), vec![0, 0, 0]);
        assert_eq!(
            jpeg_cmyk_to_rgb(&[255, 255, 255, 255], None),
            vec![255, 255, 255]
        );
        assert_eq!(jpeg_cmyk_to_rgb(&[255, 0, 0, 255], None), vec![255, 0, 0]);
    }

    #[test]
    fn jpeg_icc_collects_app2_chunks() {
        let payload = b"profile";
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE2];
        let length = (2 + 12 + 2 + payload.len()) as u16;
        jpeg.extend_from_slice(&length.to_be_bytes());
        jpeg.extend_from_slice(ICC_SIGNATURE);
        jpeg.push(1);
        jpeg.push(1);
        jpeg.extend_from_slice(payload);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        assert_eq!(jpeg_icc(&jpeg).as_deref(), Some(payload.as_slice()));
    }
}
