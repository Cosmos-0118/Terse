//! Cross-thread "wake the UI" signal: posts a private message to the main window.

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_APP_WAKE: u32 = WM_APP + 1;
/// Address-bar edit control events (posted so they never re-enter the window procedure).
pub const WM_APP_EDIT_ENTER: u32 = WM_APP + 2;
pub const WM_APP_EDIT_ESC: u32 = WM_APP + 3;
pub const WM_APP_EDIT_BLUR: u32 = WM_APP + 4;
/// `wparam` = virtual key, `lparam` = modifier bits (1 ctrl, 2 shift, 4 alt).
pub const WM_APP_KEY: u32 = WM_APP + 5;
/// Posted on each DWM vblank while an animation is active (higher priority than `WM_TIMER`/`WM_PAINT`).
pub const WM_APP_ANIM: u32 = WM_APP + 6;
/// Show a queued native Win32 popup menu outside the `SHELL` borrow.
pub const WM_APP_MENU: u32 = WM_APP + 7;
/// Address-bar autocomplete keyboard navigation (`wparam`: 1=Down, 2=Up, 3=Tab, 4=ShiftTab, 5=ShiftDel).
pub const WM_APP_EDIT_NAV: u32 = WM_APP + 8;
/// Autocomplete popup row click (`wparam` = row index, `lparam`: 0=open, 1=new tab, 2=remove).
pub const WM_APP_OMNI_CLICK: u32 = WM_APP + 9;
/// A notification toast was clicked or went away (`wparam` = notification id, `lparam`: 0=clicked, 1=closed).
pub const WM_APP_TOAST: u32 = WM_APP + 10;
/// Set while a `WM_APP_WAKE` is queued but not yet handled, so a burst of events
/// (e.g. dozens of blocked ads) posts one message instead of one each.
static WAKE_PENDING: AtomicBool = AtomicBool::new(false);

/// Call at the start of handling `WM_APP_WAKE`, before draining event queues.
pub fn ack_wake() {
    WAKE_PENDING.store(false, Ordering::Release);
}

/// A window handle that can be shared with background threads.
#[derive(Clone, Copy)]
pub struct Waker(pub isize);

impl Waker {
    pub fn wake(&self) {
        if WAKE_PENDING.swap(true, Ordering::AcqRel) {
            return;
        }
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.0 as *mut _)),
                WM_APP_WAKE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}
