//! Header-only JPEG marker probe.
//!
//! Metadata queries (grid policy, details panel) must not decode pixels or
//! read a 100+ MB file. JPEG frame headers live before the first SOS marker, so
//! a bounded prefix is enough for dimensions, component count, progressive
//! mode, Adobe transform and ICC presence.

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColorSpace {
    Grayscale,
    Rgb,
    YCbCr,
    Cmyk,
    Ycck,
    Unknown,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct JpegProbe {
    pub width: u32,
    pub height: u32,
    pub components: u8,
    pub progressive: bool,
    pub adobe_transform: Option<u8>,
    pub has_icc: bool,
}

impl JpegProbe {
    pub(crate) fn color_space(self) -> ColorSpace {
        if self.components == 1 {
            return ColorSpace::Grayscale;
        }
        if self.components == 4 {
            return match self.adobe_transform {
                Some(2) => ColorSpace::Ycck,
                _ => ColorSpace::Cmyk,
            };
        }
        if self.components == 3 {
            return match self.adobe_transform {
                Some(0) => ColorSpace::Rgb,
                Some(_) => ColorSpace::YCbCr,
                None => ColorSpace::Unknown,
            };
        }
        ColorSpace::Unknown
    }
}

pub(crate) fn read_prefix(path: &Path, limit: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut bytes = vec![0u8; limit];
    let count = file.read(&mut bytes).ok()?;
    bytes.truncate(count);
    Some(bytes)
}

pub(crate) fn probe_bytes(data: &[u8]) -> Option<JpegProbe> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut components = 0u8;
    let mut progressive = false;
    let mut adobe_transform = None;
    let mut has_icc = false;
    while i + 4 <= data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        while i < data.len() && data[i] == 0xFF {
            i += 1;
        }
        if i >= data.len() {
            break;
        }
        let marker = data[i];
        i += 1;
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        if i + 2 > data.len() {
            break;
        }
        let length = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if length < 2 || i + length > data.len() {
            break;
        }
        let segment = &data[i + 2..i + length];
        if ((0xC0..=0xC3).contains(&marker)
            || (0xC5..=0xC7).contains(&marker)
            || (0xC9..=0xCB).contains(&marker)
            || (0xCD..=0xCF).contains(&marker))
            && segment.len() >= 6
        {
            height = u16::from_be_bytes([segment[1], segment[2]]) as u32;
            width = u16::from_be_bytes([segment[3], segment[4]]) as u32;
            components = segment[5];
            progressive = matches!(marker, 0xC2 | 0xCA);
        }
        if marker == 0xEE && segment.starts_with(b"Adobe") && segment.len() >= 12 {
            adobe_transform = Some(segment[11]);
        }
        if marker == 0xE2 && segment.starts_with(b"ICC_PROFILE") {
            has_icc = true;
        }
        i += length;
    }
    if width == 0 || height == 0 {
        return None;
    }
    Some(JpegProbe {
        width,
        height,
        components,
        progressive,
        adobe_transform,
        has_icc,
    })
}

pub(crate) fn probe(path: &Path) -> Option<JpegProbe> {
    probe_bytes(&read_prefix(path, 2 * 1024 * 1024)?)
}

fn be16(data: &[u8], offset: usize) -> Option<u16> {
    data.get(offset..offset + 2)
        .map(|bytes| u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn le16(data: &[u8], offset: usize) -> Option<u16> {
    data.get(offset..offset + 2)
        .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u16(data: &[u8], offset: usize, little: bool) -> Option<u16> {
    if little {
        le16(data, offset)
    } else {
        be16(data, offset)
    }
}

fn read_u32(data: &[u8], offset: usize, little: bool) -> Option<u32> {
    let bytes = data.get(offset..offset + 4)?;
    Some(if little {
        u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
    } else {
        u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
    })
}

/// Extract the EXIF IFD1 JPEG thumbnail. This is the small preview many
/// cameras and Photoshop exports embed next to the main image. It is only a
/// grid placeholder; the caller should still generate a real preview.
pub(crate) fn embedded_thumbnail(path: &Path) -> Option<Vec<u8>> {
    let data = read_prefix(path, 4 * 1024 * 1024)?;
    let app1 = data.windows(6).position(|window| window == b"Exif\0\0")?;
    let tiff = data.get(app1 + 6..)?;
    let little = tiff.get(0..2) == Some(b"II");
    if !little && tiff.get(0..2) != Some(b"MM") {
        return None;
    }
    let ifd0 = read_u32(tiff, 4, little)? as usize;
    let entries = read_u16(tiff, ifd0, little)? as usize;
    let next = read_u32(tiff, ifd0 + 2 + entries * 12, little)? as usize;
    if next == 0 {
        return None;
    }
    let thumb_entries = read_u16(tiff, next, little)? as usize;
    let mut offset = None;
    let mut length = None;
    for index in 0..thumb_entries {
        let entry = next + 2 + index * 12;
        let tag = read_u16(tiff, entry, little)?;
        let value = read_u32(tiff, entry + 8, little)? as usize;
        match tag {
            0x0201 => offset = Some(value),
            0x0202 => length = Some(value),
            _ => {}
        }
    }
    let start = offset?;
    let end = start.checked_add(length?)?;
    let bytes = tiff.get(start..end)?;
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    Some(bytes.to_vec())
}
