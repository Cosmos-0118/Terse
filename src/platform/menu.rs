//! Native Win32 popup menus (`CreatePopupMenu` + `TrackPopupMenuEx`), owner-drawn in the active
//! theme so they match the chrome instead of the Windows light/dark scheme.
//!
//! Because native popup menus live in their own OS window, they float cleanly above WebView2
//! without airspace clipping and dismiss automatically when clicking outside or pressing Escape.
//! The owner window forwards `WM_MEASUREITEM` / `WM_DRAWITEM` to [`on_measure_item`] and
//! [`on_draw_item`].

use std::cell::RefCell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, FillRect, GetDC,
    GetStockObject, GetTextExtentPoint32W, HFONT, HGDIOBJ, NULL_PEN, PS_SOLID, Polyline,
    ReleaseDC, RoundRect, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, MENUINFO,
    MF_GRAYED, MF_OWNERDRAW, MF_SEPARATOR, MF_STRING, MIM_BACKGROUND, SetForegroundWindow,
    SetMenuInfo, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN, TrackPopupMenuEx,
};
use windows_core::{PCSTR, PCWSTR, w};

use crate::app::actions::{AppAction, ContextMenuEntry};
use crate::platform::edit_box::make_font;
use crate::platform::gfx::Pt;
use crate::ui::theme;

const ITEM_H: f32 = 30.0;
const SEPARATOR_H: f32 = 9.0;
const PAD_L: f32 = 14.0;
const PAD_R: f32 = 28.0;
const CHECK_COL: f32 = 24.0;
const HILITE_INSET_X: f32 = 4.0;
const HILITE_INSET_Y: f32 = 1.0;
const HILITE_RADIUS: f32 = 6.0;

const ODT_MENU: u32 = 1;
const ODS_SELECTED: u32 = 0x0001;
const ODS_GRAYED: u32 = 0x0002;

/// One row of an owner-drawn menu.
pub enum Row {
    Separator,
    Item {
        label: String,
        enabled: bool,
        checked: bool,
    },
}

/// Per-row data the owner-draw messages read back through `itemData`.
struct Entry {
    label: Vec<u16>,
    separator: bool,
    checked: bool,
}

/// Look shared by every row of the menu currently on screen.
struct Style {
    font: HFONT,
    scale: f32,
    has_check: bool,
}

thread_local! {
    static STYLE: RefCell<Option<Style>> = const { RefCell::new(None) };
}

/// Show a modal Win32 popup menu anchored at `pos` (client DIPs) and return the chosen action.
/// Must be called while the global `SHELL` `RefCell` is NOT borrowed.
pub fn show_popup(
    hwnd: HWND,
    pos: Pt,
    scale: f32,
    entries: &[ContextMenuEntry],
) -> Option<AppAction> {
    let mut actions: Vec<&AppAction> = Vec::new();
    let rows: Vec<Row> = entries
        .iter()
        .map(|entry| match entry {
            ContextMenuEntry::Separator => Row::Separator,
            ContextMenuEntry::Item {
                label,
                enabled,
                checked,
                action,
            } => {
                actions.push(action);
                Row::Item {
                    label: label.clone(),
                    enabled: *enabled,
                    checked: *checked,
                }
            }
        })
        .collect();
    let mut pt = POINT {
        x: (pos.x * scale).round() as i32,
        y: (pos.y * scale).round() as i32,
    };
    unsafe {
        let _ = ClientToScreen(hwnd, &mut pt);
    }
    let chosen = track(hwnd, pt, &rows)?;
    // `chosen` indexes `rows`; map it back to the item's position among the actions.
    let item_idx = rows[..chosen]
        .iter()
        .filter(|r| matches!(r, Row::Item { .. }))
        .count();
    actions.get(item_idx).map(|a| (*a).clone())
}

