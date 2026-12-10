//! 旋转：改写 JPEG/TIFF 里的 EXIF Orientation，不重编码像素。
//!
//! 与资源管理器"向右旋转"等价，但不依赖外壳属性处理器——
//! 直接定位到 IFD0 里的 0x0112 条目，改写那 2 个字节。

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;

/// Serialises rotations inside this process. The write itself only touches two
/// EXIF bytes, but two concurrent requests must not interleave read/write.
static ROTATE_LOCK: Mutex<()> = Mutex::new(());

/// 顺时针 / 逆时针旋转 90°。成功返回，失败返回给用户看的消息。
pub fn rotate(path: &Path, clockwise: bool) -> Result<(), String> {
    if crate::raw::is_raw(path) {
        return Err("RAW 预览不支持旋转".to_string());
    }
    let _guard = ROTATE_LOCK
        .lock()
        .map_err(|_| "旋转锁已损坏，请重启服务".to_string())?;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|_| "文件只读或无法写入，旋转未保存".to_string())?;

    let mut head = [0u8; 16];
    file.read_exact(&mut head)
        .map_err(|_| "无法读取文件".to_string())?;

    let slot = if head[0] == 0xFF && head[1] == 0xD8 {
        find_jpeg(&mut file).ok_or_else(|| "这张图没有 EXIF 方向信息".to_string())?
    } else if is_tiff(&head) {
        find_tiff(&mut file, 0).ok_or_else(|| "这张图没有 EXIF 方向信息".to_string())?
    } else {
        return Err("当前格式不支持旋转".to_string());
    };

    let next = advance(slot.current, clockwise);
    let bytes = if slot.little {
        next.to_le_bytes()
    } else {
        next.to_be_bytes()
    };
    let original = if slot.little {
        slot.current.to_le_bytes()
    } else {
        slot.current.to_be_bytes()
    };

    file.seek(SeekFrom::Start(slot.value_offset))
        .map_err(|_| "写入失败".to_string())?;
    if let Err(error) = file.write_all(&bytes) {
        // Best-effort rollback if the write was short or the disk filled up.
        let _ = file.seek(SeekFrom::Start(slot.value_offset));
        let _ = file.write_all(&original);
        let _ = file.sync_all();
        return Err(format!("写入失败：{error}"));
    }
    file.sync_all().map_err(|_| "写入失败".to_string())?;
    Ok(())
}

/// 旋转功能是否可用。探测放在解码线程，不在首帧前读卡。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Support {
    Unknown,
    Supported,
    NoOrientation,
    ReadOnly,
    UnsupportedFormat,
}

/// 打开文件后探测一次：格式、可写、是否存在 EXIF Orientation 槽位。
pub fn probe(path: &Path) -> Support {
    if crate::raw::is_raw(path) {
        return Support::UnsupportedFormat;
    }
    if let Ok(metadata) = std::fs::metadata(path)
        && metadata.permissions().readonly()
    {
        return Support::ReadOnly;
    }
    let mut file = match OpenOptions::new().read(true).write(true).open(path) {
        Ok(f) => f,
        Err(_) => {
            let mut head = [0u8; 16];
            let ok = File::open(path)
                .and_then(|mut f| f.read_exact(&mut head))
                .is_ok();
            if ok && (is_jpeg(&head) || is_tiff(&head)) {
                return Support::ReadOnly;
            }
            return Support::UnsupportedFormat;
        }
    };

    let mut head = [0u8; 16];
    if file.read_exact(&mut head).is_err() {
        return Support::UnsupportedFormat;
    }
    let slot = if is_jpeg(&head) {
        find_jpeg(&mut file)
    } else if is_tiff(&head) {
        find_tiff(&mut file, 0)
    } else {
        return Support::UnsupportedFormat;
    };
    if slot.is_some() {
        Support::Supported
    } else {
        Support::NoOrientation
    }
}

fn is_jpeg(head: &[u8; 16]) -> bool {
    head[0] == 0xFF && head[1] == 0xD8
}

