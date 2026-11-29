//! Per-tab web view state (`Slot`/`Live`), visibility, bounds, memory targets and request filters.

use std::rc::Rc;

use super::PhysicalRect;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
    COREWEBVIEW2_COLOR, COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL, ICoreWebView2,
    ICoreWebView2_19, ICoreWebView2_22, ICoreWebView2Controller,
    ICoreWebView2Environment,
};
use windows::Win32::Foundation::RECT;
use windows_core::{HSTRING, Interface, PCWSTR, w};
use std::time::{Duration, Instant};

use super::handlers::FILTER_CONTEXTS;
use crate::engine::adblock::SandboxPolicy;

/// Hidden tabs are suspended (timers/scripts frozen, memory trimmed) after this long.
pub(super) const SUSPEND_AFTER: Duration = Duration::from_secs(300);
/// Hidden tabs keep their normal memory target this long so switching back is instant
/// (decoded images, compositor tiles and script caches stay warm), then drop to LOW.
pub(super) const DEMOTE_AFTER: Duration = Duration::from_secs(45);

/// Colour shown before a page paints (matches `ui::theme::PAGE`) so navigations don't
/// flash white.
pub(super) const PAGE_BACKGROUND: COREWEBVIEW2_COLOR = COREWEBVIEW2_COLOR {
    A: 255,
    R: 32,
    G: 33,
    B: 36,
};

/// Only web requests are worth crossing into Rust for; `data:`, `blob:`, `about:` and
/// internal schemes never match a network filter.
pub(super) const FILTER_URIS: [PCWSTR; 2] = [w!("http://*"), w!("https://*")];

/// Registers (or removes) the request filters. Newer runtimes also route service-worker and
/// shared-worker requests through the filter; older ones only see document-initiated requests.
pub(super) fn set_request_filters(webview: &ICoreWebView2, enabled: bool) {
    let all_sources = webview.cast::<ICoreWebView2_22>().ok();
    crate::engine::telemetry::log(
        0,
        "SHIELD-FILTERS",
        format_args!("enabled={enabled} has_icorewebview2_22={}", all_sources.is_some()),
    );
    for uri in FILTER_URIS {
        for ctx in FILTER_CONTEXTS {
            unsafe {
                let wide = match (&all_sources, enabled) {
                    (Some(wv), true) => wv.AddWebResourceRequestedFilterWithRequestSourceKinds(
                        uri,
                        ctx,
                        COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
                    ),
                    (Some(wv), false) => wv.RemoveWebResourceRequestedFilterWithRequestSourceKinds(
                        uri,
                        ctx,
                        COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
                    ),
                    (None, true) => webview.AddWebResourceRequestedFilter(uri, ctx),
                    (None, false) => webview.RemoveWebResourceRequestedFilter(uri, ctx),
                };
                // Some runtimes reject the all-sources form; fall back to the classic filter so
                // blocking never silently turns off.
                let result = match (&wide, enabled) {
                    (Err(_), true) => webview.AddWebResourceRequestedFilter(uri, ctx),
                    (Err(_), false) => webview.RemoveWebResourceRequestedFilter(uri, ctx),
                    _ => Ok(()),
                };
                if wide.is_err() || result.is_err() {
                    crate::engine::telemetry::log(
                        0,
                        "SHIELD-FILTERS",
                        format_args!(
                            "filter {} ctx={} wide={wide:?} fallback={result:?}",
                            uri.display(),
                            ctx.0
                        ),
                    );
                }
            }
        }
    }
}

pub(super) struct Live {
    pub(super) controller: ICoreWebView2Controller,
    pub(super) webview: ICoreWebView2,
}

