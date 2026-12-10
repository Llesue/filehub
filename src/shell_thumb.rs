#![allow(unsafe_code)]

//! Windows Shell thumbnail fallback.
//!
//! Uses the public `IShellItemImageFactory` path. Unlike Micasa's cache-only
//! helper this asks Windows to generate a thumbnail when the cache is cold;
//! callers run it only after embedded/native providers fail.

use std::path::Path;

use image::{DynamicImage, RgbaImage};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
    SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY,
};
use windows::core::{Interface, PCWSTR};

pub(crate) fn load(path: &Path, size: u32) -> Option<DynamicImage> {
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
    let result = load_inner(path, size);
    if initialized {
        unsafe { CoUninitialize() };
    }
    result
}

fn load_inner(path: &Path, size: u32) -> Option<DynamicImage> {
    let wide: Vec<u16> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let item = unsafe {
        SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None).ok()?
    };
    let factory: IShellItemImageFactory = item.cast().ok()?;
    let edge = size.clamp(32, 2048) as i32;
    let bitmap = unsafe {
        factory
            .GetImage(
                SIZE { cx: edge, cy: edge },
                SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK | SIIGBF_RESIZETOFIT,
            )
            .ok()?
    };
    let image = unsafe { bitmap_to_rgba(bitmap) };
    unsafe {
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
    }
    image
}

unsafe fn bitmap_to_rgba(bitmap: HBITMAP) -> Option<DynamicImage> {
    let mut info = BITMAP::default();
    if unsafe {
        GetObjectW(
            HGDIOBJ(bitmap.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut info as *mut _ as *mut core::ffi::c_void),
        )
    } == 0
    {
        return None;
    }
    let width = info.bmWidth.max(1) as u32;
    let height = info.bmHeight.max(1) as u32;
    if width > 4096 || height > 4096 {
        return None;
    }
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() {
        return None;
    }
    let mut header = BITMAPINFO::default();
    header.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    header.bmiHeader.biWidth = width as i32;
    header.bmiHeader.biHeight = -(height as i32);
    header.bmiHeader.biPlanes = 1;
    header.bmiHeader.biBitCount = 32;
    header.bmiHeader.biCompression = BI_RGB.0;
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    let copied = unsafe {
        GetDIBits(
            dc,
            bitmap,
            0,
            height,
            Some(pixels.as_mut_ptr() as *mut core::ffi::c_void),
            &mut header,
            DIB_RGB_COLORS,
        )
    };
    unsafe {
        let _ = DeleteDC(dc);
    }
    if copied == 0 {
        return None;
    }
    let has_alpha = pixels.chunks_exact(4).any(|pixel| pixel[3] != 0);
    for pixel in pixels.chunks_exact_mut(4) {
        let alpha = if has_alpha { pixel[3] } else { 255 };
        if alpha == 0 {
            pixel.copy_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        let unpremultiply = |value: u8| -> u8 {
            ((u32::from(value) * 255 + u32::from(alpha) / 2) / u32::from(alpha)).min(255) as u8
        };
        let blue = unpremultiply(pixel[0]);
        let green = unpremultiply(pixel[1]);
        let red = unpremultiply(pixel[2]);
        pixel.copy_from_slice(&[red, green, blue, alpha]);
    }
    RgbaImage::from_raw(width, height, pixels).map(DynamicImage::ImageRgba8)
}
