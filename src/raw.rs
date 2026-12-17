//! CR2 内嵌 JPEG 预览提取。
//!
//! 只读 TIFF/CR2 容器里已经存在的 JPEG 预览，不解 RAW、不去马赛克。
//! 预览段可能很大（例如 5472×3648 的 1.6 MB JPEG），所以只 seek 读需要的区间。

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const TAG_COMPRESSION: u16 = 0x0103;
const TAG_STRIP_OFFSETS: u16 = 0x0111;
const TAG_STRIP_COUNTS: u16 = 0x0117;
const TAG_SUB_IFDS: u16 = 0x014A;
const TAG_JPEG_OFFSET: u16 = 0x0201;
const TAG_JPEG_LENGTH: u16 = 0x0202;
const TAG_JPG_FROM_RAW: u16 = 0x002E;
const TAG_EXIF_IFD: u16 = 0x8769;
const TAG_ICC_PROFILE: u16 = 0x8773;

const RAW_EXTS: &[&str] = &[
    "cr2", "cr3", "nef", "nrw", "arw", "sr2", "srf", "raf", "dng", "orf", "rw2", "rwl", "pef",
    "srw", "3fr", "iiq",
];

/// 是否属于 FileHub 支持的 RAW 预览格式。
pub fn is_raw_name(name: &str) -> bool {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    RAW_EXTS.iter().any(|x| *x == extension)
}

pub fn is_raw(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(is_raw_name)
        .unwrap_or(false)
}

fn ext_lower(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

struct Tiff {
    file: File,
    little: bool,
    len: u64,
}

impl Tiff {
    fn open(path: &Path) -> Option<Self> {
        let file = File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        let mut t = Self {
            file,
            little: true,
            len,
        };
        let mut head = [0u8; 8];
        t.seek(0).ok()?;
        t.file.read_exact(&mut head).ok()?;
        t.little = match (&head[0], &head[1]) {
            (b'I', b'I') => true,
            (b'M', b'M') => false,
            _ => return None,
        };
        if t.u16(&head[2..4]) != 42 {
            return None;
        }
        Some(t)
    }

    fn seek(&mut self, off: u64) -> std::io::Result<()> {
        self.file.seek(SeekFrom::Start(off)).map(|_| ())
    }

    fn u16(&self, b: &[u8]) -> u16 {
        if self.little {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        }
    }

    fn u32(&self, b: &[u8]) -> u32 {
        if self.little {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        }
    }

    fn first_ifd(&mut self) -> Option<u64> {
        let mut hdr = [0u8; 8];
        self.seek(0).ok()?;
        self.file.read_exact(&mut hdr).ok()?;
        let off = self.u32(&hdr[4..8]) as u64;
        (off > 0 && off + 2 <= self.len).then_some(off)
    }

    /// 读 IFD 里的一个条目，返回 (tag, 类型, 数量, 4 字节值域)。
    fn entry(&mut self, off: u64) -> Option<(u16, u16, u32, [u8; 4])> {
        let mut b = [0u8; 12];
        self.seek(off).ok()?;
        self.file.read_exact(&mut b).ok()?;
        Some((
            self.u16(&b[0..2]),
            self.u16(&b[2..4]),
            self.u32(&b[4..8]),
            [b[8], b[9], b[10], b[11]],
        ))
    }

    fn u32s(&mut self, typ: u16, count: u32, value: [u8; 4]) -> Option<Vec<u32>> {
        let size = match typ {
            3 => 2u64,
            4 => 4u64,
            _ => return None,
        };
        let total = size.checked_mul(count as u64)?;
        if total > 64 * 1024 {
            return None;
        }
        let mut buf = vec![0u8; total as usize];
        if total <= 4 {
            buf.copy_from_slice(&value[..total as usize]);
        } else {
            let off = self.u32(&value) as u64;
            if off + total > self.len {
                return None;
            }
            self.seek(off).ok()?;
            self.file.read_exact(&mut buf).ok()?;
        }
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            let b = &buf[i * size as usize..];
            out.push(if typ == 3 {
                self.u16(b) as u32
            } else {
                self.u32(b)
            });
        }
        Some(out)
    }

    fn bytes(&mut self, off: u64, count: u64) -> Option<Vec<u8>> {
        if count == 0 || count > 128 * 1024 * 1024 || off.checked_add(count)? > self.len {
            return None;
        }
        let mut buf = vec![0u8; count as usize];
        self.seek(off).ok()?;
        self.file.read_exact(&mut buf).ok()?;
        Some(buf)
    }
}

