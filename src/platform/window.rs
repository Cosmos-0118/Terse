//! Main window: the borderless Win32 window, message loop and input routing.
//! Painting is done by `ui` on Direct2D; the address bar is `edit_box`.

use std::cell::RefCell;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tokio::runtime::Handle;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAK, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmExtendFrameIntoClientArea, DwmFlush,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, DeleteObject, EndPaint, GetMonitorInfoW, HDC, HFONT, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromRect, MonitorFromWindow, PAINTSTRUCT,
    ScreenToClient, UpdateWindow, ValidateRect,
};
use windows::Win32::UI::Controls::{EM_GETSEL, EM_SETSEL, MARGINS, WM_MOUSELEAVE};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetDpiForWindow,
    GetSystemMetricsForDpi, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetActiveWindow, GetFocus, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{HSTRING, PCWSTR, w};

use crate::app::actions::{ContextMenuEntry, WindowPlacement};
use crate::app::{AppAction, LaunchConfig, TerseApp, WinCmd};
use crate::platform::gfx::{Gfx, Pt, pt};
use crate::model::shortcuts;
use crate::ui::chrome::tabstrip;
use crate::ui::{Ui, theme};
use super::autocomplete_popup::AutocompletePopup;
use super::edit_box::{
    allow_inline_autofill, caret_at_end, create_edit, ctl_color_edit, make_font, mods, set_edit_bg,
};
use super::menu;
use super::toast::ToastHost;
use super::tooltip::TooltipPopup;
use super::wake::{
    WM_APP_ANIM, WM_APP_EDIT_BLUR, WM_APP_EDIT_ENTER, WM_APP_EDIT_ESC, WM_APP_EDIT_NAV, WM_APP_KEY,
    WM_APP_MENU, WM_APP_OMNI_CLICK, WM_APP_TOAST, WM_APP_WAKE,
};
const TIMER_WAKE: usize = 2;
/// Resize-border thickness and corner size in DIPs.
const BORDER: f32 = 5.0;
const CORNER: f32 = 14.0;

struct PacerState {
    active: bool,
    shutdown: bool,
}

