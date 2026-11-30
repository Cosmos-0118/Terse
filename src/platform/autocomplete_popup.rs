//! Native Direct2D floating autocomplete dropdown owned by the main window.
//!
//! Because WebView2 renders in a child HWND directly below the toolbar, drawing the
//! dropdown onto the main window would be clipped by the web view. Hosting it in an owned
//! `WS_POPUP` window with `WS_EX_NOACTIVATE` and `MA_NOACTIVATE` lets it float crisply
//! over both chrome and web content while keeping keyboard focus locked in the address bar.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Once;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, GetMonitorInfoW, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, PAINTSTRUCT, UpdateWindow,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_MENU,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCWSTR, w};

use crate::engine::favicon::{FaviconCache, Icon};
use crate::model::autocomplete::{Suggestion, SuggestionKind};
use crate::platform::gfx::{Align, Gfx, Rect, pt};
use crate::platform::wake::{WM_APP_EDIT_NAV, WM_APP_OMNI_CLICK};
use crate::ui::{icons, theme};

const PAD_X: f32 = 6.0;
const PAD_Y: f32 = 6.0;
const SCOPE_H: f32 = 28.0;
const ROW_H: f32 = 40.0;
const FOOTER_H: f32 = 26.0;
const MIN_W: f32 = 380.0;
const GAP_Y: f32 = 4.0;
const REMOVE_SZ: f32 = 22.0;

static REGISTER_CLASS: Once = Once::new();

#[derive(Clone)]
struct PopupRow {
    suggestion: Suggestion,
    icon: Option<Rc<Icon>>,
}

struct PopupState {
    owner: HWND,
    gfx: Option<Gfx>,
    scale: f32,
    width_dip: f32,
    height_dip: f32,
    scope_badge: Option<String>,
    rows: Vec<PopupRow>,
    selected: Option<usize>,
    hovered: Option<usize>,
    hovered_remove: bool,
    tracking_mouse: bool,
}

impl PopupState {
    fn rows_top(&self) -> f32 {
        PAD_Y + if self.scope_badge.is_some() { SCOPE_H } else { 0.0 }
    }

    fn row_rect(&self, idx: usize) -> Rect {
        let y = self.rows_top() + idx as f32 * ROW_H;
        Rect::xywh(PAD_X, y, (self.width_dip - PAD_X * 2.0).max(1.0), ROW_H)
    }

    fn remove_rect(&self, idx: usize) -> Rect {
        let r = self.row_rect(idx);
        Rect::center_size(pt(r.r - 16.0, r.center().y), REMOVE_SZ, REMOVE_SZ)
    }

    fn hit_test(&self, x_dip: f32, y_dip: f32) -> (Option<usize>, bool) {
        let top = self.rows_top();
        if y_dip < top || self.rows.is_empty() {
            return (None, false);
        }
        let idx = ((y_dip - top) / ROW_H) as usize;
        if idx >= self.rows.len() {
            return (None, false);
        }
        let r = self.row_rect(idx);
        if x_dip < r.l || x_dip > r.r {
            return (None, false);
        }
        let on_remove = self.rows[idx].suggestion.removable_url.is_some()
            && self.remove_rect(idx).contains(pt(x_dip, y_dip));
        (Some(idx), on_remove)
    }

