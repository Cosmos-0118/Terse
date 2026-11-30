//! Native Win32 hover tooltip popup owned by the browser window.
//!
//! Because WebView2 renders in a child HWND directly below the toolbar, a Direct2D tooltip drawn
//! onto the main window would be clipped by the web view. Hosting the tooltip in an owned
//! `WS_POPUP` window lets it float cleanly over both chrome and web content without taking focus.

use std::cell::RefCell;
use std::sync::Once;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUNDSMALL, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, CreateFontW, CreateSolidBrush, DT_CALCRECT, DT_CENTER,
    DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, EndPaint,
    FillRect, FrameRect, GetDC, GetMonitorInfoW, HFONT, InvalidateRect, MONITOR_DEFAULTTONEAREST,
    MONITORINFO, MonitorFromWindow, PAINTSTRUCT, ReleaseDC, SelectObject, SetBkMode, SetTextColor,
    TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCWSTR, w};

use crate::platform::gfx::Rect;
use crate::ui::{Tooltip, theme};

const SHOW_DELAY: Duration = Duration::from_millis(450);
const WARM_WINDOW: Duration = Duration::from_millis(250);
const TEXT_DIP: f32 = 12.0;
const PAD_X_DIP: f32 = 9.0;
const PAD_Y_DIP: f32 = 5.0;
const GAP_DIP: f32 = 6.0;
const MAX_W_DIP: f32 = 340.0;

#[derive(Default)]
struct PaintState {
    text: String,
    font: HFONT,
    bg: u32,
    border: u32,
    fg: u32,
}

thread_local! {
    static PAINT: RefCell<PaintState> = RefCell::new(PaintState::default());
}

static REGISTER_CLASS: Once = Once::new();

#[derive(PartialEq, Eq)]
struct ShownKey {
    text: String,
    anchor: [u32; 4],
    colors: (u32, u32, u32),
}

pub struct TooltipPopup {
    hwnd: HWND,
    dpi: u32,
    visible: bool,
    hover_id: Option<u64>,
    hover_since: Instant,
    last_hidden: Option<Instant>,
    shown_key: Option<ShownKey>,
}

impl TooltipPopup {
    pub unsafe fn new(owner: HWND, hinst: HINSTANCE, dpi: u32) -> Self {
        unsafe {
            REGISTER_CLASS.call_once(|| {
                let wc = WNDCLASSW {
                    style: CS_DROPSHADOW,
                    lpfnWndProc: Some(tip_proc),
                    hInstance: hinst,
                    lpszClassName: w!("TerseTooltip"),
                    ..Default::default()
                };
                RegisterClassW(&wc);
            });
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                w!("TerseTooltip"),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                Some(owner),
                None,
                Some(hinst),
                None,
            )
            .unwrap_or_default();
            if !hwnd.0.is_null() {
                let pref = DWMWCP_ROUNDSMALL.0;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    &pref as *const i32 as *const std::ffi::c_void,
                    size_of::<i32>() as u32,
                );
            }
            let font = make_font(dpi);
            PAINT.with(|p| p.borrow_mut().font = font);
            Self {
                hwnd,
                dpi,
                visible: false,
                hover_id: None,
                hover_since: Instant::now(),
                last_hidden: None,
                shown_key: None,
            }
        }
    }

    pub fn set_dpi(&mut self, dpi: u32) {
        if self.dpi == dpi {
            return;
        }
        self.dpi = dpi;
        let next = make_font(dpi);
        PAINT.with(|p| {
            let mut st = p.borrow_mut();
            let old = std::mem::replace(&mut st.font, next);
            if !old.0.is_null() {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        });
        self.shown_key = None;
    }

    pub fn hide(&mut self) {
        if self.visible {
            self.visible = false;
            self.last_hidden = Some(Instant::now());
            self.shown_key = None;
            if !self.hwnd.0.is_null() {
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
            }
        }
        self.hover_id = None;
    }

    /// Update tooltip state for the current frame. Returns how long to wait before repainting
    /// when a hover delay is still ticking.
    pub fn sync(&mut self, owner: HWND, tip: Option<&Tooltip>, scale: f32) -> Option<Duration> {
        let Some(tip) = tip else {
            self.hide();
            return None;
        };
        if self.hwnd.0.is_null() || tip.text.is_empty() {
            self.hide();
            return None;
        }
        let now = Instant::now();
        if self.hover_id != Some(tip.id) {
            self.hover_id = Some(tip.id);
            self.hover_since = now;
        }
        let warm = self.visible
            || self
                .last_hidden
                .is_some_and(|t| now.saturating_duration_since(t) < WARM_WINDOW);
        let delay = if warm { Duration::ZERO } else { SHOW_DELAY };
        let elapsed = now.saturating_duration_since(self.hover_since);
        if elapsed < delay {
            return Some(delay - elapsed);
        }

        let bg = theme::card().colorref();
        let border = theme::card().lerp(theme::text(), 0.16).colorref();
        let fg = theme::text().colorref();
        let colors = (bg, border, fg);
        let anchor_key = [
            tip.anchor.l.to_bits(),
            tip.anchor.t.to_bits(),
            tip.anchor.r.to_bits(),
            tip.anchor.b.to_bits(),
        ];
        let key = ShownKey {
            text: tip.text.clone(),
            anchor: anchor_key,
            colors,
        };
        if self.visible && self.shown_key.as_ref() == Some(&key) {
            return None;
        }

        PAINT.with(|p| {
            let mut st = p.borrow_mut();
            st.text = tip.text.clone();
            st.bg = bg;
            st.border = border;
            st.fg = fg;
        });

        let (w, h) = self.measure(&tip.text, scale);
        let (x, y) = place_below(owner, tip.anchor, scale, w, h);
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOP),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
        self.visible = true;
        self.shown_key = Some(key);
        None
    }

    fn measure(&self, text: &str, scale: f32) -> (i32, i32) {
        let pad_x = (PAD_X_DIP * scale).round() as i32;
        let pad_y = (PAD_Y_DIP * scale).round() as i32;
        let max_w = (MAX_W_DIP * scale).round() as i32;
        let font = PAINT.with(|p| p.borrow().font);
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rc = RECT::default();
        unsafe {
            let hdc = GetDC(Some(self.hwnd));
            if !hdc.0.is_null() {
                let prev = SelectObject(hdc, font.into());
                let _ = DrawTextW(
                    hdc,
                    &mut wide,
                    &mut rc,
                    DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
                );
                SelectObject(hdc, prev);
                ReleaseDC(Some(self.hwnd), hdc);
            }
        }
        let w = (rc.right - rc.left + pad_x * 2).clamp(24, max_w);
        let h = (rc.bottom - rc.top + pad_y * 2).max(20);
        (w, h)
    }
}

