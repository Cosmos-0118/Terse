//! Notification toasts: the cards a site's notifications appear in, bottom-right of the screen.
//!
//! A borderless, topmost, never-activating window that is not owned by the browser window, so
//! a notification still shows while the browser is minimized or in the background. It stacks up
//! to [`MAX_ROWS`] cards (newest on top), pauses their timers while the pointer is over it, and
//! tells the browser window (`WM_APP_TOAST`) when a card was clicked or went away.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Once;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow, PAINTSTRUCT,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCWSTR, w};

use crate::engine::favicon::Icon;
use crate::platform::gfx::{Align, Gfx, Rect, pt};
use crate::platform::wake::WM_APP_TOAST;
use crate::ui::{icons, theme};

const W: f32 = 360.0;
const ROW_H: f32 = 86.0;
const MARGIN: f32 = 16.0;
const MAX_ROWS: usize = 3;
const LIFETIME: Duration = Duration::from_secs(7);
const SLIDE: Duration = Duration::from_millis(180);
const SLIDE_PX: f32 = 22.0;
const TEXT_L: f32 = 64.0;
const TIMER_SLIDE: usize = 1;
const TIMER_EXPIRE: usize = 2;

static REGISTER_CLASS: Once = Once::new();

/// What a card shows.
pub struct ToastData {
    pub id: u64,
    pub title: String,
    pub body: String,
    /// Where it came from (host name).
    pub site: String,
    /// A newer notification with the same tag from the same site replaces this one.
    pub tag: String,
    pub icon: Option<(String, Rc<Icon>)>,
}

struct State {
    owner: HWND,
    gfx: Option<Gfx>,
    scale: f32,
    /// Newest first.
    rows: Vec<(ToastData, Instant)>,
    /// Row under the pointer, and whether it is on that row's close button.
    hovered: Option<(usize, bool)>,
    tracking: bool,
    slide_from: Option<Instant>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

pub struct ToastHost {
    hwnd: HWND,
}

impl ToastHost {
    pub unsafe fn new(owner: HWND, hinst: HINSTANCE, dpi: u32) -> Self {
        unsafe {
            REGISTER_CLASS.call_once(|| {
                let wc = WNDCLASSW {
                    style: CS_DROPSHADOW,
                    lpfnWndProc: Some(toast_proc),
                    hInstance: hinst,
                    hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
                    lpszClassName: w!("TerseToast"),
                    ..Default::default()
                };
                RegisterClassW(&wc);
            });
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("TerseToast"),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(hinst),
                None,
            )
            .unwrap_or_default();
            if !hwnd.0.is_null() {
                let pref = DWMWCP_ROUND.0;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    &pref as *const i32 as *const std::ffi::c_void,
                    size_of::<i32>() as u32,
                );
            }
            let gfx = if hwnd.0.is_null() { None } else { Gfx::new(hwnd, dpi).ok() };
            STATE.with(|cell| {
                *cell.borrow_mut() = Some(State {
                    owner,
                    gfx,
                    scale: dpi as f32 / 96.0,
                    rows: Vec::new(),
                    hovered: None,
                    tracking: false,
                    slide_from: None,
                });
            });
            Self { hwnd }
        }
    }

    pub fn set_dpi(&mut self, dpi: u32) {
        with_state(|st| {
            st.scale = dpi as f32 / 96.0;
            if let Some(g) = st.gfx.as_mut() {
                g.set_dpi(dpi);
            }
        });
    }

    /// Shows a card; returns the ids of cards it pushed out (replaced or over the limit).
    pub fn show(&mut self, data: ToastData) -> Vec<u64> {
        if self.hwnd.0.is_null() {
            return vec![data.id];
        }
        let hwnd = self.hwnd;
        with_state(|st| {
            let mut gone = Vec::new();
            if !data.tag.is_empty() {
                st.rows.retain(|(r, _)| {
                    let same = r.tag == data.tag && r.site == data.site;
                    if same {
                        gone.push(r.id);
                    }
                    !same
                });
            }
            let was_empty = st.rows.is_empty();
            st.rows.insert(0, (data, Instant::now()));
            while st.rows.len() > MAX_ROWS {
                if let Some((r, _)) = st.rows.pop() {
                    gone.push(r.id);
                }
            }
            if was_empty && crate::platform::animations_enabled() {
                st.slide_from = Some(Instant::now());
                unsafe {
                    SetTimer(Some(hwnd), TIMER_SLIDE, 15, None);
                }
            }
            unsafe {
                SetTimer(Some(hwnd), TIMER_EXPIRE, 250, None);
            }
            relayout(hwnd, st);
            gone
        })
        .unwrap_or_default()
    }

    /// The page withdrew the notification.
    pub fn close(&mut self, id: u64) {
        let hwnd = self.hwnd;
        with_state(|st| {
            st.rows.retain(|(r, _)| r.id != id);
            relayout(hwnd, st);
        });
    }
}

impl Drop for ToastHost {
    fn drop(&mut self) {
        STATE.with(|cell| *cell.borrow_mut() = None);
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|cell| {
        let mut guard = cell.try_borrow_mut().ok()?;
        guard.as_mut().map(f)
    })
}

