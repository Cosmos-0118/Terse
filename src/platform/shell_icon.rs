//! The icon Explorer shows for a file, as straight-alpha RGBA pixels.
//!
//! Blocking: run it off the UI thread. Reading an executable's own icon opens the file, and
//! on-access antivirus may scan a freshly downloaded executable before that open returns.

use std::ffi::c_void;

use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
    ReleaseDC, SelectObject,
};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHFILEINFOW, SHGFI_SYSICONINDEX,
    SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHGetImageList, SHIL_EXTRALARGE, SHIL_JUMBO,
    SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx, HICON};
use windows_core::HSTRING;

/// Straight-alpha RGBA pixels, `px` × `px`.
pub struct Pixels {
    pub px: u32,
    pub rgba: Vec<u8>,
}

/// Extensions whose icon is stored in each file (an app's own icon), not shared by the type.
pub fn is_per_file(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "exe" | "ico" | "lnk" | "url" | "scr" | "cur" | "ani" | "appref-ms"
    )
}

/// Keeps COM initialised (single-threaded apartment) on the current thread while alive.
pub struct ComScope(bool);

impl ComScope {
    pub fn new() -> Self {
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// The icon for `path` (read from the file itself when `path` is given) or, failing that, for
/// files of type `ext`, rendered at `px` × `px`. Call with COM initialised ([`ComScope`]).
pub fn extract(path: Option<&str>, ext: &str, px: u32) -> Option<Pixels> {
    let px = px.clamp(16, 256);
    unsafe {
        path.and_then(|p| from_file(p, px))
            .or_else(|| from_type(ext, px))
    }
}

unsafe fn from_file(path: &str, px: u32) -> Option<Pixels> {
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let size = SIZE { cx: px as i32, cy: px as i32 };
        let hbm = factory.GetImage(size, SIIGBF_ICONONLY).ok()?;
        let out = bitmap_pixels(hbm);
        let _ = DeleteObject(HGDIOBJ(hbm.0));
        let (w, h, bgra) = out?;
        Some(finish(w, h, bgra, px))
    }
}

/// The shared icon for a file type, looked up by extension only (the file is never touched).
unsafe fn from_type(ext: &str, px: u32) -> Option<Pixels> {
    unsafe {
        let name = if ext.is_empty() { "file".to_string() } else { format!("file.{ext}") };
        let mut info = SHFILEINFOW::default();
        let ok = SHGetFileInfoW(
            &HSTRING::from(name),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_USEFILEATTRIBUTES | SHGFI_SYSICONINDEX,
        );
        if ok == 0 {
            return None;
        }
        // The 256px "jumbo" list is sharp at high DPI, but types without a large icon come back
        // as a 48px image in the corner of an empty 256px square: fall back to the 48px list.
        if px > 48
            && let Some((w, h, bgra)) = list_icon(SHIL_JUMBO as i32, info.iIcon, 256)
            && content_extent(w, h, &bgra) > 96
        {
            return Some(finish(w, h, bgra, px));
        }
        let (w, h, bgra) = list_icon(SHIL_EXTRALARGE as i32, info.iIcon, 48)?;
        Some(finish(w, h, bgra, px))
    }
}

unsafe fn list_icon(list: i32, index: i32, size: u32) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let images: IImageList = SHGetImageList(list).ok()?;
        let icon = images.GetIcon(index, ILD_TRANSPARENT.0).ok()?;
        let out = icon_pixels(icon, size);
        let _ = DestroyIcon(icon);
        out
    }
}

/// Premultiplied BGRA of `icon` drawn at `size` × `size`.
unsafe fn icon_pixels(icon: HICON, size: u32) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let bmi = dib_info(size, size);
        let mut bits: *mut c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, HGDIOBJ(dib.0));
        let drawn = DrawIconEx(dc, 0, 0, icon, size as i32, size as i32, 0, None, DI_NORMAL).is_ok();
        let len = (size * size * 4) as usize;
        let mut bgra = if drawn && !bits.is_null() {
            std::slice::from_raw_parts(bits as *const u8, len).to_vec()
        } else {
            Vec::new()
        };
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(HGDIOBJ(dib.0));
        if bgra.len() != len {
            return None;
        }
        // Legacy icons without an alpha channel draw with alpha 0 everywhere.
        if bgra.chunks_exact(4).all(|p| p[3] == 0) {
            for p in bgra.chunks_exact_mut(4) {
                if p[0] | p[1] | p[2] != 0 {
                    p[3] = 255;
                }
            }
        }
        Some((size, size, bgra))
    }
}

/// Premultiplied BGRA of a 32-bit shell bitmap.
unsafe fn bitmap_pixels(hbm: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(HGDIOBJ(hbm.0), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut c_void)) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth.unsigned_abs(), bm.bmHeight.unsigned_abs());
        if w == 0 || h == 0 || w > 1024 || h > 1024 {
            return None;
        }
        let mut bmi = dib_info(w, h);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let lines = GetDIBits(dc, hbm, 0, h, Some(bgra.as_mut_ptr() as *mut c_void), &mut bmi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        (lines == h as i32).then_some((w, h, bgra))
    }
}

fn dib_info(w: u32, h: u32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            // Negative: top-down rows.
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Largest side of the box holding the visible (non-transparent) pixels.
fn content_extent(w: u32, h: u32, bgra: &[u8]) -> u32 {
    let (mut x1, mut y1) = (0u32, 0u32);
    let (mut x0, mut y0) = (w, h);
    for (i, p) in bgra.chunks_exact(4).enumerate() {
        if p[3] > 8 {
            let (x, y) = (i as u32 % w, i as u32 / w);
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x + 1);
            y1 = y1.max(y + 1);
        }
    }
    x1.saturating_sub(x0).max(y1.saturating_sub(y0))
}

/// Premultiplied BGRA at any size → straight RGBA at `px` × `px`. Resampling happens while still
/// premultiplied so transparent edges don't pick up dark fringes.
fn finish(w: u32, h: u32, bgra: Vec<u8>, px: u32) -> Pixels {
    let premul = match image::RgbaImage::from_raw(w, h, bgra) {
        Some(img) if w != px || h != px => {
            image::imageops::resize(&img, px, px, image::imageops::FilterType::Lanczos3).into_raw()
        }
        Some(img) => img.into_raw(),
        None => vec![0; (px * px * 4) as usize],
    };
    let mut rgba = Vec::with_capacity(premul.len());
    for p in premul.chunks_exact(4) {
        let a = p[3] as u32;
        if a == 0 {
            rgba.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        let un = |c: u8| ((c as u32 * 255 + a / 2) / a).min(255) as u8;
        rgba.extend_from_slice(&[un(p[2]), un(p[1]), un(p[0]), p[3]]);
    }
    Pixels { px, rgba }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_icons_come_back_at_the_requested_size() {
        let _com = ComScope::new();
        for px in [32, 48, 64] {
            let icon = extract(None, "pdf", px).expect("shell icon for .pdf");
            assert_eq!(icon.px, px);
            assert_eq!(icon.rgba.len(), (px * px * 4) as usize);
            assert!(icon.rgba.chunks_exact(4).any(|p| p[3] > 0), "icon is not empty");
        }
    }

    #[test]
    fn executables_use_their_own_icon() {
        assert!(is_per_file("EXE"));
        assert!(!is_per_file("zip"));
        let _com = ComScope::new();
        let exe = std::env::current_exe().unwrap();
        let icon = extract(exe.to_str(), "exe", 32).expect("icon for the test binary");
        assert_eq!(icon.rgba.len(), 32 * 32 * 4);
    }
}