    fn paint(&mut self) {
        let rows_top = self.rows_top();
        let Some(ref mut g) = self.gfx else {
            return;
        };
        if !g.begin() {
            return;
        }
        let (w, h) = (self.width_dip, self.height_dip);
        let full = Rect::xywh(0.0, 0.0, w, h);

        let bg = theme::card();
        let border = theme::card_border();
        g.clear(bg);
        g.fill_rect(full, 0.0, bg);

        // Optional scope chip strip at the top (* Bookmarks, ^ History, % Open tabs, > Commands, !bang).
        if let Some(ref scope) = self.scope_badge {
            let chip_w = (g.measure(scope, 11.5, true) + 18.0).max(58.0);
            let chip = Rect::xywh(PAD_X + 6.0, PAD_Y + 3.0, chip_w, 21.0);
            let accent = theme::accent();
            g.fill_rect(chip, 10.5, accent.mul_alpha(0.18));
            g.stroke_rect(chip, 10.5, accent.mul_alpha(0.45), 1.0);
            g.text_ex(chip, scope, 11.5, accent, Align::Center, true, true);

            let hint_r = Rect::ltrb(chip.r + 10.0, PAD_Y, w - PAD_X - 8.0, PAD_Y + SCOPE_H - 2.0);
            g.text_ex(
                hint_r,
                "Filtered results · Backspace to exit",
                11.5,
                theme::text_faint(),
                Align::Left,
                false,
                true,
            );
        }

        for (i, row) in self.rows.iter().enumerate() {
            let s = &row.suggestion;
            let rr = Rect::xywh(PAD_X, rows_top + i as f32 * ROW_H, (w - PAD_X * 2.0).max(1.0), ROW_H);
            let is_sel = self.selected == Some(i);
            let is_hov = self.hovered == Some(i);

            if is_sel {
                let sel_bg = theme::accent().mul_alpha(if theme::is_dark() { 0.16 } else { 0.12 });
                g.fill_rect(rr, 8.0, sel_bg);
                // Crisp vertical accent pill on the left of the active row.
                let bar = Rect::xywh(rr.l + 2.0, rr.t + 9.0, 3.0, rr.h() - 18.0);
                g.fill_rect(bar, 1.5, theme::accent());
            } else if is_hov {
                g.fill_rect(rr, 8.0, theme::button_hover());
            }

            // Left icon (16×16 favicon or crisp vector icon).
            let icon_c = pt(rr.l + 22.0, rr.center().y);
            if let (Some(url), Some(ic)) = (s.favicon_url.as_deref(), row.icon.as_ref()) {
                g.image(url, ic.w, ic.h, &ic.rgba, Rect::center_size(icon_c, 16.0, 16.0));
            } else {
                draw_kind_icon(g, &s.kind, icon_c, is_sel);
            }

            // Right-side widgets (measured right-to-left): hover `×` remove button, then pill badge.
            let mut right_edge = rr.r - 10.0;

            let show_remove = s.removable_url.is_some() && (is_hov || is_sel);
            if show_remove {
                let rm = Rect::center_size(pt(rr.r - 16.0, rr.center().y), REMOVE_SZ, REMOVE_SZ);
                if is_hov && self.hovered_remove {
                    g.fill_circle(rm.center(), 11.0, theme::chip_hover());
                }
                let col = if is_hov && self.hovered_remove {
                    theme::text()
                } else {
                    theme::text_dim()
                };
                icons::close(g, rm.center(), 9.0, col);
                right_edge = rm.l - 6.0;
            }

            if let Some(ref badge) = s.badge {
                let bw = (g.measure(badge, 11.0, true) + 14.0).clamp(44.0, 116.0);
                let br = Rect::xywh(right_edge - bw, rr.center().y - 10.5, bw, 21.0);
                let (pill_bg, pill_fg) = match s.kind {
                    SuggestionKind::OpenTab { .. } => (
                        theme::accent().mul_alpha(if theme::is_dark() { 0.20 } else { 0.14 }),
                        theme::accent(),
                    ),
                    SuggestionKind::Calculator { .. } => (
                        theme::success().mul_alpha(if theme::is_dark() { 0.20 } else { 0.14 }),
                        theme::success(),
                    ),
                    SuggestionKind::Bookmark => (
                        theme::accent().mul_alpha(0.14),
                        theme::accent(),
                    ),
                    _ => (theme::chip(), theme::text_dim()),
                };
                g.fill_rect(br, 10.5, pill_bg);
                g.text_ex(br, badge, 11.0, pill_fg, Align::Center, true, true);
                right_edge = br.l - 8.0;
            }

            // Text area: primary (with bold match highlights) + subtle separator + secondary.
            let text_l = rr.l + 42.0;
            let avail = (right_edge - text_l).max(20.0);

            let primary_col = match s.kind {
                SuggestionKind::Calculator { .. } => theme::success(),
                _ => theme::text(),
            };
            let secondary_col = match s.kind {
                SuggestionKind::History
                | SuggestionKind::Bookmark
                | SuggestionKind::OpenTab { .. }
                | SuggestionKind::InternalPage => theme::accent().mul_alpha(0.88),
                _ => theme::text_dim(),
            };

            if s.secondary.is_empty() {
                let pr = Rect::ltrb(text_l, rr.t, right_edge, rr.b);
                g.text_highlighted(pr, &s.primary, 13.5, primary_col, &s.primary_highlights, true);
            } else {
                let p_natural = g.measure(&s.primary, 13.5, true) + 4.0;
                let max_primary = if avail > 240.0 {
                    (avail * 0.56).max(130.0)
                } else {
                    avail * 0.65
                };
                let pw = p_natural.min(max_primary).min(avail);
                let pr = Rect::ltrb(text_l, rr.t, text_l + pw, rr.b);
                g.text_highlighted(pr, &s.primary, 13.5, primary_col, &s.primary_highlights, true);

                let sep_l = pr.r + 6.0;
                if right_edge - sep_l > 48.0 {
                    let sep_r = Rect::ltrb(sep_l, rr.t, sep_l + 10.0, rr.b);
                    g.text_ex(sep_r, "—", 12.0, theme::text_faint(), Align::Center, false, false);
                    let sr = Rect::ltrb(sep_r.r + 6.0, rr.t, right_edge, rr.b);
                    g.text_highlighted(
                        sr,
                        &s.secondary,
                        12.5,
                        secondary_col,
                        &s.secondary_highlights,
                        true,
                    );
                }
            }
        }

        // Subtle footer shortcut legend.
        let fy = h - FOOTER_H;
        g.line(pt(0.0, fy + 0.5), pt(w, fy + 0.5), theme::divider(), 1.0);
        let hint = if w >= 560.0 {
            "↑↓ Navigate  ·  Enter Open  ·  Alt+Enter New tab  ·  Shift+Del Remove  ·  * ^ % > Filters"
        } else if w >= 410.0 {
            "↑↓ Navigate  ·  Alt+Enter New tab  ·  Shift+Del Remove  ·  * ^ % >"
        } else {
            "↑↓ Navigate  ·  Alt+Enter New tab  ·  * ^ % >"
        };
        g.text_ex(
            Rect::ltrb(PAD_X + 8.0, fy, w - PAD_X - 8.0, h),
            hint,
            11.0,
            theme::text_faint(),
            Align::Left,
            false,
            true,
        );

        // Crisp 1px outer frame border (matches Terse cards & tooltips).
        g.stroke_rect(Rect::xywh(0.5, 0.5, w - 1.0, h - 1.0), 0.0, border, 1.0);
        g.end();
    }
}

