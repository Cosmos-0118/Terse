//! Plain-text clipboard.

use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::GetClipboardData;
    use windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow;

    fn get_text() -> Option<String> {
        unsafe {
            OpenClipboard(None).ok()?;
            let text = (|| {
                let h = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
                let mem = HGLOBAL(h.0);
                let p = GlobalLock(mem) as *const u16;
                if p.is_null() {
                    return None;
                }
                let len = (0..).take_while(|&i| *p.add(i) != 0).count();
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
                let _ = GlobalUnlock(mem);
                Some(s)
            })();
            let _ = CloseClipboard();
            text
        }
    }

    /// Touches the real clipboard (the previous text is put back), so it only runs on request:
    /// `cargo test clipboard -- --ignored`.
    #[test]
    #[ignore]
    fn text_round_trips() {
        let owner = unsafe { GetDesktopWindow() }.0 as isize;
        let previous = get_text();
        let sample = "h\u{e9}llo \u{2014} w\u{f6}rld \u{1f44d}\r\nsecond line";
        assert!(set_text(owner, sample));
        assert_eq!(get_text().as_deref(), Some(sample));
        if let Some(p) = previous {
            set_text(owner, &p);
        }
    }
}

/// Puts `text` on the clipboard, owned by window `owner`. Returns whether it worked.
pub fn set_text(owner: isize, text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        if OpenClipboard(Some(HWND(owner as *mut _))).is_err() {
            return false;
        }
        let ok = (|| {
            EmptyClipboard().ok()?;
            let mem = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).ok()?;
            let ptr = GlobalLock(mem) as *mut u16;
            if ptr.is_null() {
                let _ = GlobalFree(Some(mem));
                return None;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(mem);
            // On success the clipboard owns the memory.
            if SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(mem.0))).is_err() {
                let _ = GlobalFree(Some(mem));
                return None;
            }
            Some(())
        })()
        .is_some();
        let _ = CloseClipboard();
        ok
    }
}