impl Drop for TooltipPopup {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
        PAINT.with(|p| {
            let mut st = p.borrow_mut();
            if !st.font.0.is_null() {
                unsafe {
                    let _ = DeleteObject(st.font.into());
                }
                st.font = HFONT::default();
            }
        });
    }
}

fn place_below(owner: HWND, anchor: Rect, scale: f32, w: i32, h: i32) -> (i32, i32) {
    let mut tl = POINT {
        x: (anchor.l * scale).round() as i32,
        y: (anchor.t * scale).round() as i32,
    };
    let mut br = POINT {
        x: (anchor.r * scale).round() as i32,
        y: (anchor.b * scale).round() as i32,
    };
    unsafe {
        let _ = ClientToScreen(owner, &mut tl);
        let _ = ClientToScreen(owner, &mut br);
    }
    let gap = (GAP_DIP * scale).round() as i32;
    let margin = (6.0 * scale).round() as i32;
    let mut x = (tl.x + br.x - w) / 2;
    let mut y = br.y + gap;

    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let mon = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let work = mi.rcWork;
            let min_x = work.left + margin;
            let max_x = (work.right - margin - w).max(min_x);
            x = x.clamp(min_x, max_x);
            if y + h > work.bottom - margin {
                y = (tl.y - gap - h).max(work.top + margin);
            }
        }
    }
    (x, y)
}

fn make_font(dpi: u32) -> HFONT {
    let px = (TEXT_DIP * dpi as f32 / 96.0).round() as i32;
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

unsafe extern "system" fn tip_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                PAINT.with(|p| {
                    let st = p.borrow();
                    let bg = CreateSolidBrush(COLORREF(st.bg));
                    FillRect(hdc, &rc, bg);
                    let _ = DeleteObject(bg.into());

                    let border = CreateSolidBrush(COLORREF(st.border));
                    FrameRect(hdc, &rc, border);
                    let _ = DeleteObject(border.into());

                    let prev = SelectObject(hdc, st.font.into());
                    SetBkMode(hdc, TRANSPARENT);
                    SetTextColor(hdc, COLORREF(st.fg));
                    let mut text_rc = RECT {
                        left: rc.left + 6,
                        top: rc.top,
                        right: rc.right - 6,
                        bottom: rc.bottom,
                    };
                    let mut wide: Vec<u16> = st.text.encode_utf16().collect();
                    let _ = DrawTextW(
                        hdc,
                        &mut wide,
                        &mut text_rc,
                        DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
                    );
                    SelectObject(hdc, prev);
                });
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
