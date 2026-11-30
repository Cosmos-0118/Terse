//! The address bar's native EDIT control: creation, font, and a subclass procedure that turns
//! Enter / Escape / blur / browser shortcuts into private messages for the main window.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateFontW, CreateSolidBrush, DeleteObject, FillRect, HDC, HFONT};
use windows::Win32::UI::Controls::{EM_GETSEL, EM_REPLACESEL, EM_SETMARGINS, EM_SETSEL};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_MENU, VK_RETURN, VK_SHIFT,
    VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCWSTR, w};

use super::wake::{
    WM_APP_EDIT_BLUR, WM_APP_EDIT_ENTER, WM_APP_EDIT_ESC, WM_APP_EDIT_NAV, WM_APP_KEY,
};
use super::menu::{self, Row};
use crate::model::shortcuts;

pub const NAV_DOWN: usize = 1;
pub const NAV_UP: usize = 2;
pub const NAV_TAB: usize = 3;
pub const NAV_SHIFT_TAB: usize = 4;
pub const NAV_SHIFT_DELETE: usize = 5;

/// Set true on destructive edits (Backspace, Delete, Cut, Paste, Undo) so inline autofill
/// never fights the user; cleared when typing normal printable characters forward.
static LAST_DESTRUCTIVE: AtomicBool = AtomicBool::new(false);

pub fn allow_inline_autofill() -> bool {
    !LAST_DESTRUCTIVE.load(Ordering::Relaxed)
}

/// True when the edit control's caret is collapsed at the very end of the text.
pub unsafe fn caret_at_end(hwnd: HWND) -> bool {
    unsafe {
        let len = GetWindowTextLengthW(hwnd).max(0) as u32;
        let mut start: u32 = 0;
        let mut end: u32 = 0;
        SendMessageW(
            hwnd,
            EM_GETSEL,
            Some(WPARAM(&mut start as *mut u32 as usize)),
            Some(LPARAM(&mut end as *mut u32 as isize)),
        );
        start == end && end == len
    }
}

/// Clean Ctrl+Backspace in the Win32 EDIT control (stock EDIT inserts a `0x7F` box glyph).
unsafe fn delete_prev_word(hwnd: HWND) {
    unsafe {
        let len = GetWindowTextLengthW(hwnd).max(0) as usize;
        if len == 0 {
            return;
        }
        let mut start: u32 = 0;
        let mut end: u32 = 0;
        SendMessageW(
            hwnd,
            EM_GETSEL,
            Some(WPARAM(&mut start as *mut u32 as usize)),
            Some(LPARAM(&mut end as *mut u32 as isize)),
        );
        let empty = [0u16];
        if start != end {
            SendMessageW(
                hwnd,
                EM_REPLACESEL,
                Some(WPARAM(1)),
                Some(LPARAM(empty.as_ptr() as isize)),
            );
            return;
        }
        let mut pos = (start as usize).min(len);
        if pos == 0 {
            return;
        }
        let mut buf = vec![0u16; len + 1];
        let n = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
        pos = pos.min(n);
        let is_sep = |c: u16| {
            matches!(
                c,
                0x20 | 0x2F | 0x2E | 0x2D | 0x5F | 0x3F | 0x26 | 0x3D | 0x3A // space / . - _ ? & = :
            )
        };
        let mut i = pos;
        while i > 0 && is_sep(buf[i - 1]) {
            i -= 1;
        }
        while i > 0 && !is_sep(buf[i - 1]) {
            i -= 1;
        }
        SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(i)), Some(LPARAM(pos as isize)));
        SendMessageW(
            hwnd,
            EM_REPLACESEL,
            Some(WPARAM(1)),
            Some(LPARAM(empty.as_ptr() as isize)),
        );
    }
}

const EDIT_TEXT_PX: f32 = 14.0;

static OLD_EDIT_PROC: AtomicIsize = AtomicIsize::new(0);
/// Background colour (COLORREF) the control erases itself with; kept in sync by the shell.
static EDIT_BG: AtomicU32 = AtomicU32::new(0);

static EDIT_BRUSH: AtomicIsize = AtomicIsize::new(0);

pub fn set_edit_bg(colorref: u32) {
    EDIT_BG.store(colorref, Ordering::Relaxed);
}

