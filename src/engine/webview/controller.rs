//! Per-tab web view state (`Slot`/`Live`), visibility, bounds, memory targets and request filters.

use std::rc::Rc;

use super::PhysicalRect;
use std::cell::RefCell;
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
    for uri in FILTER_URIS {
        for ctx in FILTER_CONTEXTS {
            unsafe {
                let _ = match (&all_sources, enabled) {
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
            }
        }
    }
}

pub(super) struct Live {
    pub(super) controller: ICoreWebView2Controller,
    pub(super) webview: ICoreWebView2,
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
}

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