/// JPEG 头里的宽高。只读前 64 KB。
pub(crate) fn jpeg_dims(buf: &[u8]) -> Option<(u32, u32)> {
    if buf.len() < 4 || buf[0] != 0xFF || buf[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 4 <= buf.len() {
        if buf[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = buf[i + 1];
        if m == 0xD8 || m == 0x01 || (0xD0..=0xD7).contains(&m) {
            i += 2;
            continue;
        }
        if m == 0xDA || m == 0xD9 {
            return None;
        }
        let len = u16::from_be_bytes([buf[i + 2], buf[i + 3]]) as usize;
        if len < 2 || i + 2 + len > buf.len() {
            return None;
        }
        if (0xC0..=0xC3).contains(&m) && len >= 7 {
            let h = u16::from_be_bytes([buf[i + 5], buf[i + 6]]) as u32;
            let w = u16::from_be_bytes([buf[i + 7], buf[i + 8]]) as u32;
            if w > 0 && h > 0 {
                return Some((w, h));
            }
        }
        i += 2 + len;
    }
    None
}

#[derive(Clone, Copy)]
struct Candidate {
    offset: u64,
    count: u64,
    long_side: u64,
}

fn consider(tiff: &mut Tiff, offset: u64, count: u64, out: &mut Vec<Candidate>) {
    if !(1024..=128 * 1024 * 1024).contains(&count) {
        return;
    }
    if offset.checked_add(count).is_none_or(|end| end > tiff.len) {
        return;
    }
    let mut head = vec![0u8; 64 * 1024.min(count as usize)];
    if tiff.seek(offset).is_err() || tiff.file.read_exact(&mut head).is_err() {
        return;
    }
    let Some((w, h)) = jpeg_dims(&head) else {
        return;
    };
    out.push(Candidate {
        offset,
        count,
        long_side: w.max(h) as u64 * 100000 + w as u64,
    });
}

/// 解析 IFD 并收集 JPEG 候选。递归 SubIFD / ExifIFD。
fn walk(
    tiff: &mut Tiff,
    ifd: u64,
    depth: u32,
    visited: &mut HashSet<u64>,
    out: &mut Vec<Candidate>,
) {
    if depth > 6 || ifd == 0 || ifd + 2 > tiff.len {
        return;
    }
    if visited.len() >= 4096 || !visited.insert(ifd) {
        return;
    }
    let mut count_b = [0u8; 2];
    if tiff.seek(ifd).is_err() || tiff.file.read_exact(&mut count_b).is_err() {
        return;
    }
    let n = tiff.u16(&count_b) as u64;
    if n == 0 || n > 4096 || ifd + 2 + n * 12 > tiff.len {
        return;
    }

    let mut compression = 1u32;
    let mut strip_offsets: Vec<u32> = Vec::new();
    let mut strip_counts: Vec<u32> = Vec::new();
    let mut jpeg_off = 0u32;
    let mut jpeg_len = 0u32;
    let mut jpg_raw: Option<(u32, u32)> = None;
    let mut sub_ifds: Vec<u32> = Vec::new();
    let mut exif_ifd = 0u32;

    for i in 0..n {
        let Some((tag, typ, cnt, value)) = tiff.entry(ifd + 2 + i * 12) else {
            continue;
        };
        match tag {
            TAG_COMPRESSION => {
                if let Some(v) = tiff.u32s(typ, cnt, value).and_then(|v| v.first().copied()) {
                    compression = v;
                }
            }
            TAG_STRIP_OFFSETS => {
                if let Some(v) = tiff.u32s(typ, cnt, value) {
                    strip_offsets = v;
                }
            }
            TAG_STRIP_COUNTS => {
                if let Some(v) = tiff.u32s(typ, cnt, value) {
                    strip_counts = v;
                }
            }
            TAG_JPEG_OFFSET => {
                if let Some(v) = tiff.u32s(typ, cnt, value).and_then(|v| v.first().copied()) {
                    jpeg_off = v;
                }
            }
            TAG_JPEG_LENGTH => {
                if let Some(v) = tiff.u32s(typ, cnt, value).and_then(|v| v.first().copied()) {
                    jpeg_len = v;
                }
            }
            TAG_JPG_FROM_RAW => {
                if typ == 7 && cnt > 1024 {
                    jpg_raw = Some((tiff.u32(&value), cnt));
                }
            }
            TAG_SUB_IFDS => {
                if let Some(v) = tiff.u32s(typ, cnt, value) {
                    sub_ifds = v;
                }
            }
            TAG_EXIF_IFD => {
                if let Some(v) = tiff.u32s(typ, cnt, value).and_then(|v| v.first().copied()) {
                    exif_ifd = v;
                }
            }
            _ => {}
        }
    }

    // JPEG 压缩（6 = old JPEG，7 = new JPEG）。CR2 的 IFD0 通常就是全尺寸预览。
    if matches!(compression, 6 | 7) && strip_offsets.len() == 1 && strip_counts.len() == 1 {
        consider(tiff, strip_offsets[0] as u64, strip_counts[0] as u64, out);
    }
    if jpeg_off > 0 && jpeg_len > 1024 {
        consider(tiff, jpeg_off as u64, jpeg_len as u64, out);
    }
    if let Some((off, len)) = jpg_raw {
        consider(tiff, off as u64, len as u64, out);
    }

    for sub in sub_ifds.into_iter().take(256) {
        walk(tiff, sub as u64, depth + 1, visited, out);
    }
    if exif_ifd > 0 {
        walk(tiff, exif_ifd as u64, depth + 1, visited, out);
    }
}

/// 从 CR2 里提取内嵌 JPEG 预览。优先分辨率最大的候选。
pub fn preview_jpeg(path: &Path) -> Option<Vec<u8>> {
    if !is_raw(path) {
        return None;
    }
    let ext = ext_lower(path);
    let found = match ext.as_str() {
        "raf" => raf_preview(path),
        "cr3" => cr3_preview(path),
        _ => tiff_preview(path),
    };
    found.or_else(|| scan_file_for_jpeg(path))
}

/// 常见 RAW 的方向：
/// - TIFF 系（CR2/NEF/ARW/DNG/ORF/RW2/PEF/SRW）读容器 IFD0；
/// - RAF/CR3 不是 TIFF，读内嵌预览 JPEG 的 APP1。
pub fn orientation(path: &Path) -> u16 {
    if Tiff::open(path).is_some() {
        return tiff_orientation(path).unwrap_or(1);
    }
    preview_jpeg(path)
        .map(|b| jpeg_orientation(&b))
        .unwrap_or(1)
}

/// TIFF IFD0 里的 Orientation。RAW 容器的 IFD0 就是相机写的那份。
fn tiff_orientation(path: &Path) -> Option<u16> {
    let mut tiff = Tiff::open(path)?;
    let ifd = tiff.first_ifd()?;
    let mut count_b = [0u8; 2];
    tiff.seek(ifd).ok()?;
    tiff.file.read_exact(&mut count_b).ok()?;
    let n = tiff.u16(&count_b) as u64;
    if n == 0 || n > 4096 {
        return None;
    }
    for i in 0..n {
        let (tag, typ, cnt, value) = tiff.entry(ifd + 2 + i * 12)?;
        if tag == 0x0112 {
            return tiff
                .u32s(typ, cnt, value)
                .and_then(|values| values.first().copied())
                .map(|value| value as u16)
                .filter(|value| (1..=8).contains(value));
        }
    }
    None
}

/// 内嵌 JPEG 的尺寸。属性面板/详情面板用；没有预览时返回 None。
pub fn preview_dimensions(path: &Path) -> Option<(u32, u32)> {
    let ext = ext_lower(path);
    if ext == "raf" {
        let mut f = File::open(path).ok()?;
        let len = f.metadata().ok()?.len();
        let mut head = [0u8; 0x60];
        f.read_exact(&mut head).ok()?;
        if &head[0..16] != b"FUJIFILMCCD-RAW " {
            return None;
        }
        let off = u32::from_be_bytes([head[0x54], head[0x55], head[0x56], head[0x57]]) as u64;
        let size = u32::from_be_bytes([head[0x58], head[0x59], head[0x5A], head[0x5B]]) as u64;
        if off.checked_add(size)? > len || size < 1024 {
            return None;
        }
        let take = size.min(64 * 1024) as usize;
        let mut prefix = vec![0u8; take];
        f.seek(SeekFrom::Start(off)).ok()?;
        f.read_exact(&mut prefix).ok()?;
        return jpeg_dims(&prefix);
    }
    if Tiff::open(path).is_some() {
        let mut tiff = Tiff::open(path)?;
        let ifd = tiff.first_ifd()?;
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        walk(&mut tiff, ifd, 0, &mut visited, &mut out);
        let best = out
            .into_iter()
            .max_by_key(|candidate| candidate.long_side)?;
        let mut prefix = vec![0u8; best.count.min(64 * 1024) as usize];
        tiff.seek(best.offset).ok()?;
        tiff.file.read_exact(&mut prefix).ok()?;
        return jpeg_dims(&prefix);
    }
    let data = preview_jpeg(path)?;
    jpeg_dims(&data)
}

fn tiff_preview(path: &Path) -> Option<Vec<u8>> {
    let mut tiff = Tiff::open(path)?;
    let ifd = tiff.first_ifd()?;
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    walk(&mut tiff, ifd, 0, &mut visited, &mut out);
    let best = out.into_iter().max_by_key(|c| c.long_side)?;
    let data = tiff.bytes(best.offset, best.count)?;
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    if !data.windows(2).rev().take(4096).any(|w| w == [0xFF, 0xD9]) {
        return None;
    }
    Some(data)
}

/// RAF：偏移 0x54 / 0x58 是内嵌 JPEG 的偏移和长度（大端）。
fn raf_preview(path: &Path) -> Option<Vec<u8>> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut head = [0u8; 0x60];
    f.read_exact(&mut head).ok()?;
    if &head[0..16] != b"FUJIFILMCCD-RAW " {
        return None;
    }
    let off = u32::from_be_bytes([head[0x54], head[0x55], head[0x56], head[0x57]]) as u64;
    let size = u32::from_be_bytes([head[0x58], head[0x59], head[0x5A], head[0x5B]]) as u64;
    if off.checked_add(size)? > len || !(1024..=128 * 1024 * 1024).contains(&size) {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    f.seek(SeekFrom::Start(off)).ok()?;
    f.read_exact(&mut data).ok()?;
    if data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    Some(data)
}

/// CR3：ISO BMFF。优先找 PRVW box，找不到再在 uuid box 里扫 JPEG。
fn cr3_preview(path: &Path) -> Option<Vec<u8>> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut pos = 0u64;
    let mut scanned = 0u64;
    while pos + 8 <= len && scanned < 64 * 1024 * 1024 {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut hdr = [0u8; 8];
        f.read_exact(&mut hdr).ok()?;
        let mut size = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let typ = &hdr[4..8];
        let mut header = 8u64;
        if size == 1 {
            let mut ext = [0u8; 8];
            f.read_exact(&mut ext).ok()?;
            size = u64::from_be_bytes(ext);
            header = 16;
        }
        let end = if size == 0 {
            len
        } else {
            pos.saturating_add(size)
        };
        if end <= pos || end > len || size < header {
            break;
        }
        let payload = pos + header;
        let plen = end - payload;
        if typ == b"PRVW" || typ == b"uuid" {
            let take = plen.min(24 * 1024 * 1024) as usize;
            let mut data = vec![0u8; take];
            f.seek(SeekFrom::Start(payload)).ok()?;
            f.read_exact(&mut data).ok()?;
            scanned += take as u64;
            if let Some(j) = largest_jpeg(&data) {
                return Some(j);
            }
        }
        pos = end;
    }
    None
}

/// 最后兜底：只扫文件开头一段，找最大的合法 JPEG。
fn scan_file_for_jpeg(path: &Path) -> Option<Vec<u8>> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let take = len.min(32 * 1024 * 1024) as usize;
    let mut data = vec![0u8; take];
    f.read_exact(&mut data).ok()?;
    largest_jpeg(&data)
}