fn draw_kind_icon(g: &mut Gfx, kind: &SuggestionKind, c: crate::platform::gfx::Pt, selected: bool) {
    let dim = if selected { theme::text() } else { theme::text_dim() };
    match kind {
        SuggestionKind::Search | SuggestionKind::BangSearch { .. } => {
            icons::search(g, c, 13.5, dim);
        }
        SuggestionKind::History => {
            icons::clock(g, c, 13.5, dim);
        }
        SuggestionKind::Bookmark => {
            icons::star(g, c, 13.5, theme::accent(), true);
        }
        SuggestionKind::OpenTab { .. } => {
            icons::arrow_right(g, c, 13.5, theme::accent());
        }
        SuggestionKind::Calculator { .. } => {
            g.fill_circle(c, 9.0, theme::success().mul_alpha(0.18));
            g.text_ex(
                Rect::center_size(c, 18.0, 18.0),
                "=",
                13.0,
                theme::success(),
                Align::Center,
                true,
                false,
            );
        }
        SuggestionKind::Action(_) => {
            icons::activity(g, c, 13.5, theme::accent());
        }
        SuggestionKind::InternalPage => {
            icons::gear(g, c, 13.0, dim);
        }
        SuggestionKind::Navigate => {
            icons::search(g, c, 13.5, dim);
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<PopupState>> = const { RefCell::new(None) };
}

pub struct AutocompletePopup {
    hwnd: HWND,
    visible: bool,
    last_rect: RECT,
}

impl AutocompletePopup {
    pub unsafe fn new(owner: HWND, hinst: HINSTANCE, dpi: u32) -> Self {
        unsafe {
            REGISTER_CLASS.call_once(|| {
                let wc = WNDCLASSW {
                    style: CS_DROPSHADOW,
                    lpfnWndProc: Some(popup_proc),
                    hInstance: hinst,
                    hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
                    lpszClassName: w!("TerseAutocomplete"),
                    ..Default::default()
                };
                RegisterClassW(&wc);
            });
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("TerseAutocomplete"),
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
                let pref = DWMWCP_ROUND.0;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    &pref as *const i32 as *const std::ffi::c_void,
                    size_of::<i32>() as u32,
                );
            }

            let gfx = if !hwnd.0.is_null() {
                Gfx::new(hwnd, dpi).ok()
            } else {
                None
            };

            STATE.with(|cell| {
                *cell.borrow_mut() = Some(PopupState {
                    owner,
                    gfx,
                    scale: dpi as f32 / 96.0,
                    width_dip: MIN_W,
                    height_dip: 100.0,
                    scope_badge: None,
                    rows: Vec::new(),
                    selected: None,
                    hovered: None,
                    hovered_remove: false,
                    tracking_mouse: false,
                });
            });

            Self {
                hwnd,
                visible: false,
                last_rect: RECT::default(),
            }
        }
    }

    pub fn set_dpi(&mut self, dpi: u32) {
        STATE.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut()
                && let Some(st) = guard.as_mut()
            {
                st.scale = dpi as f32 / 96.0;
                if let Some(ref mut g) = st.gfx {
                    g.set_dpi(dpi);
                }
            }
        });
    }

    pub fn hide(&mut self) {
        if !self.visible {
            return;
        }
        self.visible = false;
        self.last_rect = RECT::default();
        STATE.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut()
                && let Some(st) = guard.as_mut()
            {
                st.hovered = None;
                st.hovered_remove = false;
                st.tracking_mouse = false;
            }
        });
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }
    /// Synchronize dropdown rows, selection, favicons, and position beneath `bar_rect`.
    #[allow(clippy::too_many_arguments)]
    pub fn sync(
        &mut self,
        owner: HWND,
        bar_rect: Rect,
        scale: f32,
        scope_badge: Option<&str>,
        items: &[Suggestion],
        selected: Option<usize>,
        favicons: &mut FaviconCache,
    ) {
        if self.hwnd.0.is_null() || items.is_empty() || bar_rect.w() <= 10.0 {
            self.hide();
            return;
        }

        let width_dip = bar_rect.w().max(MIN_W);
        let scope_h = if scope_badge.is_some() { SCOPE_H } else { 0.0 };
        let height_dip = PAD_Y * 2.0 + scope_h + items.len() as f32 * ROW_H + FOOTER_H;

        let rows: Vec<PopupRow> = items
            .iter()
            .map(|s| {
                let icon = s.favicon_url.as_deref().and_then(|u| favicons.get(u));
                PopupRow {
                    suggestion: s.clone(),
                    icon,
                }
            })
            .collect();

        // Anchor directly below the address bar pill, clamped to the current monitor's work area.
        let mut anchor = POINT {
            x: (bar_rect.l * scale).round() as i32,
            y: ((bar_rect.b + GAP_Y) * scale).round() as i32,
        };
        unsafe {
            let _ = ClientToScreen(owner, &mut anchor);
        }
        let w_px = (width_dip * scale).round() as i32;
        let h_px = (height_dip * scale).round() as i32;
        let (x, y) = clamp_to_monitor(owner, anchor.x, anchor.y, w_px, h_px);
        let next_rect = RECT {
            left: x,
            top: y,
            right: x + w_px,
            bottom: y + h_px,
        };
        let rect_changed = next_rect.left != self.last_rect.left
            || next_rect.top != self.last_rect.top
            || next_rect.right != self.last_rect.right
            || next_rect.bottom != self.last_rect.bottom;
        STATE.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut()
                && let Some(st) = guard.as_mut()
            {
                st.scale = scale;
                st.width_dip = width_dip;
                st.height_dip = height_dip;
                st.scope_badge = scope_badge.map(str::to_string);
                st.rows = rows;
                st.selected = selected;
                if st.hovered.is_some_and(|h| h >= st.rows.len()) {
                    st.hovered = None;
                    st.hovered_remove = false;
                }
            }
        });
        unsafe {
            if !self.visible || rect_changed {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOP),
                    x,
                    y,
                    w_px,
                    h_px,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                self.last_rect = next_rect;
                self.visible = true;
                STATE.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                        && let Some(ref mut g) = st.gfx
                    {
                        g.resize();
                    }
                });
            }
            let _ = InvalidateRect(Some(self.hwnd), None, false);
            let _ = UpdateWindow(self.hwnd);
        }
    }
}

