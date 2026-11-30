//! Native Win32 popup menus (`CreatePopupMenu` + `TrackPopupMenuEx`).
//!
//! Because native popup menus live in their own OS window, they float cleanly above WebView2
//! without airspace clipping and dismiss automatically when clicking outside or pressing Escape.

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING,
    SetForegroundWindow, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN,
    TrackPopupMenuEx,
};
use windows_core::{HSTRING, PCWSTR};

use crate::app::actions::{AppAction, ContextMenuEntry};
use crate::platform::gfx::Pt;

/// Show a modal Win32 popup menu anchored at `pos` (client DIPs) and return the chosen action.
/// Must be called while the global `SHELL` `RefCell` is NOT borrowed.
pub fn show_popup(
    hwnd: HWND,
    pos: Pt,
    scale: f32,
    entries: &[ContextMenuEntry],
) -> Option<AppAction> {
    if entries.is_empty() {
        return None;
    }
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return None;
        };
        let mut actions: Vec<&AppAction> = Vec::new();
        for entry in entries {
            match entry {
                ContextMenuEntry::Separator => {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
                ContextMenuEntry::Item {
                    label,
                    enabled,
                    checked,
                    action,
                } => {
                    // Escape `&` so page/bookmark titles never turn into menu mnemonics.
                    let escaped = label.replace('&', "&&");
                    let wide = HSTRING::from(escaped);
                    let id = actions.len() + 1;
                    actions.push(action);
                    let mut flags = MF_STRING;
                    if !enabled {
                        flags |= MF_GRAYED;
                    }
                    if *checked {
                        flags |= MF_CHECKED;
                    }
                    let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
                }
            }
        }
        let mut pt = POINT {
            x: (pos.x * scale).round() as i32,
            y: (pos.y * scale).round() as i32,
        };
        let _ = ClientToScreen(hwnd, &mut pt);
        let _ = SetForegroundWindow(hwnd);
        let flags = (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_TOPALIGN).0;
        let chosen = TrackPopupMenuEx(menu, flags, pt.x, pt.y, hwnd, None);
        let _ = DestroyMenu(menu);
        if chosen.0 > 0 {
            actions.get((chosen.0 - 1) as usize).map(|a| (*a).clone())
        } else {
            None
        }
    }
}
