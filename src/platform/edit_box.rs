//! The address bar's native EDIT control: creation, font, and a subclass procedure that turns
//! Enter / Escape / blur / browser shortcuts into private messages for the main window.

use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateFontW, CreateSolidBrush, DeleteObject, FillRect, HDC, HFONT};
use windows::Win32::UI::Controls::{EM_SETMARGINS, EM_SETSEL};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_RETURN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCWSTR, w};

use super::wake::{WM_APP_EDIT_BLUR, WM_APP_EDIT_ENTER, WM_APP_EDIT_ESC, WM_APP_KEY};
use crate::model::shortcuts;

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
                    post(WM_APP_EDIT_ENTER, 0, 0);
                    return LRESULT(0);
                }
                if vk == VK_ESCAPE.0 as u32 {
                    post(WM_APP_EDIT_ESC, 0, 0);
                    return LRESULT(0);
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
            // Swallow Enter / Escape / Ctrl+A characters so the control doesn't beep.
            WM_CHAR if matches!(wp.0, 1 | 13 | 27) => return LRESULT(0),
            // Erase with the themed field colour. The stock proc can fill with COLOR_WINDOW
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
            _ => {}
        }
        let old: WNDPROC = std::mem::transmute(OLD_EDIT_PROC.load(Ordering::Relaxed));
        CallWindowProcW(old, hwnd, msg, wp, lp)
    }
}