/// Track an owner-drawn menu at `screen` and return the index (into `rows`) of the chosen item.
/// `owner` must forward `WM_MEASUREITEM` / `WM_DRAWITEM` to this module.
pub fn track(owner: HWND, screen: POINT, rows: &[Row]) -> Option<usize> {
    if rows.is_empty() {
        return None;
    }
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return None;
        };
        let dpi = GetDpiForWindow(owner).max(96);
        let scale = dpi as f32 / 96.0;
        let font = make_font(dpi);
        let has_check = rows
            .iter()
            .any(|r| matches!(r, Row::Item { checked: true, .. }));
        STYLE.with(|s| {
            *s.borrow_mut() = Some(Style {
                font,
                scale,
                has_check,
            })
        });

        // Boxed so each pointer handed to the menu as `itemData` stays put until it is closed.
        let entries: Vec<Box<Entry>> = rows
            .iter()
            .map(|row| {
                Box::new(match row {
                    Row::Separator => Entry {
                        label: Vec::new(),
                        separator: true,
                        checked: false,
                    },
                    Row::Item { label, checked, .. } => Entry {
                        label: label.encode_utf16().collect(),
                        separator: false,
                        checked: *checked,
                    },
                })
            })
            .collect();
        for (i, (row, entry)) in rows.iter().zip(&entries).enumerate() {
            let data = PCWSTR(&**entry as *const Entry as *const u16);
            let id = i + 1;
            match row {
                Row::Separator => {
                    let _ = AppendMenuW(menu, MF_OWNERDRAW | MF_SEPARATOR, id, data);
                }
                Row::Item { enabled, .. } => {
                    let mut flags = MF_OWNERDRAW | MF_STRING;
                    if !enabled {
                        flags |= MF_GRAYED;
                    }
                    let _ = AppendMenuW(menu, flags, id, data);
                }
            }
        }

        // The padding around the rows is painted by the system with this brush.
        let bg = CreateSolidBrush(COLORREF(theme::card().colorref()));
        let info = MENUINFO {
            cbSize: size_of::<MENUINFO>() as u32,
            fMask: MIM_BACKGROUND,
            hbrBack: bg,
            ..Default::default()
        };
        let _ = SetMenuInfo(menu, &info);
        apply_system_scheme(theme::is_dark());

        let _ = SetForegroundWindow(owner);
        let flags = (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_TOPALIGN).0;
        let chosen = TrackPopupMenuEx(menu, flags, screen.x, screen.y, owner, None);
        let _ = DestroyMenu(menu);
        let _ = DeleteObject(HGDIOBJ(bg.0));
        let _ = DeleteObject(HGDIOBJ(font.0));
        STYLE.with(|s| *s.borrow_mut() = None);
        drop(entries);

        let idx = chosen.0 as usize;
        (idx > 0 && idx <= rows.len() && matches!(rows[idx - 1], Row::Item { .. }))
            .then(|| idx - 1)
    }
}

/// Answer `WM_MEASUREITEM` for a menu row; `None` when the message is not for one of ours.
pub fn on_measure_item(owner: HWND, lp: LPARAM) -> Option<LRESULT> {
    unsafe {
        let mis = (lp.0 as *mut MEASUREITEMSTRUCT).as_mut()?;
        if mis.CtlType.0 != ODT_MENU {
            return None;
        }
        let entry = (mis.itemData as *const Entry).as_ref()?;
        STYLE.with(|s| {
            let s = s.borrow();
            let style = s.as_ref()?;
            if entry.separator {
                mis.itemHeight = (SEPARATOR_H * style.scale).round() as u32;
                mis.itemWidth = 1;
                return Some(LRESULT(1));
            }
            let mut text_w = 0;
            let dc = GetDC(Some(owner));
            if !dc.is_invalid() {
                let old = SelectObject(dc, HGDIOBJ(style.font.0));
                let mut size = Default::default();
                if GetTextExtentPoint32W(dc, &entry.label, &mut size).as_bool() {
                    text_w = size.cx;
                }
                SelectObject(dc, old);
                ReleaseDC(Some(owner), dc);
            }
            let check = if style.has_check { CHECK_COL } else { 0.0 };
            mis.itemHeight = (ITEM_H * style.scale).round() as u32;
            mis.itemWidth = text_w as u32 + ((PAD_L + check + PAD_R) * style.scale).round() as u32;
            Some(LRESULT(1))
        })
    }
}