/// Answer `WM_CTLCOLOREDIT`: set the DC colours and return the (cached) background brush.
/// Touches no shell state, so it also works when the control paints during our own work.
pub fn ctl_color_edit(hdc: HDC, bg: u32, fg: u32) -> LRESULT {
    use windows::Win32::Graphics::Gdi::{HBRUSH, SetBkColor, SetTextColor};
    unsafe {
        SetTextColor(hdc, COLORREF(fg));
        SetBkColor(hdc, COLORREF(bg));
        set_edit_bg(bg);
        // Packed as (brush, colour): rebuilt only when the theme colour changes.
        static BRUSH_COLOR: AtomicU32 = AtomicU32::new(u32::MAX);
        let mut brush = EDIT_BRUSH.load(Ordering::Relaxed);
        if brush == 0 || BRUSH_COLOR.load(Ordering::Relaxed) != bg {
            if brush != 0 {
                let _ = DeleteObject(HBRUSH(brush as *mut _).into());
            }
            brush = CreateSolidBrush(COLORREF(bg)).0 as isize;
            EDIT_BRUSH.store(brush, Ordering::Relaxed);
            BRUSH_COLOR.store(bg, Ordering::Relaxed);
        }
        LRESULT(brush)
    }
}

/// Current (ctrl, shift, alt) key state.
pub fn mods() -> (bool, bool, bool) {
    unsafe {
        let down = |k: u16| GetKeyState(k as i32) < 0;
        (down(VK_CONTROL.0), down(VK_SHIFT.0), down(VK_MENU.0))
    }
}

pub unsafe fn create_edit(parent: HWND, hinst: HINSTANCE, dpi: u32) -> (HWND, HFONT) {
    unsafe {
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            PCWSTR::null(),
            WS_CHILD | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0,
            0,
            100,
            20,
            Some(parent),
            None,
            Some(hinst),
            None,
        )
        .unwrap_or_default();
        let old = SetWindowLongPtrW(edit, GWLP_WNDPROC, edit_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT as usize as isize);
        OLD_EDIT_PROC.store(old, Ordering::Relaxed);
        let font = make_font(dpi);
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        // No inner padding: the shell positions the control exactly over the text area.
        SendMessageW(
            edit,
            EM_SETMARGINS,
            Some(WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize)),
            Some(LPARAM(0)),
        );
        (edit, font)
    }
}

pub fn make_font(dpi: u32) -> HFONT {
    let px = (EDIT_TEXT_PX * dpi as f32 / 96.0).round() as i32;
    unsafe {
        CreateFontW(
            -px,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            windows::Win32::Graphics::Gdi::DEFAULT_CHARSET,
            windows::Win32::Graphics::Gdi::OUT_DEFAULT_PRECIS,
            windows::Win32::Graphics::Gdi::CLIP_DEFAULT_PRECIS,
            windows::Win32::Graphics::Gdi::CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        )
    }
}

/// Window procedure for the address-bar EDIT control (subclass).
unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let parent = GetParent(hwnd).unwrap_or_default();
        let post = |m: u32, w: usize, l: isize| {
            let _ = PostMessageW(Some(parent), m, WPARAM(w), LPARAM(l));
        };
        match msg {
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = wp.0 as u32;
                let (ctrl, shift, alt) = mods();
                if vk == VK_RETURN.0 as u32 {
                    let m = ctrl as usize | (shift as usize) << 1 | (alt as usize) << 2;
                    post(WM_APP_EDIT_ENTER, m, 0);
                    return LRESULT(0);
                }
                if vk == VK_ESCAPE.0 as u32 {
                    post(WM_APP_EDIT_ESC, 0, 0);
                    return LRESULT(0);
                }
                if !alt && ((vk == VK_DOWN.0 as u32 && !ctrl) || (ctrl && !shift && vk == b'N' as u32)) {
                    post(WM_APP_EDIT_NAV, NAV_DOWN, 0);
                    return LRESULT(0);
                }
                if !alt && ((vk == VK_UP.0 as u32 && !ctrl) || (ctrl && !shift && vk == b'P' as u32)) {
                    post(WM_APP_EDIT_NAV, NAV_UP, 0);
                    return LRESULT(0);
                }
                if vk == VK_TAB.0 as u32 && !ctrl && !alt {
                    post(WM_APP_EDIT_NAV, if shift { NAV_SHIFT_TAB } else { NAV_TAB }, 0);
                    return LRESULT(0);
                }
                if vk == VK_DELETE.0 as u32 && shift && !ctrl && !alt {
                    post(WM_APP_EDIT_NAV, NAV_SHIFT_DELETE, 0);
                    return LRESULT(0);
                }
                if vk == VK_BACK.0 as u32 && ctrl && !shift && !alt {
                    LAST_DESTRUCTIVE.store(true, Ordering::Relaxed);
                    delete_prev_word(hwnd);
                    return LRESULT(0);
                }
                if vk == VK_BACK.0 as u32
                    || vk == VK_DELETE.0 as u32
                    || (ctrl && !alt && matches!(vk as u8, b'X' | b'Z' | b'V'))
                {
                    LAST_DESTRUCTIVE.store(true, Ordering::Relaxed);
                }
                if ctrl && !shift && !alt && vk == b'A' as u32 {
                    SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                    return LRESULT(0);
                }
                if shortcuts::from_shell_key(vk, ctrl, shift, alt).is_some() {
                    let m = ctrl as isize | (shift as isize) << 1 | (alt as isize) << 2;
                    post(WM_APP_KEY, vk as usize, m);
                    return LRESULT(0);
                }
            }
            // Swallow Enter / Escape / Tab / Ctrl+A / Ctrl+N / Ctrl+P / Ctrl+Backspace so the
            // stock EDIT control never beeps or inserts control/box glyphs.
            WM_CHAR if matches!(wp.0, 1 | 9 | 13 | 14 | 16 | 27 | 127) => return LRESULT(0),
            WM_CHAR if wp.0 >= 0x20 && wp.0 != 0x7F => {
                LAST_DESTRUCTIVE.store(false, Ordering::Relaxed);
            }
            // (white) before WM_CTLCOLOREDIT paints, which shows as a flash when the control
            // appears over the dark address pill.
            WM_ERASEBKGND => {
                let hdc = HDC(wp.0 as *mut _);
                let mut rc = RECT::default();
                if GetClientRect(hwnd, &mut rc).is_ok() {
                    let brush = CreateSolidBrush(COLORREF(EDIT_BG.load(Ordering::Relaxed)));
                    FillRect(hdc, &rc, brush);
                    let _ = DeleteObject(brush.into());
                    return LRESULT(1);
                }
            }
            WM_KILLFOCUS => post(WM_APP_EDIT_BLUR, 0, 0),
            // The stock EDIT menu is always light; show the same themed menu as the chrome.
            WM_CONTEXTMENU => {
                show_edit_menu(hwnd, lp);
                return LRESULT(0);
            }
            WM_MEASUREITEM => {
                if let Some(r) = menu::on_measure_item(hwnd, lp) {
                    return r;
                }
            }
            WM_DRAWITEM => {
                if let Some(r) = menu::on_draw_item(lp) {
                    return r;
                }
            }
            _ => {}
        }
        let old: WNDPROC = std::mem::transmute(OLD_EDIT_PROC.load(Ordering::Relaxed));
        CallWindowProcW(old, hwnd, msg, wp, lp)
    }
}