/// Drives continuous animations in lockstep with DWM vblank (native 60/120/144/240Hz) on a
/// parked background thread (0% CPU when idle). Posts `WM_APP_ANIM` so animation frames are
/// never starved by WebView2 COM traffic the way low-priority `WM_TIMER`/`WM_PAINT` are, and
/// never blocks the UI thread on vblank.
struct AnimPacer {
    active: bool,
    state: Arc<(Mutex<PacerState>, Condvar)>,
    pending: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AnimPacer {
    fn new(hwnd: HWND) -> Self {
        let state = Arc::new((
            Mutex::new(PacerState {
                active: false,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let pending = Arc::new(AtomicBool::new(false));
        let hwnd_raw = hwnd.0 as isize;
        let st_ref = Arc::clone(&state);
        let pend_ref = Arc::clone(&pending);
        let thread = thread::Builder::new()
            .name("terse-vsync".into())
            .spawn(move || {
                let (lock, cv) = &*st_ref;
                loop {
                    {
                        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while !st.active && !st.shutdown {
                            st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
                        }
                        if st.shutdown {
                            break;
                        }
                    }
                    let t0 = Instant::now();
                    let ok = unsafe { DwmFlush().is_ok() };
                    // Guard against headless / RDP / display-off where DwmFlush returns immediately.
                    if !ok || t0.elapsed() < Duration::from_millis(2) {
                        thread::sleep(Duration::from_millis(16));
                    }
                    let still_active = {
                        let st = lock.lock().unwrap_or_else(|e| e.into_inner());
                        st.active && !st.shutdown
                    };
                    if still_active && !pend_ref.swap(true, Ordering::AcqRel) {
                        unsafe {
                            let _ = PostMessageW(
                                Some(HWND(hwnd_raw as *mut _)),
                                WM_APP_ANIM,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                }
            })
            .ok();
        Self {
            active: false,
            state,
            pending,
            thread,
        }
    }

    fn is_active(&self) -> bool {
        self.active
    }

    fn set_active(&mut self, active: bool) {
        if self.active == active {
            return;
        }
        self.active = active;
        let (lock, cv) = &*self.state;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.active = active;
        if active {
            cv.notify_one();
        }
    }

    fn ack_tick(&self) {
        self.pending.store(false, Ordering::Release);
    }

    fn stop(&mut self) {
        self.active = false;
        let (lock, cv) = &*self.state;
        {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.active = false;
            st.shutdown = true;
            cv.notify_one();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for AnimPacer {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Shell {
    hwnd: HWND,
    ui: Ui,
    app: TerseApp,
    edit: HWND,
    edit_font: HFONT,
    tooltip: TooltipPopup,
    autocomplete: AutocompletePopup,
    toast: ToastHost,
    suppress_edit_change: bool,
    tracking: bool,
    minimized: bool,
    pacer: AnimPacer,
    /// When the pending `TIMER_WAKE` fires; an earlier-or-equal pending timer is kept as is.
    wake_deadline: Option<Instant>,
    last_edit_rect: RECT,
    /// Dark-mode value last pushed to DWM (`None` until the first sync).
    dwm_dark: Option<bool>,
    /// Window placement before entering full screen: (rect, was maximized).
    pre_fullscreen: Option<(RECT, bool)>,
    /// Native popup menu queued by `apply_cmds` and shown on `WM_APP_MENU` outside `SHELL` borrow.
    pending_menu: Option<(Pt, Vec<ContextMenuEntry>)>,
    /// The address bar was being edited when the window was deactivated (Alt+Tab, another app):
    /// `(tab, selection start, selection end)`, resumed when the window is activated again.
    paused_edit: Option<(u64, u32, u32)>,
    /// Selection to apply the next time the edit box opens (resuming a paused edit).
    resume_sel: Option<(u32, u32)>,
}
thread_local! {
    static SHELL: RefCell<Option<Shell>> = const { RefCell::new(None) };
}

fn set_dwm_flag(hwnd: HWND, attr: i32, on: bool) {
    let value: i32 = on as i32;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(attr),
            &value as *const i32 as *const std::ffi::c_void,
            size_of::<i32>() as u32,
        );
    }
}

fn set_cloak(hwnd: HWND, on: bool) {
    set_dwm_flag(hwnd, DWMWA_CLOAK.0, on);
}

/// Run `f` on the shell unless it is already borrowed (a nested message during our own work).
fn with_shell<R>(f: impl FnOnce(&mut Shell) -> R) -> Option<R> {
    SHELL.with(|s| {
        let mut g = s.try_borrow_mut().ok()?;
        g.as_mut().map(f)
    })
}

// ----------------------------------------------------------------- helpers

fn lo(v: isize) -> i32 {
    (v & 0xFFFF) as u16 as i16 as i32
}
fn hi(v: isize) -> i32 {
    ((v >> 16) & 0xFFFF) as u16 as i16 as i32
}

fn invalidate(hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Resource IDs matching `assets/icons/terse.rc`.
const IDI_APP_ICON: usize = 1;
const IDI_INCOGNITO_ICON: usize = 2;

unsafe fn load_app_icon(hinst: HINSTANCE, dpi: u32, big: bool, id: usize) -> HICON {
    let (mx, my) = if big {
        (SM_CXICON, SM_CYICON)
    } else {
        (SM_CXSMICON, SM_CYSMICON)
    };
    let cx = unsafe { GetSystemMetricsForDpi(mx, dpi) };
    let cy = unsafe { GetSystemMetricsForDpi(my, dpi) };
    unsafe {
        LoadImageW(
            Some(hinst),
            PCWSTR(id as *const u16),
            IMAGE_ICON,
            cx,
            cy,
            LR_DEFAULTCOLOR | LR_SHARED,
        )
    }
    .map(|h| HICON(h.0))
    .unwrap_or_default()
}

// ------------------------------------------------------------------- entry

/// This process's browser window, so windows spawned from it can open where it is.
static WINDOW: AtomicIsize = AtomicIsize::new(0);

/// Where a window opened from this one should go: the same monitor, maximized when this window
/// is maximized or full screen, otherwise the same size nudged down and right (cascade).
fn child_placement() -> Option<WindowPlacement> {
    let hwnd = HWND(WINDOW.load(Ordering::Relaxed) as *mut _);
    if hwnd.is_invalid() {
        return None;
    }
    unsafe {
        if IsIconic(hwnd).as_bool() {
            return None;
        }
        let mut rc = RECT::default();
        GetWindowRect(hwnd, &mut rc).ok()?;
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
            return None;
        }
        let work = mi.rcWork;
        let (work_w, work_h) = (work.right - work.left, work.bottom - work.top);
        let full_screen = rc == mi.rcMonitor;
        if IsZoomed(hwnd).as_bool() || full_screen {
            // Restored size: the window's own when it has one smaller than the screen.
            let mut wp = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            let _ = GetWindowPlacement(hwnd, &mut wp);
            let n = wp.rcNormalPosition;
            let w = (n.right - n.left).clamp(200, work_w.max(200));
            let h = (n.bottom - n.top).clamp(200, work_h.max(200));
            return Some(WindowPlacement {
                x: work.left + (work_w - w) / 2,
                y: work.top + (work_h - h) / 2,
                w,
                h,
                maximized: true,
            });
        }
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        let step = (32 * GetDpiForWindow(hwnd) as i32) / 96;
        Some(WindowPlacement {
            x: (rc.left + step).min(work.right - w).max(work.left),
            y: (rc.top + step).min(work.bottom - h).max(work.top),
            w,
            h,
            maximized: false,
        })
    }
}

/// The placement to create this window with, if it still lands on a connected monitor.
fn usable_placement(p: Option<WindowPlacement>) -> Option<WindowPlacement> {
    p.filter(|p| {
        let rc = RECT {
            left: p.x,
            top: p.y,
            right: p.x + p.w,
            bottom: p.y + p.h,
        };
        unsafe { !MonitorFromRect(&rc, MONITOR_DEFAULTTONULL).is_invalid() }
    })
}

/// Launches a fresh Terse browser window (normal, Incognito, or Incognito with Tor), optionally
/// opening `url`. It opens on this window's monitor, maximized if this window is maximized or
/// full screen.
pub fn spawn_window(incognito: bool, tor: bool, url: Option<&str>) {
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = Command::new(exe);
    if tor {
        cmd.arg("--incognito").arg("--tor");
    } else if incognito {
        cmd.arg("--incognito");
    }
    if let Some(place) = child_placement() {
        cmd.arg(place.to_arg());
    }
    if let Some(u) = url.map(str::trim).filter(|u| !u.is_empty()) {
        cmd.arg("--").arg(u);
    }
    // Avoid holding a directory lock on an arbitrary launch CWD unless TERSE_DATA_DIR is relative.
    let relative_data_dir = std::env::var_os("TERSE_DATA_DIR")
        .is_some_and(|d| !std::path::Path::new(&d).is_absolute());
    if !relative_data_dir {
        cmd.current_dir(std::env::temp_dir());
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NEW_PROCESS_GROUP);
    let _ = cmd.spawn();
}

pub fn run(rt: Handle, launch: LaunchConfig) -> i32 {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // WebView2 needs a single-threaded COM apartment on the UI thread.
        let _ = OleInitialize(None);

        // No explicit AppUserModelID: Incognito/Tor windows must share the main app's taskbar
        // button (and pinned shortcut). They are told apart by their own window icon.
        crate::ui::icons::set_incognito_icon(launch.incognito);
        let icon_id = if launch.incognito { IDI_INCOGNITO_ICON } else { IDI_APP_ICON };

        let hmod = GetModuleHandleW(None).unwrap_or_default();
        let hinst = HINSTANCE(hmod.0);
        let sys_dpi = GetDpiForSystem();
        let hicon = load_app_icon(hinst, sys_dpi, true, icon_id);
        let hicon_sm = load_app_icon(hinst, sys_dpi, false, icon_id);

        let class = w!("TerseWindow");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hIcon: hicon,
            hIconSm: hicon_sm,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let initial_title = if launch.tor {
            w!("Terse (Incognito with Tor)")
        } else if launch.incognito {
            w!("Terse (Incognito)")
        } else {
            w!("Terse")
        };
        let sys_scale = sys_dpi as f32 / 96.0;
        let place = usable_placement(launch.window);
        let (x, y, w, h) = match place {
            Some(p) => (p.x, p.y, p.w, p.h),
            None => (
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                (1280.0 * sys_scale) as i32,
                (820.0 * sys_scale) as i32,
            ),
        };
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            initial_title,
            // No WS_CAPTION: the tab strip is the title bar and Windows must never draw one.
            WS_THICKFRAME
                | WS_SYSMENU
                | WS_MINIMIZEBOX
                | WS_MAXIMIZEBOX
                | WS_CLIPCHILDREN
                | WS_CLIPSIBLINGS,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinst),
            None,
        ) else {
            return 1;
        };
        WINDOW.store(hwnd.0 as isize, Ordering::Relaxed);

        let dpi = GetDpiForWindow(hwnd);
        if dpi != sys_dpi {
            let big = load_app_icon(hinst, dpi, true, icon_id);
            let small = load_app_icon(hinst, dpi, false, icon_id);
            if !big.is_invalid() {
                let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(big.0 as isize)));
            }
            if !small.is_invalid() {
                let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(small.0 as isize)));
            }
        }
        let _ = DwmExtendFrameIntoClientArea(
            hwnd,
            &MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: 1,
                cyBottomHeight: 0,
            },
        );

        let Ok(gfx) = Gfx::new(hwnd, dpi) else {
            return 2;
        };
        let (edit, edit_font) = create_edit(hwnd, hinst, dpi);
        let tooltip = TooltipPopup::new(hwnd, hinst, dpi);
        let autocomplete = AutocompletePopup::new(hwnd, hinst, dpi);
        let toast = ToastHost::new(hwnd, hinst, dpi);
        let app = TerseApp::new(hwnd.0 as isize, rt, launch);
        let shell = Shell {
            hwnd,
            ui: Ui::new(gfx),
            app,
            edit,
            edit_font,
            tooltip,
            autocomplete,
            toast,
            suppress_edit_change: false,
            tracking: false,
            minimized: false,
            pacer: AnimPacer::new(hwnd),
            wake_deadline: None,
            last_edit_rect: RECT::default(),
            dwm_dark: None,
            pre_fullscreen: None,
            pending_menu: None,
            paused_edit: None,
            resume_sel: None,
        };
        SHELL.with(|s| *s.borrow_mut() = Some(shell));

        // Show cloaked, paint the first frame synchronously, then reveal: DWM never composites
        // the window before Direct2D has drawn into it, so there is no white launch flash.
        with_shell(|s| s.sync_dwm_theme());
        set_cloak(hwnd, true);
        let show = if place.is_some_and(|p| p.maximized) {
            SW_SHOWMAXIMIZED
        } else {
            SW_SHOWDEFAULT
        };
        let _ = ShowWindow(hwnd, show);
        let _ = UpdateWindow(hwnd);
        set_cloak(hwnd, false);
        // The window was cloaked while the first frame opened the address bar (a New Tab): make
        // sure it kept focus and selection through the reveal.
        with_shell(|s| {
            if s.app.omni.editing {
                let _ = SetFocus(Some(s.edit));
                SendMessageW(s.edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            }
        });
        invalidate(hwnd);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Drop the app (closes the web views) after the window is gone.
        let shell = SHELL.with(|s| s.borrow_mut().take());
        if let Some(sh) = shell {
            let _ = DeleteObject(sh.edit_font.into());
        }
        msg.wParam.0 as i32
    }
}

// ------------------------------------------------------------ shell logic

impl Shell {
    fn scale(&self) -> f32 {
        self.ui.g.scale
    }

    /// Keep DWM's own surfaces (resize gutters, snap preview, maximize animation) in the
    /// same light / dark mode as the chrome, so they never flash white.
    fn sync_dwm_theme(&mut self) {
        let dark = theme::is_dark();
        if self.dwm_dark == Some(dark) {
            return;
        }
        self.dwm_dark = Some(dark);
        set_dwm_flag(self.hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE.0, dark);
    }

    fn paint(&mut self) {
        self.sync_dwm_theme();
        unsafe {
            self.ui.maximized = IsZoomed(self.hwnd).as_bool();
        }
        self.ui.begin_frame();
        if !self.ui.g.begin() {
            return;
        }
        {
            let _p = crate::perf::scope("frame", 0);
            self.app.frame(&mut self.ui);
        }
        let _p = crate::perf::scope("g.end", 0);
        self.ui.g.end();
        drop(_p);
        // Only now move / show / hide the native web views: the new frame is already presented.
        // Showing or hiding a WebView2 (the Start Page, the outgoing tab) must not pull focus
        // out of an address-bar edit session.
        let edit_focused = self.app.omni.editing && unsafe { GetFocus() } == self.edit;
        self.app.sync_webviews(&mut self.ui);
        if edit_focused {
            unsafe {
                if GetActiveWindow() == self.hwnd && GetFocus() != self.edit {
                    let _ = SetFocus(Some(self.edit));
                }
            }
        }
        if self.minimized || self.app.omni.editing {
            self.tooltip.hide();
        } else if let Some(delay) =
            self.tooltip
                .sync(self.hwnd, self.ui.tooltip.as_ref(), self.scale())
        {
            self.ui.request_frame_after(delay);
        }
        self.sync_autocomplete();
        let i = self.ui.input;
        // Clicks may change app state after the frame was drawn, so repaint once more. Wheel
        // and hover are already reflected in the frame that consumed them.
        let had_input = i.pressed || i.released || i.mid_released || i.right_released;
        self.ui.end_frame();

        let busy = self.sync_edit() | self.apply_cmds() | had_input;
        self.pacer.set_active(self.ui.animating && !self.minimized);
        unsafe {
            if let Some(d) = self.ui.wake_after {
                let now = Instant::now();
                let deadline = now + d;
                // Re-arm only if nothing is pending or this wake is sooner than the pending one.
                if self.wake_deadline.is_none_or(|cur| cur <= now || deadline < cur) {
                    SetTimer(Some(self.hwnd), TIMER_WAKE, d.as_millis().clamp(1, u32::MAX as u128) as u32, None);
                    self.wake_deadline = Some(deadline);
                }
            }
        }
        if busy {
            invalidate(self.hwnd);
        }
    }

    /// Show / move the address-bar edit control. Returns true if something changed.
    fn sync_edit(&mut self) -> bool {
        let _perf = crate::perf::scope("sync_edit", 0);
        let mut changed = false;
        unsafe {
            if let Some(seed) = self.app.omni.begin.take() {
                let restore = std::mem::take(&mut self.app.omni.restore);
                self.app.omni.end = false;
                let seed_end = seed.encode_utf16().count();
                self.suppress_edit_change = true;
                let _ = SetWindowTextW(self.edit, &HSTRING::from(&seed));
                self.suppress_edit_change = false;
                self.app.omni.editing = true;
                self.app.on_omni_opened();
                if restore {
                    self.app.on_omni_restored(&seed);
                }
                set_edit_bg(theme::field_hover().colorref());
                self.place_edit();
                let _ = ShowWindow(self.edit, SW_SHOW);
                let _ = SetFocus(Some(self.edit));
                if let Some((a, b)) = self.resume_sel.take() {
                    // Resuming after the window was reactivated: exact selection as left.
                    let (a, b) = (a.min(seed_end as u32), b.min(seed_end as u32));
                    SendMessageW(self.edit, EM_SETSEL, Some(WPARAM(a as usize)), Some(LPARAM(b as isize)));
                } else if restore {
                    // A draft keeps its text: typing continues where it stopped.
                    SendMessageW(self.edit, EM_SETSEL, Some(WPARAM(seed_end)), Some(LPARAM(seed_end as isize)));
                } else {
                    SendMessageW(self.edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                }
                // Paint it now (themed, via WM_ERASEBKGND / WM_CTLCOLOREDIT), after focus and
                // selection are final, so no unpainted frame sits over the Direct2D pill.
                let _ = UpdateWindow(self.edit);
                changed = true;
            } else if std::mem::take(&mut self.app.omni.end) && self.app.omni.editing {
                self.end_edit();
                changed = true;
            } else if self.app.omni.editing {
                self.place_edit();
            }
        }
        changed
    }

    fn place_edit(&mut self) {
        let s = self.scale();
        let r = self.app.omni.text_rect;
        let rc = RECT {
            left: (r.l * s).round() as i32,
            top: (r.t * s).round() as i32,
            right: (r.r * s).round() as i32,
            bottom: (r.b * s).round() as i32,
        };
        if rc.left == self.last_edit_rect.left
            && rc.top == self.last_edit_rect.top
            && rc.right == self.last_edit_rect.right
            && rc.bottom == self.last_edit_rect.bottom
        {
            return;
        }
        self.last_edit_rect = rc;
        unsafe {
            let _ = SetWindowPos(
                self.edit,
                None,
                rc.left,
                rc.top,
                (rc.right - rc.left).max(1),
                (rc.bottom - rc.top).max(1),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// The window lost activation while the address bar was open: park its text and selection
    /// so activating the window again picks up where the user stopped.
    fn pause_edit(&mut self) {
        if !self.app.omni.editing {
            return;
        }
        let (mut a, mut b) = (0u32, 0u32);
        unsafe {
            SendMessageW(
                self.edit,
                EM_GETSEL,
                Some(WPARAM(&mut a as *mut u32 as usize)),
                Some(LPARAM(&mut b as *mut u32 as isize)),
            );
        }
        if self.paused_edit.is_none() {
            self.paused_edit = Some((self.app.omni.tab, a, b));
        }
        let text = self.edit_text();
        self.app.stash_omni_draft(Some(text));
        self.tooltip.hide();
        self.autocomplete.hide();
    }

    /// The window is active again by keyboard / taskbar: reopen the address bar if it was open.
    fn resume_paused_edit(&mut self) {
        let Some((tab, a, b)) = self.paused_edit.take() else {
            return;
        };
        if self.app.omni.editing {
            // Activation arrived before the queued `WM_APP_EDIT_BLUR` ran: reclaim focus on the
            // edit box now so the stale blur sees `GetFocus() == self.edit` and leaves it open.
            if self.app.omni.tab == tab {
                unsafe {
                    let _ = SetFocus(Some(self.edit));
                    SendMessageW(
                        self.edit,
                        EM_SETSEL,
                        Some(WPARAM(a as usize)),
                        Some(LPARAM(b as isize)),
                    );
                }
            }
            return;
        }
        if !self.app.can_resume_edit(tab) {
            return;
        }
        self.app.resume_edit();
        self.resume_sel = Some((a, b));
        invalidate(self.hwnd);
    }

    fn end_edit(&mut self) {
        self.autocomplete.hide();
        self.app.on_omni_closed();
        if self.app.omni.editing {
            self.app.omni.editing = false;
            unsafe {
                let _ = ShowWindow(self.edit, SW_HIDE);
            }
        }
    }

    fn apply_omni_edit(&mut self, upd: crate::app::OmniEditUpdate) {
        unsafe {
            self.suppress_edit_change = true;
            let _ = SetWindowTextW(self.edit, &HSTRING::from(&upd.text));
            self.suppress_edit_change = false;
            match upd.select_from_utf16 {
                Some(from) => {
                    SendMessageW(self.edit, EM_SETSEL, Some(WPARAM(from)), Some(LPARAM(-1)));
                }
                None => {
                    let end = upd.text.encode_utf16().count();
                    SendMessageW(self.edit, EM_SETSEL, Some(WPARAM(end)), Some(LPARAM(end as isize)));
                }
            }
        }
    }

    fn sync_autocomplete(&mut self) {
        if self.minimized || !self.app.omni.editing {
            self.autocomplete.hide();
            return;
        }
        let scale = self.scale();
        let bar_rect = self.app.omni.bar_rect;
        let (open, scope, items, selected, favicons) = self.app.autocomplete_view();
        if !open || items.is_empty() {
            self.autocomplete.hide();
        } else {
            self.autocomplete
                .sync(self.hwnd, bar_rect, scale, scope, items, selected, favicons);
        }
    }
    fn edit_text(&self) -> String {
        unsafe {
            let len = GetWindowTextLengthW(self.edit).max(0) as usize;
            let mut buf = vec![0u16; len + 1];
            let n = GetWindowTextW(self.edit, &mut buf).max(0) as usize;
            String::from_utf16_lossy(&buf[..n])
        }
    }

    /// Run window operations the controller queued. Returns true if any ran.
    fn apply_cmds(&mut self) -> bool {
        let _perf = crate::perf::scope("apply_cmds", 0);
        let cmds = std::mem::take(&mut self.app.win_cmds);
        let any = !cmds.is_empty();
        // Only commands that change the window size need the render target resized.
        let resizes = cmds.iter().any(|c| {
            matches!(
                c,
                WinCmd::Minimize | WinCmd::ToggleMaximize | WinCmd::Fullscreen(_)
            )
        });
        for cmd in cmds {
            unsafe {
                match cmd {
                    WinCmd::Minimize => {
                        let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
                    }
                    WinCmd::ToggleMaximize => {
                        let cmd = if IsZoomed(self.hwnd).as_bool() {
                            SW_RESTORE
                        } else {
                            SW_MAXIMIZE
                        };
                        let _ = ShowWindow(self.hwnd, cmd);
                    }
                    WinCmd::Close => {
                        let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    WinCmd::Title(t) => {
                        let _ = SetWindowTextW(self.hwnd, &HSTRING::from(t));
                    }
                    WinCmd::PopupMenu { pos, entries } => {
                        self.tooltip.hide();
                        self.pending_menu = Some((pos, entries));
                        let _ = PostMessageW(Some(self.hwnd), WM_APP_MENU, WPARAM(0), LPARAM(0));
                    }
                    WinCmd::Fullscreen(on) => self.set_fullscreen(on),
                    WinCmd::Activate => {
                        if IsIconic(self.hwnd).as_bool() {
                            let _ = ShowWindow(self.hwnd, SW_RESTORE);
                        }
                        let _ = SetForegroundWindow(self.hwnd);
                    }
                    WinCmd::Toast(data) => {
                        for id in self.toast.show(*data) {
                            self.app.notification_gone(id);
                        }
                    }
                    WinCmd::ToastClose(id) => self.toast.close(id),
                }
            }
        }
        if resizes {
            // The window operations above send WM_SIZE synchronously while the shell is
            // already borrowed, so `with_shell` drops it. Without this the render target keeps
            // its old pixel size and Windows stretches it (blurry, oversized UI).
            unsafe { self.app.set_minimized(IsIconic(self.hwnd).as_bool()) };
            self.ui.g.resize();
        }
        any
    }

    fn set_fullscreen(&mut self, on: bool) {
        unsafe {
            if on {
                let mut rc = RECT::default();
                let _ = GetWindowRect(self.hwnd, &mut rc);
                let was_max = IsZoomed(self.hwnd).as_bool();
                if was_max {
                    let _ = ShowWindow(self.hwnd, SW_RESTORE);
                    let _ = GetWindowRect(self.hwnd, &mut rc);
                }
                self.pre_fullscreen = Some((rc, was_max));
                let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(mon, &mut mi).as_bool() {
                    let m = mi.rcMonitor;
                    let _ = SetWindowPos(
                        self.hwnd,
                        Some(HWND_TOP),
                        m.left,
                        m.top,
                        m.right - m.left,
                        m.bottom - m.top,
                        SWP_FRAMECHANGED | SWP_NOACTIVATE,
                    );
                }
            } else if let Some((rc, was_max)) = self.pre_fullscreen.take() {
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    rc.left,
                    rc.top,
                    rc.right - rc.left,
                    rc.bottom - rc.top,
                    SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE,
                );
                if was_max {
                    let _ = ShowWindow(self.hwnd, SW_MAXIMIZE);
                }
            }
        }
    }

    fn set_mouse(&mut self, lp: LPARAM) {
        let s = self.scale();
        self.ui.input.mouse = pt(lo(lp.0) as f32 / s, hi(lp.0) as f32 / s);
        self.ui.input.mouse_in = true;
    }

    fn run_shortcut(&mut self, vk: u32, ctrl: bool, shift: bool, alt: bool) -> bool {
        match shortcuts::from_shell_key(vk, ctrl, shift, alt) {
            Some(s) => {
                self.app.handle_shortcut(s);
                self.apply_cmds();
                invalidate(self.hwnd);
                true
            }
            None => false,
        }
    }

    fn hit_test(&self, lp: LPARAM) -> LRESULT {
        unsafe {
            let mut p = POINT {
                x: lo(lp.0),
                y: hi(lp.0),
            };
            let _ = ScreenToClient(self.hwnd, &mut p);
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            let s = self.scale();
            let (x, y) = (p.x as f32 / s, p.y as f32 / s);
            let (w, h) = (rc.right as f32 / s, rc.bottom as f32 / s);

            let fullscreen = self.app.fullscreen;
            if !fullscreen && !IsZoomed(self.hwnd).as_bool() {
                let (l, r) = (x < BORDER, x >= w - BORDER);
                let (t, b) = (y < BORDER, y >= h - BORDER);
                let corner_l = x < CORNER;
                let corner_r = x >= w - CORNER;
                let corner_t = y < CORNER;
                let corner_b = y >= h - CORNER;
                let code = match () {
                    _ if t && corner_l || l && corner_t => HTTOPLEFT,
                    _ if t && corner_r || r && corner_t => HTTOPRIGHT,
                    _ if b && corner_l || l && corner_b => HTBOTTOMLEFT,
                    _ if b && corner_r || r && corner_b => HTBOTTOMRIGHT,
                    _ if t => HTTOP,
                    _ if b => HTBOTTOM,
                    _ if l => HTLEFT,
                    _ if r => HTRIGHT,
                    _ => 0,
                };
                if code != 0 {
                    return LRESULT(code as isize);
                }
            }
            if !fullscreen
                && y < tabstrip::HEIGHT
                && !self.ui.caption_blockers.iter().any(|r| r.contains(pt(x, y)))
            {
                return LRESULT(HTCAPTION as isize);
            }
            LRESULT(HTCLIENT as isize)
        }
    }

    fn on_dpi_changed(&mut self, dpi: u32, suggested: *const RECT) {
        unsafe {
            if !suggested.is_null() {
                let r = *suggested;
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            self.ui.g.set_dpi(dpi);
            self.tooltip.set_dpi(dpi);
            self.autocomplete.set_dpi(dpi);
            self.toast.set_dpi(dpi);
            let new_font = make_font(dpi);
            SendMessageW(self.edit, WM_SETFONT, Some(WPARAM(new_font.0 as usize)), Some(LPARAM(1)));
            let _ = DeleteObject(self.edit_font.into());
            self.edit_font = new_font;
            self.last_edit_rect = RECT::default();
        }
        invalidate(self.hwnd);
    }
}

// ----------------------------------------------------------------- wndproc

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let _perf = crate::perf::scope("wndproc", msg);
    unsafe {
        match msg {
            WM_NCCALCSIZE => {
                // The whole window is client area (we draw our own title bar). When maximized
                // Windows overhangs the monitor by the frame width, so pull that back in.
                // Answered for both `wparam` values so no code path ever reserves a caption.
                if wp.0 != 0 && IsZoomed(hwnd).as_bool() {
                    let params = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
                    let dpi = GetDpiForWindow(hwnd);
                    let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                    let fx = GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + pad;
                    let fy = GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + pad;
                    let r = &mut params.rgrc[0];
                    r.left += fx;
                    r.right -= fx;
                    r.top += fy;
                    r.bottom -= fy;
                }
                LRESULT(0)
            }
            WM_NCHITTEST => with_shell(|s| s.hit_test(lp))
                .unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp)),
            WM_GETMINMAXINFO => {
                let info = &mut *(lp.0 as *mut MINMAXINFO);
                let s = GetDpiForWindow(hwnd) as f32 / 96.0;
                info.ptMinTrackSize.x = (640.0 * s) as i32;
                info.ptMinTrackSize.y = (420.0 * s) as i32;
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                with_shell(|s| s.paint());
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_SIZE => {
                with_shell(|s| {
                    s.tooltip.hide();
                    s.autocomplete.hide();
                    if wp.0 as u32 == SIZE_MINIMIZED {
                        s.minimized = true;
                        s.pacer.set_active(false);
                        s.app.set_minimized(true);
                    } else {
                        s.minimized = false;
                        s.app.set_minimized(false);
                        // Repaint (and re-place the web view) before returning so resizing
                        // never shows a stale or half-drawn frame.
                        s.paint();
                    }
                });
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let dpi = (wp.0 & 0xFFFF) as u32;
                with_shell(|s| s.on_dpi_changed(dpi, lp.0 as *const RECT));
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                with_shell(|s| {
                    s.set_mouse(lp);
                    if !s.tracking {
                        let mut t = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        let _ = TrackMouseEvent(&mut t);
                        s.tracking = true;
                    }
                    invalidate(hwnd);
                });
                LRESULT(0)
            }
            // Capture stolen (alt-tab, modal loop): don't leave a press or drag stuck.
            WM_CAPTURECHANGED | WM_CANCELMODE => {
                with_shell(|s| {
                    if s.ui.input.down {
                        s.ui.input.down = false;
                        s.ui.input.released = true;
                        invalidate(hwnd);
                    }
                });
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_MOVE => {
                with_shell(|s| {
                    s.tooltip.hide();
                    s.sync_autocomplete();
                });
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_ACTIVATE => {
                let state = (wp.0 & 0xFFFF) as u32;
                with_shell(|s| match state {
                    WA_INACTIVE => {
                        s.tooltip.hide();
                        s.autocomplete.hide();
                        s.pause_edit();
                    }
                    // A click decides focus itself (clicking the address bar opens it).
                    WA_CLICKACTIVE => s.paused_edit = None,
                    _ => s.resume_paused_edit(),
                });
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_COMMAND => {
                let code = ((wp.0 >> 16) & 0xFFFF) as u32;
                let ctrl_hwnd = HWND(lp.0 as *mut _);
                if code == EN_CHANGE {
                    with_shell(|s| {
                        if ctrl_hwnd == s.edit && s.app.omni.editing && !s.suppress_edit_change {
                            let text = s.edit_text();
                            let allow_inline = allow_inline_autofill() && caret_at_end(s.edit);
                            if let Some(upd) = s.app.on_omni_text_changed(text, allow_inline) {
                                s.apply_omni_edit(upd);
                            }
                            s.sync_autocomplete();
                        }
                    });
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_MOUSELEAVE => {
                with_shell(|s| {
                    s.tracking = false;
                    s.ui.input.mouse_in = false;
                    s.tooltip.hide();
                    invalidate(hwnd);
                });
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                // Clicking the chrome takes keyboard focus away from the page / address bar.
                let _ = SetFocus(Some(hwnd));
                SetCapture(hwnd);
                with_shell(|s| {
                    s.tooltip.hide();
                    s.set_mouse(lp);
                    s.ui.input.down = true;
                    s.ui.input.pressed = true;
                    invalidate(hwnd);
                });
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let _ = ReleaseCapture();
                with_shell(|s| {
                    s.set_mouse(lp);
                    s.ui.input.down = false;
                    s.ui.input.released = true;
                    invalidate(hwnd);
                });
                LRESULT(0)
            }
            WM_MBUTTONUP => {
                with_shell(|s| {
                    s.tooltip.hide();
                    s.set_mouse(lp);
                    s.ui.input.mid_released = true;
                    invalidate(hwnd);
                });
                LRESULT(0)
            }
            WM_RBUTTONDOWN => {
                with_shell(|s| s.tooltip.hide());
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                with_shell(|s| {
                    s.tooltip.hide();
                    s.set_mouse(lp);
                    s.ui.input.right_released = true;
                    invalidate(hwnd);
                });
                LRESULT(0)
            }
            WM_XBUTTONDOWN => {
                let xbtn = ((wp.0 >> 16) & 0xFFFF) as u16;
                let action = match xbtn {
                    XBUTTON1 => Some(AppAction::Back),
                    XBUTTON2 => Some(AppAction::Forward),
                    _ => None,
                };
                if let Some(a) = action {
                    with_shell(|s| {
                        s.app.handle_action(a);
                        s.apply_cmds();
                        invalidate(hwnd);
                    });
                    LRESULT(1)
                } else {
                    DefWindowProcW(hwnd, msg, wp, lp)
                }
            }
            WM_APPCOMMAND => {
                const APPCOMMAND_BROWSER_BACKWARD: u32 = 1;
                const APPCOMMAND_BROWSER_FORWARD: u32 = 2;
                const APPCOMMAND_BROWSER_REFRESH: u32 = 3;
                const APPCOMMAND_BROWSER_STOP: u32 = 4;
                let cmd = ((lp.0 >> 16) & 0x0FFF) as u32;
                let action = match cmd {
                    APPCOMMAND_BROWSER_BACKWARD => Some(AppAction::Back),
                    APPCOMMAND_BROWSER_FORWARD => Some(AppAction::Forward),
                    APPCOMMAND_BROWSER_REFRESH => Some(AppAction::Reload),
                    APPCOMMAND_BROWSER_STOP => Some(AppAction::Stop),
                    _ => None,
                };
                if let Some(a) = action {
                    with_shell(|s| {
                        s.app.handle_action(a);
                        s.apply_cmds();
                        invalidate(hwnd);
                    });
                    LRESULT(1)
                } else {
                    DefWindowProcW(hwnd, msg, wp, lp)
                }
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
                with_shell(|s| {
                    s.ui.input.wheel += -delta / 120.0 * 48.0;
                    invalidate(hwnd);
                });
                LRESULT(0)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                with_shell(|s| s.tooltip.hide());
                let (ctrl, shift, alt) = mods();
                let handled = with_shell(|s| s.run_shortcut(wp.0 as u32, ctrl, shift, alt)).unwrap_or(false);
                if handled {
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wp, lp)
                }
            }
            WM_CHAR => {
                // Ctrl+<letter> arrives as a control character; those are shortcuts, not text.
                let (ctrl, _, alt) = mods();
                if let Some(ch) = char::from_u32(wp.0 as u32).filter(|_| !ctrl && !alt) {
                    with_shell(|s| {
                        s.ui.typed.push(ch);
                        invalidate(hwnd);
                    });
                }
                LRESULT(0)
            }
            WM_APP_KEY => {
                let m = lp.0;
                with_shell(|s| s.run_shortcut(wp.0 as u32, m & 1 != 0, m & 2 != 0, m & 4 != 0));
                LRESULT(0)
            }
            WM_SETTINGCHANGE => {
                // Windows switching between light and dark mode.
                let changed = lp.0 != 0
                    && PCWSTR(lp.0 as *const u16).to_string().is_ok_and(|n| n == "ImmersiveColorSet");
                if changed {
                    with_shell(|s| s.app.handle_action(AppAction::SystemThemeChanged));
                    invalidate(hwnd);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            // Must not go through `with_shell`: the control can paint while the shell is
            // borrowed (e.g. from `sync_edit`), and a failed borrow fell back to a white fill.
            WM_CTLCOLOREDIT => ctl_color_edit(
                HDC(wp.0 as *mut _),
                theme::field_hover().colorref(),
                theme::text().colorref(),
            ),
            WM_APP_EDIT_ENTER => {
                let m = wp.0;
                let ctrl = m & 1 != 0;
                let alt = m & 4 != 0;
                with_shell(|s| {
                    let text = s.edit_text();
                    s.app.on_omni_submit(text, ctrl, alt);
                    s.end_edit();
                    s.apply_cmds();
                    invalidate(hwnd);
                });
                LRESULT(0)
            }
            WM_APP_EDIT_NAV => {
                let nav = wp.0;
                with_shell(|s| {
                    if s.app.omni.editing {
                        if let Some(upd) = s.app.on_omni_nav(nav) {
                            s.apply_omni_edit(upd);
                        }
                        s.sync_autocomplete();
                        invalidate(hwnd);
                    }
                });
                LRESULT(0)
            }
            WM_APP_OMNI_CLICK => {
                let idx = wp.0;
                let mode = lp.0;
                with_shell(|s| {
                    if mode == 2 {
                        s.app.on_omni_remove(idx);
                        s.sync_autocomplete();
                        invalidate(hwnd);
                    } else {
                        s.app.on_omni_pick(idx, mode == 1);
                        s.end_edit();
                        s.apply_cmds();
                        invalidate(hwnd);
                    }
                });
                LRESULT(0)
            }
            WM_APP_EDIT_ESC => {
                with_shell(|s| {
                    s.app.discard_omni_draft();
                    s.end_edit();
                    s.app.handle_action(AppAction::FocusPage);
                    invalidate(hwnd);
                });
                LRESULT(0)
            }
            WM_APP_EDIT_BLUR => {
                with_shell(|s| {
                    // Ignore stale blur notices if the edit has already regained focus.
                    if GetFocus() != s.edit {
                        // `wp` is the window receiving focus: none (0) or another process's when
                        // the whole window was deactivated rather than clicked away from.
                        let inactive = GetActiveWindow() != hwnd || GetForegroundWindow() != hwnd;
                        if inactive {
                            // Alt+Tab / another app: activating the window resumes the edit.
                            if s.app.omni.editing && s.paused_edit.is_none() {
                                s.pause_edit();
                            }
                        } else {
                            s.paused_edit = None;
                        }
                        // Focus left without Enter or Esc (a tab click, the page): keep the text.
                        let text = s.app.omni.editing.then(|| s.edit_text());
                        s.app.stash_omni_draft(text);
                        s.app.cancel_shortcut_entry();
                        s.end_edit();
                        invalidate(hwnd);
                    }
                });
                LRESULT(0)
            }
            WM_MEASUREITEM => menu::on_measure_item(hwnd, lp)
                .unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp)),
            WM_DRAWITEM => {
                menu::on_draw_item(lp).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp))
            }
            WM_APP_TOAST => {
                with_shell(|s| {
                    s.app.on_toast(wp.0 as u64, lp.0 == 0);
                    s.apply_cmds();
                    invalidate(hwnd);
                });
                LRESULT(0)
            }
            WM_APP_MENU => {
                let req = with_shell(|s| (s.scale(), s.pending_menu.take()));
                if let Some((scale, Some((pos, entries)))) = req
                    && let Some(action) = menu::show_popup(hwnd, pos, scale, &entries)
                {
                    with_shell(|s| {
                        s.app.handle_action(action);
                        s.apply_cmds();
                        invalidate(hwnd);
                    });
                }
                LRESULT(0)
            }
            WM_APP_WAKE => {
                super::wake::ack_wake();
                let need_paint = with_shell(|s| {
                    s.app.apply_background_work();
                    s.app.poll_events();
                    // `sync_edit` runs in `paint` only: here it would place the edit box before the
                    // frame laid out `text_rect` and before `sync_webviews` hid the outgoing view.
                    let cmds = s.apply_cmds();
                    if s.app.omni.editing {
                        s.sync_autocomplete();
                    }
                    let edit_pending = s.app.omni.begin.is_some() || s.app.omni.end;
                    // While vblank pacing is active, visual updates (e.g. blocked-ad counter bursts)
                    // coalesce cleanly onto the next vsync frame instead of causing mid-frame repaints.
                    !s.pacer.is_active() || cmds || edit_pending
                })
                .unwrap_or(true);
                if need_paint {
                    invalidate(hwnd);
                }
                LRESULT(0)
            }
            WM_APP_ANIM => {
                with_shell(|s| {
                    s.pacer.ack_tick();
                    if !s.minimized && s.pacer.is_active() {
                        // Validate before painting so any invalidation triggered inside `paint()`
                        // (e.g. `busy`) is preserved while preventing a duplicate `WM_PAINT`.
                        let _ = ValidateRect(Some(hwnd), None);
                        s.paint();
                    }
                });
                LRESULT(0)
            }
            WM_TIMER => {
                if wp.0 == TIMER_WAKE {
                    let _ = KillTimer(Some(hwnd), TIMER_WAKE);
                    with_shell(|s| s.wake_deadline = None);
                }
                invalidate(hwnd);
                LRESULT(0)
            }
            // Log-off, restart, shutdown and installer updates (Restart Manager) end the process
            // after these without a WM_CLOSE; sleep may never wake up (battery). Flush the
            // session now instead of losing whatever changed since the last debounced save.
            WM_QUERYENDSESSION => {
                with_shell(|s| s.app.save_session());
                LRESULT(1)
            }
            WM_ENDSESSION => {
                if wp.0 != 0 {
                    with_shell(|s| s.app.save_session());
                }
                LRESULT(0)
            }
            WM_POWERBROADCAST => {
                if wp.0 == PBT_APMSUSPEND as usize {
                    with_shell(|s| s.app.save_session());
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_CLOSE => {
                // Hide immediately so closing feels instant, then cleanly shut down WebView2 and
                // any window-scoped Tor daemon before deleting the ephemeral temp directory.
                let _ = ShowWindow(hwnd, SW_HIDE);
                if let Some(mut shell) = SHELL.with(|cell| cell.borrow_mut().take()) {
                    shell.pacer.stop();
                    shell.app.shutdown();
                }
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                if let Some(mut shell) = SHELL.with(|cell| cell.borrow_mut().take()) {
                    shell.pacer.stop();
                    shell.app.shutdown();
                }
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