/// 把已经解码好的显示方向像素旋转 90°。用于旋转后立即更新画面，避免重解码。
pub fn rotate_pixels(src: &[u8], w: u32, h: u32, clockwise: bool) -> (Vec<u8>, u32, u32) {
    if w == 0 || h == 0 || src.len() != (w as usize * h as usize * 4) {
        return (src.to_vec(), w, h);
    }
    let (dw, dh) = (h, w);
    let mut dst = vec![0u8; src.len()];
    let wu = w as usize;
    let dwu = dw as usize;
    for y in 0..h as usize {
        for x in 0..w as usize {
            let (dx, dy) = if clockwise {
                (h as usize - 1 - y, x)
            } else {
                (y, w as usize - 1 - x)
            };
            let si = (y * wu + x) * 4;
            let di = (dy * dwu + dx) * 4;
            dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }
    (dst, dw, dh)
}

struct Slot {
    value_offset: u64,
    little: bool,
    current: u16,
}

fn advance(current: u16, clockwise: bool) -> u16 {
    // D4 群里的两个循环：非镜像与镜像
    match (clockwise, current) {
        (true, 1) => 6,
        (true, 6) => 3,
        (true, 3) => 8,
        (true, 8) => 1,
        (true, 2) => 7,
        (true, 7) => 4,
        (true, 4) => 5,
        (true, 5) => 2,
        (false, 1) => 8,
        (false, 8) => 3,
        (false, 3) => 6,
        (false, 6) => 1,
        (false, 2) => 5,
        (false, 5) => 4,
        (false, 4) => 7,
        (false, 7) => 2,
        _ => 1,
    }
}

fn is_tiff(head: &[u8; 16]) -> bool {
    (head[0] == b'I' && head[1] == b'I' && head[2] == 0x2A && head[3] == 0x00)
        || (head[0] == b'M' && head[1] == b'M' && head[2] == 0x00 && head[3] == 0x2A)
}

fn find_jpeg(file: &mut std::fs::File) -> Option<Slot> {
    let len = file.metadata().ok()?.len();
    let mut pos: u64 = 2;
    let mut steps = 0;

    while pos + 4 <= len && steps < 64 {
        steps += 1;
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut m = [0u8; 2];
        file.read_exact(&mut m).ok()?;
        if m[0] != 0xFF {
            return None;
        }
        let marker = m[1];
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            pos += 2;
            continue;
        }
        if marker == 0xDA || marker == 0xD9 {
            return None;
        }

        let mut len_b = [0u8; 2];
        file.read_exact(&mut len_b).ok()?;
        let seg_len = u16::from_be_bytes(len_b) as u64;
        if seg_len < 2 {
            return None;
        }

        if marker == 0xE1 && seg_len >= 8 {
            let mut sig = [0u8; 6];
            file.read_exact(&mut sig).ok()?;
            if &sig == b"Exif\0\0" {
                let tiff_start = pos + 4 + 6;
                if let Some(s) = find_tiff(file, tiff_start) {
                    return Some(s);
                }
            }
        }

        pos += 2 + seg_len;
    }

    None
}

fn find_tiff(file: &mut std::fs::File, base: u64) -> Option<Slot> {
    file.seek(SeekFrom::Start(base)).ok()?;
    let mut hdr = [0u8; 8];
    file.read_exact(&mut hdr).ok()?;
    let little = match (&hdr[0], &hdr[1]) {
        (b'I', b'I') => true,
        (b'M', b'M') => false,
        _ => return None,
    };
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

    let ifd_off = rd32(&hdr[4..8]) as u64;
    file.seek(SeekFrom::Start(base + ifd_off)).ok()?;

    let mut count_b = [0u8; 2];
    file.read_exact(&mut count_b).ok()?;
    let count = rd16(&count_b);

    for i in 0..count.min(512) {
        let entry_pos = base + ifd_off + 2 + (i as u64) * 12;
        let mut entry = [0u8; 12];
        file.read_exact(&mut entry).ok()?;
        let tag = rd16(&entry[0..2]);
        if tag == 0x0112 {
            let current = rd16(&entry[8..10]);
            if !(1..=8).contains(&current) {
                return None;
            }
            return Some(Slot {
                value_offset: entry_pos + 8,
                little,
                current,
            });
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::advance;

    #[test]
    fn advances_orientation_in_both_directions() {
        let mut value = 1;
        for _ in 0..4 {
            value = advance(value, true);
        }
        assert_eq!(value, 1);
        value = 1;
        for _ in 0..4 {
            value = advance(value, false);
        }
        assert_eq!(value, 1);
        assert_eq!(advance(1, true), 6);
        assert_eq!(advance(1, false), 8);
    }
}