/// Themed replacement for the EDIT control's Undo / Cut / Copy / Paste / Delete / Select all menu.
/// `lp` is the screen position, or -1 when opened from the keyboard.
unsafe fn show_edit_menu(hwnd: HWND, lp: LPARAM) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::System::DataExchange::IsClipboardFormatAvailable;
    use windows::Win32::UI::Controls::{EM_CANUNDO, EM_UNDO};

    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        let (mut start, mut end) = (0u32, 0u32);
        SendMessageW(
            hwnd,
            EM_GETSEL,
            Some(WPARAM(&mut start as *mut u32 as usize)),
            Some(LPARAM(&mut end as *mut u32 as isize)),
        );
        let has_sel = start != end;
        let len = GetWindowTextLengthW(hwnd).max(0) as u32;
        let can_undo = SendMessageW(hwnd, EM_CANUNDO, None, None).0 != 0;
        let can_paste = IsClipboardFormatAvailable(CF_UNICODETEXT).is_ok();

        let item = |label: &str, enabled: bool| Row::Item {
            label: label.to_string(),
            enabled,
            checked: false,
        };
        let rows = [
            item("Undo", can_undo),
            Row::Separator,
            item("Cut", has_sel),
            item("Copy", has_sel),
            item("Paste", can_paste),
            item("Delete", has_sel),
            Row::Separator,
            item("Select all", len > 0 && !(start == 0 && end == len)),
        ];

        let mut pt = POINT {
            x: (lp.0 & 0xFFFF) as i16 as i32,
            y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32,
        };
        if lp.0 == -1 {
            pt = POINT { x: 0, y: 0 };
            let _ = ClientToScreen(hwnd, &mut pt);
            let mut rc = RECT::default();
            if GetClientRect(hwnd, &mut rc).is_ok() {
                pt.y += rc.bottom;
            }
        }

        let Some(chosen) = menu::track(hwnd, pt, &rows) else {
            return;
        };
        match chosen {
            0 => {
                LAST_DESTRUCTIVE.store(true, Ordering::Relaxed);
                SendMessageW(hwnd, EM_UNDO, None, None);
            }
            2 => {
                LAST_DESTRUCTIVE.store(true, Ordering::Relaxed);
                SendMessageW(hwnd, WM_CUT, None, None);
            }
            3 => {
                SendMessageW(hwnd, WM_COPY, None, None);
            }
            4 => {
                LAST_DESTRUCTIVE.store(true, Ordering::Relaxed);
                SendMessageW(hwnd, WM_PASTE, None, None);
            }
            5 => {
                LAST_DESTRUCTIVE.store(true, Ordering::Relaxed);
                SendMessageW(hwnd, WM_CLEAR, None, None);
            }
            7 => {
                SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            }
            _ => {}
        }
    }
}