/// Navigation provenance for the anti-redirect guards. Shared between the host API (which
/// marks browser-initiated navigations) and the WebView2 event handlers.
#[derive(Default)]
pub(super) struct TabNav {
    /// The next navigation was started by the browser itself (omnibox, reload, back/forward).
    pub(super) host_nav: Cell<bool>,
    /// The navigation chain in flight is browser-initiated (covers its redirect hops).
    pub(super) chain_host: Cell<bool>,
    /// The chain's first hop came from a user gesture (a click).
    pub(super) chain_user: Cell<bool>,
    /// The page URL before the in-flight navigation chain started.
    pub(super) origin: RefCell<String>,
    /// The last popup the guard blocked, for the same-tab fallback-redirect check.
    pub(super) last_popup_block: RefCell<Option<(Instant, String)>>,
    /// The last popup that was allowed to open (tab-under detection).
    pub(super) last_popup_ok: RefCell<Option<(Instant, String)>>,
    /// This tab is a window the page opened with `window.open` (hosted so `window.opener` works).
    pub(super) popup_child: Cell<bool>,
    /// A real web page has loaded here (an empty popup that never gets one is closed).
    pub(super) committed_web: Cell<bool>,
    /// When the navigation chain in flight started.
    pub(super) chain_started: Cell<Option<Instant>>,
    /// Last trusted pointer/key event reported by the page guard script.
    pub(super) last_gesture: Cell<Option<Instant>>,
    /// Last trusted click on a link: when, and the link's `http(s)` target.
    pub(super) last_click: RefCell<Option<(Instant, String)>>,
    /// Last trusted click that landed on an invisible viewport-sized layer (a click-jacking
    /// "glass pane"), as reported by the page guard script.
    pub(super) glass_click: Cell<Option<Instant>>,
    /// Last trusted click on something that is neither a link nor a control (plain text or
    /// layout): the "click anywhere" trigger of pop-under scripts.
    pub(super) blind_click: Cell<Option<Instant>>,
    /// The user is interacting with a viewport-sized overlay `<iframe>` (an ad layer, as reported
    /// by the page guard script): clicks inside it never reach the top document.
    pub(super) overlay_frame: Cell<bool>,
    /// The vetted URL a hosted popup was opened with: only its first hop skips the redirect
    /// guard, every later hop and navigation in that window is checked.
    pub(super) popup_first: RefCell<Option<String>>,
    /// Documents/frames of the current page whose `$csp=sandbox` rules apply, by host.
    pub(super) sandbox: RefCell<HashMap<String, SandboxPolicy>>,
    /// Scriptlet/cosmetic scripts registered for embedded frames: `(frame host, script id)`.
    pub(super) frame_scripts: RefCell<Vec<(String, String)>>,
    pub(super) frame_gen: Cell<u64>,
    /// The page guard script (see `assets/filters/guard.js`) and whether it should be present.
    pub(super) guard_script: RefCell<Option<String>>,
    pub(super) guard_on: Cell<bool>,
    /// The tab's web view, for scripts registered from frame events. Cleared on close so the
    /// handlers don't keep it alive.
    pub(super) webview: RefCell<Option<ICoreWebView2>>,
}

pub(super) struct Slot {
    pub(super) live: Option<Live>,
    pub(super) pending_url: Option<String>,
    pub(super) bounds: Option<PhysicalRect>,
    pub(super) visible: bool,
    /// When the tab was last hidden (demote/suspend timer start).
    pub(super) hidden_since: Option<Instant>,
    /// Memory target already lowered while hidden.
    pub(super) demoted: bool,
    pub(super) suspended: bool,
    /// Current top-level URL, read by the adblock filter for first-party checks.
    pub(super) source: Rc<RefCell<String>>,
    pub(super) nav: Rc<TabNav>,
}

pub(super) enum EnvState {
    Idle,
    Creating,
    Ready(ICoreWebView2Environment),
}

/// One pre-created hidden controller, so opening a tab skips controller creation
/// (same idea as Chrome's spare renderer process).
pub(super) enum Spare {
    None,
    Creating,
    Ready(ICoreWebView2Controller),
}

pub(super) struct Shared {
    pub(super) env: EnvState,
    pub(super) spare: Spare,
    pub(super) slots: HashMap<u64, Slot>,
    pub(super) queued: Vec<u64>,
    /// Counter for tab ids of windows opened by pages (offset by [`POPUP_ID_BASE`]).
    pub(super) next_popup: u64,
}

/// Popup tabs get ids from here up, so they never collide with the app's own tab ids.
pub(super) const POPUP_ID_BASE: u64 = 1 << 40;

pub(super) fn navigate_live(live: &Live, url: &str) {
    let h = HSTRING::from(url);
    unsafe {
        let _ = live.webview.Navigate(PCWSTR(h.as_ptr()));
    }
}

pub(super) fn apply_bounds(live: &Live, rect: PhysicalRect) {
    let r = RECT {
        left: rect.x,
        top: rect.y,
        right: rect.x + rect.width.max(1),
        bottom: rect.y + rect.height.max(1),
    };
    unsafe {
        let _ = live.controller.SetBounds(r);
    }
}

pub(super) fn apply_visibility(live: &Live, visible: bool) {
    unsafe {
        let _ = live.controller.SetIsVisible(visible);
    }
    // Becoming visible restores the normal target; hiding keeps it until `maintain()`
    // demotes the tab, so a quick switch back finds its caches intact.
    if visible {
        set_memory_level(live, true);
    }
}

pub(super) fn set_memory_level(live: &Live, normal: bool) {
    unsafe {
        if let Ok(wv19) = live.webview.cast::<ICoreWebView2_19>() {
            let _ = wv19.SetMemoryUsageTargetLevel(if normal {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
            } else {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
            });
        }
    }
}