/// Sizes and places the window for the current rows (bottom-right of the work area), or hides
/// it when there are none.
fn relayout(hwnd: HWND, st: &mut State) {
    unsafe {
        if st.rows.is_empty() {
            let _ = KillTimer(Some(hwnd), TIMER_SLIDE);
            let _ = KillTimer(Some(hwnd), TIMER_EXPIRE);
            st.slide_from = None;
            st.hovered = None;
            let _ = ShowWindow(hwnd, SW_HIDE);
            return;
        }
        let scale = st.scale;
        let w = (W * scale).round() as i32;
        let h = (st.rows.len() as f32 * ROW_H * scale).round() as i32;
        let mon = MonitorFromWindow(st.owner, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if GetMonitorInfoW(mon, &mut info).as_bool() {
            info.rcWork
        } else {
            RECT { left: 0, top: 0, right: 1280, bottom: 720 }
        };
        let mut slide = 0.0;
        if let Some(t0) = st.slide_from {
            let t = t0.elapsed().as_secs_f32() / SLIDE.as_secs_f32();
            if t >= 1.0 {
                st.slide_from = None;
                let _ = KillTimer(Some(hwnd), TIMER_SLIDE);
            } else {
                slide = (1.0 - t).powi(3) * SLIDE_PX * scale;
            }
        }
        let m = (MARGIN * scale).round() as i32;
        let x = work.right - m - w;
        let y = work.bottom - m - h + slide.round() as i32;
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        if let Some(g) = st.gfx.as_mut() {
            g.resize();
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Splits `s` into the part that fits `width` on one line and the rest, preferring a word
/// boundary.
fn split_fit(g: &mut Gfx, s: &str, size: f32, width: f32) -> (String, String) {
    if g.measure(s, size, false) <= width {
        return (s.to_string(), String::new());
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (1usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let prefix: String = chars[..mid].iter().collect();
        if g.measure(&prefix, size, false) <= width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut cut = lo;
    if let Some(sp) = chars[..cut].iter().rposition(|c| *c == ' ')
        && sp > cut / 2
    {
        cut = sp;
    }
    let head: String = chars[..cut].iter().collect();
    let tail: String = chars[cut..].iter().collect();
    (head.trim_end().to_string(), tail.trim_start().to_string())
}

fn close_rect(row_top: f32) -> Rect {
    Rect::center_size(pt(W - 22.0, row_top + 20.0), 22.0, 22.0)
}

fn paint(st: &mut State) {
    let hovered = st.hovered;
    let Some(g) = st.gfx.as_mut() else { return };
    if !g.begin() {
        return;
    }
    let h = st.rows.len() as f32 * ROW_H;
    g.clear(theme::card());
    for (i, (row, _)) in st.rows.iter().enumerate() {
        let top = i as f32 * ROW_H;
        let rr = Rect::xywh(0.0, top, W, ROW_H);
        let hover = hovered.is_some_and(|(hi, _)| hi == i);
        if hover {
            g.fill_rect(rr, 0.0, theme::button_hover());
        }
        if i > 0 {
            g.line(pt(14.0, top + 0.5), pt(W - 14.0, top + 0.5), theme::card_border(), 1.0);
        }

        // Avatar: the site's icon, or its first letter.
        let c = pt(14.0 + 18.0, top + 16.0 + 18.0);
        match &row.icon {
            Some((url, ic)) => {
                g.fill_circle(c, 18.0, theme::chip());
                g.image(url, ic.w, ic.h, &ic.rgba, Rect::center_size(c, 20.0, 20.0));
            }
            None => {
                g.fill_circle(c, 18.0, theme::accent().mul_alpha(0.18));
                let initial: String = row
                    .site
                    .chars()
                    .find(|ch| ch.is_alphanumeric())
                    .map(|ch| ch.to_uppercase().collect())
                    .unwrap_or_default();
                g.text_ex(
                    Rect::center_size(c, 36.0, 36.0),
                    &initial,
                    15.0,
                    theme::accent(),
                    Align::Center,
                    true,
                    false,
                );
            }
        }

        let text_w = W - TEXT_L - 34.0;
        let title = if row.title.is_empty() { &row.site } else { &row.title };
        g.text_ex(
            Rect::xywh(TEXT_L, top + 11.0, text_w, 20.0),
            title,
            13.5,
            theme::text(),
            Align::Left,
            true,
            true,
        );
        // Two lines of body at most; the second gives way to an ellipsis.
        let body: String = row
            .body
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(240)
            .collect();
        let body_w = W - TEXT_L - 16.0;
        let (l1, rest) = split_fit(g, &body, 12.5, body_w);
        g.text_ex(
            Rect::xywh(TEXT_L, top + 32.0, body_w, 17.0),
            &l1,
            12.5,
            theme::text_dim(),
            Align::Left,
            false,
            true,
        );
        if !rest.is_empty() {
            g.text_ex(
                Rect::xywh(TEXT_L, top + 49.0, body_w, 17.0),
                &rest,
                12.5,
                theme::text_dim(),
                Align::Left,
                false,
                true,
            );
        }
        g.text_ex(
            Rect::xywh(TEXT_L, top + 66.0, body_w, 15.0),
            &row.site,
            11.0,
            theme::text_faint(),
            Align::Left,
            false,
            true,
        );

        if hover {
            let cr = close_rect(top);
            if hovered.is_some_and(|(_, on_close)| on_close) {
                g.fill_circle(cr.center(), 11.0, theme::chip_hover());
            }
            icons::close(g, cr.center(), 9.0, theme::text_dim());
        }
    }
    g.stroke_rect(Rect::xywh(0.5, 0.5, W - 1.0, h - 1.0), 0.0, theme::card_border(), 1.0);
    g.end();
}

fn hit(st: &State, x: f32, y: f32) -> Option<(usize, bool)> {
    if x < 0.0 || y < 0.0 || x >= W {
        return None;
    }
    let i = (y / ROW_H) as usize;
    if i >= st.rows.len() {
        return None;
    }
    let r = close_rect(i as f32 * ROW_H);
    let on_close = x >= r.l && x <= r.r && y >= r.t && y <= r.b;
    Some((i, on_close))
}

fn lparam_xy(lp: LPARAM) -> (f32, f32) {
    (
        (lp.0 & 0xFFFF) as u16 as i16 as f32,
        ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as f32,
    )
}

unsafe extern "system" fn toast_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            // A toast must never take focus from what the user is typing.
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                with_state(paint);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = lparam_xy(lp);
                let changed = with_state(|st| {
                    if !st.tracking {
                        let mut t = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        let _ = TrackMouseEvent(&mut t);
                        st.tracking = true;
                    }
                    let now = hit(st, x / st.scale, y / st.scale);
                    let changed = now != st.hovered;
                    st.hovered = now;
                    changed
                })
                .unwrap_or(false);
                if changed {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                with_state(|st| {
                    st.tracking = false;
                    st.hovered = None;
                });
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_LBUTTONUP | WM_MBUTTONUP => {
                let (x, y) = lparam_xy(lp);
                let picked = with_state(|st| {
                    let (i, on_close) = hit(st, x / st.scale, y / st.scale)?;
                    let (row, _) = st.rows.remove(i);
                    st.hovered = None;
                    relayout(hwnd, st);
                    // The middle button and the close button only dismiss.
                    Some((row.id, !on_close && msg == WM_LBUTTONUP, st.owner))
                })
                .flatten();
                if let Some((id, clicked, owner)) = picked {
                    let _ = PostMessageW(
                        Some(owner),
                        WM_APP_TOAST,
                        WPARAM(id as usize),
                        LPARAM(if clicked { 0 } else { 1 }),
                    );
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_SLIDE => {
                with_state(|st| relayout(hwnd, st));
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_EXPIRE => {
                let expired = with_state(|st| {
                    if st.hovered.is_some() {
                        // Being read: keep every card up.
                        let now = Instant::now();
                        for (_, born) in &mut st.rows {
                            *born = now;
                        }
                        return Vec::new();
                    }
                    let mut gone = Vec::new();
                    st.rows.retain(|(r, born)| {
                        let old = born.elapsed() >= LIFETIME;
                        if old {
                            gone.push(r.id);
                        }
                        !old
                    });
                    if !gone.is_empty() {
                        relayout(hwnd, st);
                    }
                    gone.into_iter().map(|id| (id, st.owner)).collect::<Vec<_>>()
                })
                .unwrap_or_default();
                for (id, owner) in expired {
                    let _ = PostMessageW(Some(owner), WM_APP_TOAST, WPARAM(id as usize), LPARAM(1));
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;

    fn card(id: u64, tag: &str) -> ToastData {
        ToastData {
            id,
            title: format!("Message {id}"),
            body: "A fairly long message body that has to wrap onto a second line and then \
                   keep going far enough that it needs to be cut short with an ellipsis"
                .into(),
            site: "web.whatsapp.com".into(),
            tag: tag.into(),
            icon: None,
        }
    }

    #[test]
    fn stacks_replaces_and_paints() {
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
                unsafe { DefWindowProcW(h, m, w, l) }
            }
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: hinst,
                lpszClassName: w!("TerseToastTestOwner"),
                ..Default::default()
            });
            let owner = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("TerseToastTestOwner"),
                PCWSTR::null(),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                800,
                600,
                None,
                None,
                Some(hinst),
                None,
            )
            .unwrap();
            let mut toast = ToastHost::new(owner, hinst, 96);
            assert!(toast.show(card(1, "chat-a")).is_empty());
            assert!(toast.show(card(2, "chat-b")).is_empty());
            // Same chat again: the older card is replaced.
            assert_eq!(toast.show(card(3, "chat-a")), vec![1]);
            assert!(toast.show(card(4, "")).is_empty());
            // A fourth card pushes the oldest out.
            assert_eq!(toast.show(card(5, "")), vec![2]);
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            toast.close(3);
            toast.close(4);
            toast.close(5);
            drop(toast);
            let _ = DestroyWindow(owner);
        }
    }
}