fn largest_jpeg(data: &[u8]) -> Option<Vec<u8>> {
    let mut best: Option<(u64, Vec<u8>)> = None;
    let mut i = 0usize;
    let mut tried = 0;
    let mut scanned = 0usize;
    while i + 3 < data.len() && tried < 64 {
        if data[i] == 0xFF && data[i + 1] == 0xD8 && data[i + 2] == 0xFF {
            tried += 1;
            let rest = &data[i..];
            if scanned.saturating_add(rest.len()) > 64 * 1024 * 1024 {
                break;
            }
            scanned = scanned.saturating_add(rest.len());
            if let Some(pos) = rest.windows(2).position(|w| w == [0xFF, 0xD9]) {
                let end = i + pos + 2;
                if let Some((w, h)) = jpeg_dims(&data[i..end.min(i + 64 * 1024)]) {
                    let score = w as u64 * h as u64;
                    if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
                        best = Some((score, data[i..end].to_vec()));
                    }
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    best.map(|(_, b)| b)
}

/// 从 JPEG APP1 里读 EXIF Orientation。
fn jpeg_orientation(data: &[u8]) -> u16 {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return 1;
    }
    let mut i = 2usize;
    let mut steps = 0;
    while i + 10 < data.len() && steps < 64 {
        steps += 1;
        if data[i] != 0xFF {
            break;
        }
        let m = data[i + 1];
        if m == 0xD8 || m == 0x01 || (0xD0..=0xD7).contains(&m) {
            i += 2;
            continue;
        }
        if m == 0xDA || m == 0xD9 {
            break;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if len < 2 || i + 2 + len > data.len() {
            break;
        }
        if m == 0xE1 && &data[i + 4..i + 10] == b"Exif\0\0" {
            let base = i + 10;
            if base + 8 > data.len() {
                return 1;
            }
            let little = data[base] == b'I' && data[base + 1] == b'I';
            let rd16 = |b: &[u8]| {
                if little {
                    u16::from_le_bytes([b[0], b[1]])
                } else {
                    u16::from_be_bytes([b[0], b[1]])
                }
            };
            let rd32 = |b: &[u8]| {
                if little {
                    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
                } else {
                    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
                }
            };
            let off = rd32(&data[base + 4..base + 8]) as usize;
            let ifd = base + off;
            if ifd + 2 > data.len() {
                return 1;
            }
            let n = rd16(&data[ifd..ifd + 2]) as usize;
            for k in 0..n.min(512) {
                let e = ifd + 2 + k * 12;
                if e + 12 > data.len() {
                    break;
                }
                if rd16(&data[e..e + 2]) == 0x0112 {
                    let v = rd16(&data[e + 8..e + 10]);
                    return if (1..=8).contains(&v) { v } else { 1 };
                }
            }
        }
        i += 2 + len;
    }
    1
}

/// TIFF 里的 ICC profile（tag 34675）。非 TIFF 返回 None。
pub fn tiff_icc(path: &Path) -> Option<Vec<u8>> {
    let mut tiff = Tiff::open(path)?;
    let ifd = tiff.first_ifd()?;
    let mut count_b = [0u8; 2];
    tiff.seek(ifd).ok()?;
    tiff.file.read_exact(&mut count_b).ok()?;
    let n = tiff.u16(&count_b) as u64;
    if n == 0 || n > 4096 {
        return None;
    }
    for i in 0..n {
        let (tag, typ, cnt, value) = tiff.entry(ifd + 2 + i * 12)?;
        if tag == TAG_ICC_PROFILE && typ == 7 && cnt > 128 {
            let off = tiff.u32(&value) as u64;
            return tiff.bytes(off, cnt as u64);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::is_raw_name;

    #[test]
    fn recognizes_raw_extensions() {
        assert!(is_raw_name("IMG_0001.CR3"));
        assert!(is_raw_name("photo.nef"));
        assert!(is_raw_name("scan.dng"));
        assert!(!is_raw_name("photo.jpg"));
        assert!(!is_raw_name("archive.zip"));
    }
}