/// Answer `WM_DRAWITEM` for a menu row; `None` when the message is not for one of ours.
pub fn on_draw_item(lp: LPARAM) -> Option<LRESULT> {
    unsafe {
        let dis = (lp.0 as *const DRAWITEMSTRUCT).as_ref()?;
        if dis.CtlType.0 != ODT_MENU {
            return None;
        }
        let entry = (dis.itemData as *const Entry).as_ref()?;
        STYLE.with(|s| {
            let s = s.borrow();
            let style = s.as_ref()?;
            paint(dis, entry, style);
            Some(LRESULT(1))
        })
    }
}

unsafe fn paint(dis: &DRAWITEMSTRUCT, entry: &Entry, style: &Style) {
    unsafe {
        let hdc = dis.hDC;
        let rc = dis.rcItem;
        let scale = style.scale;
        let px = |v: f32| (v * scale).round() as i32;
        let selected = dis.itemState.0 & ODS_SELECTED != 0;
        let grayed = dis.itemState.0 & ODS_GRAYED != 0;

        let bg = CreateSolidBrush(COLORREF(theme::card().colorref()));
        FillRect(hdc, &rc, bg);
        let _ = DeleteObject(HGDIOBJ(bg.0));

        if entry.separator {
            let y = (rc.top + rc.bottom) / 2;
            let line = RECT {
                left: rc.left + px(10.0),
                right: rc.right - px(10.0),
                top: y,
                bottom: y + px(1.0).max(1),
            };
            let brush = CreateSolidBrush(COLORREF(theme::divider().colorref()));
            FillRect(hdc, &line, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            return;
        }

        if selected && !grayed {
            let brush = CreateSolidBrush(COLORREF(
                theme::card().lerp(theme::text(), 0.10).colorref(),
            ));
            let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
            let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
            let r = px(HILITE_RADIUS) * 2;
            let _ = RoundRect(
                hdc,
                rc.left + px(HILITE_INSET_X),
                rc.top + px(HILITE_INSET_Y),
                rc.right - px(HILITE_INSET_X) + 1,
                rc.bottom - px(HILITE_INSET_Y) + 1,
                r,
                r,
            );
            SelectObject(hdc, old_pen);
            SelectObject(hdc, old_brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
        }

        let color = if grayed {
            theme::text_faint()
        } else {
            theme::text()
        };

        if entry.checked {
            let pen = CreatePen(PS_SOLID, px(1.6).max(1), COLORREF(theme::accent().colorref()));
            let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
            let cx = rc.left + px(PAD_L) + px(5.0);
            let cy = (rc.top + rc.bottom) / 2;
            let pts = [
                POINT { x: cx - px(4.0), y: cy },
                POINT { x: cx - px(1.0), y: cy + px(3.0) },
                POINT { x: cx + px(4.5), y: cy - px(3.5) },
            ];
            let _ = Polyline(hdc, &pts);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }

        let old_font = SelectObject(hdc, HGDIOBJ(style.font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(color.colorref()));
        let check = if style.has_check { CHECK_COL } else { 0.0 };
        let mut text_rc = RECT {
            left: rc.left + px(PAD_L + check),
            right: rc.right - px(PAD_R * 0.4),
            top: rc.top,
            bottom: rc.bottom,
        };
        let mut label = entry.label.clone();
        DrawTextW(
            hdc,
            &mut label,
            &mut text_rc,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(hdc, old_font);
    }
}

/// Tell uxtheme to render menu chrome (border, shadow) in the same light / dark mode as the
/// theme, via the undocumented `SetPreferredAppMode` / `FlushMenuThemes` exports. Best effort:
/// when they are missing the menu keeps the system look around the owner-drawn rows.
fn apply_system_scheme(dark: bool) {
    type SetPreferredAppMode = unsafe extern "system" fn(i32) -> i32;
    type FlushMenuThemes = unsafe extern "system" fn();
    unsafe {
        let Ok(lib) = LoadLibraryW(w!("uxtheme.dll")) else {
            return;
        };
        let ordinal = |n: usize| GetProcAddress(lib, PCSTR(n as *const u8));
        if let Some(set) = ordinal(135) {
            let set: SetPreferredAppMode = std::mem::transmute(set);
            // 2 = ForceDark, 3 = ForceLight.
            set(if dark { 2 } else { 3 });
        }
        if let Some(flush) = ordinal(136) {
            let flush: FlushMenuThemes = std::mem::transmute(flush);
            flush();
        }
    }
}