impl Drop for AutocompletePopup {
    fn drop(&mut self) {
        STATE.with(|cell| {
            *cell.borrow_mut() = None;
        });
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

fn clamp_to_monitor(owner: HWND, mut x: i32, mut y: i32, w: i32, h: i32) -> (i32, i32) {
    unsafe {
        let mon = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut info).as_bool() {
            let work = info.rcWork;
            if x + w > work.right - 8 {
                x = (work.right - 8 - w).max(work.left + 8);
            }
            if x < work.left + 8 {
                x = work.left + 8;
            }
            if y + h > work.bottom - 8 {
                y = (work.bottom - 8 - h).max(work.top + 8);
            }
        }
    }
    (x, y)
}

unsafe extern "system" fn popup_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            // Critical: never steal keyboard focus from the address bar EDIT control.
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                STATE.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                    {
                        st.paint();
                    }
                });
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let x = (lp.0 & 0xFFFF) as u16 as i16 as f32;
                let y = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
                let changed = STATE.with(|cell| {
                    let Ok(mut guard) = cell.try_borrow_mut() else {
                        return false;
                    };
                    let Some(st) = guard.as_mut() else {
                        return false;
                    };
                    if !st.tracking_mouse {
                        let mut t = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        let _ = TrackMouseEvent(&mut t);
                        st.tracking_mouse = true;
                    }
                    let (row, rm) = st.hit_test(x / st.scale, y / st.scale);
                    if st.hovered != row || st.hovered_remove != rm {
                        st.hovered = row;
                        st.hovered_remove = rm;
                        true
                    } else {
                        false
                    }
                });
                if changed {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                STATE.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                    {
                        st.tracking_mouse = false;
                        st.hovered = None;
                        st.hovered_remove = false;
                    }
                });
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let x = (lp.0 & 0xFFFF) as u16 as i16 as f32;
                let y = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
                let alt_down = GetKeyState(VK_MENU.0 as i32) < 0;
                STATE.with(|cell| {
                    if let Ok(guard) = cell.try_borrow()
                        && let Some(st) = guard.as_ref()
                    {
                        let (row, on_remove) = st.hit_test(x / st.scale, y / st.scale);
                        if let Some(idx) = row {
                            let mode = if on_remove {
                                2
                            } else if alt_down {
                                1
                            } else {
                                0
                            };
                            let _ = PostMessageW(
                                Some(st.owner),
                                WM_APP_OMNI_CLICK,
                                WPARAM(idx),
                                LPARAM(mode),
                            );
                        }
                    }
                });
                LRESULT(0)
            }
            WM_MBUTTONUP => {
                let x = (lp.0 & 0xFFFF) as u16 as i16 as f32;
                let y = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
                STATE.with(|cell| {
                    if let Ok(guard) = cell.try_borrow()
                        && let Some(st) = guard.as_ref()
                    {
                        let (row, _) = st.hit_test(x / st.scale, y / st.scale);
                        if let Some(idx) = row {
                            let _ = PostMessageW(
                                Some(st.owner),
                                WM_APP_OMNI_CLICK,
                                WPARAM(idx),
                                LPARAM(1), // middle-click -> open in new tab!
                            );
                        }
                    }
                });
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16;
                let dir = if delta < 0 { 1usize } else { 2usize };
                STATE.with(|cell| {
                    if let Ok(guard) = cell.try_borrow()
                        && let Some(st) = guard.as_ref()
                    {
                        let _ = PostMessageW(
                            Some(st.owner),
                            WM_APP_EDIT_NAV,
                            WPARAM(dir),
                            LPARAM(0),
                        );
                    }
                });
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::autocomplete::AutocompleteIndex;
    use crate::model::settings::AutocompleteSettings;
    use crate::model::bookmarks::Bookmarks;
    use crate::model::history::History;
    use crate::model::session::Session;
    use crate::model::settings::SearchEngine;
    use crate::platform::edit_box::{allow_inline_autofill, caret_at_end, create_edit};
    use crate::platform::wake::Waker;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;

    #[test]
    fn popup_show_and_paint_does_not_crash() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            unsafe extern "system" fn test_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
                unsafe { DefWindowProcW(h, m, w, l) }
            }
            let wc = WNDCLASSW {
                lpfnWndProc: Some(test_proc),
                hInstance: hinst,
                lpszClassName: w!("TerseAcTestOwner"),
                ..Default::default()
            };
            RegisterClassW(&wc);
            let owner = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("TerseAcTestOwner"),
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
            let (edit, font) = create_edit(owner, hinst, 96);
            let _ = SendMessageW(edit, WM_CHAR, Some(WPARAM('g' as usize)), Some(LPARAM(0)));
            let _ = allow_inline_autofill();
            let _ = caret_at_end(edit);

            let mut popup = AutocompletePopup::new(owner, hinst, 96);
            let mut fav = FaviconCache::new(rt.handle().clone(), Waker(owner.0 as isize));

            let mut hist = History::default();
            hist.record("https://github.com/rust-lang/rust", 1_700_000_000);
            hist.set_title("https://github.com/rust-lang/rust", "GitHub — rust-lang/rust");
            let mut idx = AutocompleteIndex::new();
            idx.rebuild(&hist, &Bookmarks::default(), &Session::default(), &[], 1_700_000_010);
            let res = idx.query(
                "git",
                SearchEngine::Google,
                &AutocompleteSettings::default(),
                &[],
                0,
                &["github".into()],
                true,
            );

            popup.sync(
                owner,
                Rect::xywh(120.0, 44.0, 520.0, 34.0),
                1.0,
                res.scope_badge.as_deref(),
                &res.items,
                Some(0),
                &mut fav,
            );
            popup.hide();
            drop(popup);
            let _ = DestroyWindow(edit);
            let _ = windows::Win32::Graphics::Gdi::DeleteObject(font.into());
            let _ = DestroyWindow(owner);
        }
    }
}
