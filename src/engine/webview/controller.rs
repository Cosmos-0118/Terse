//! Per-tab web view state (`Slot`/`Live`), visibility, bounds, memory targets and request filters.

use std::rc::Rc;

use super::PhysicalRect;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
    COREWEBVIEW2_COLOR, COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK,
    COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT, COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
    ICoreWebView2, ICoreWebView2Controller2, ICoreWebView2_13, ICoreWebView2_19, ICoreWebView2_22, ICoreWebView2Controller,
    ICoreWebView2Deferral, ICoreWebView2Environment, ICoreWebView2Settings, ICoreWebView2Settings4,
};
use webview2_com::ExecuteScriptCompletedHandler;
use windows::Win32::Foundation::RECT;
use windows_core::{HSTRING, Interface, PCWSTR, w};
use std::time::{Duration, Instant};

use super::handlers::FILTER_CONTEXTS;
use crate::engine::adblock::SandboxPolicy;

/// Hidden tabs are suspended (timers/scripts frozen, memory trimmed) after this long.
pub(super) const SUSPEND_AFTER: Duration = Duration::from_secs(60);
/// Hidden tabs are discarded (web view closed, page reloaded when selected again) after this long.
pub(super) const DISCARD_AFTER: Duration = Duration::from_secs(300);
/// At most this many tabs keep a live web view; the least recently shown hidden ones are
/// discarded first.
pub(super) const MAX_LIVE_TABS: usize = 5;
/// A new tab's view stays hidden at most this long waiting for its page to start loading.
pub(super) const HOLD_MAX: Duration = Duration::from_millis(800);
/// Hidden tabs keep their normal memory target this long so switching back is instant
/// (decoded images, compositor tiles and script caches stay warm), then drop to LOW.
pub(super) const DEMOTE_AFTER: Duration = Duration::from_secs(10);

/// Canvas colour behind committed web content. Must stay white: it fills the root canvas of
/// any page that sets no explicit `html`/`body` background, so a dark value turns light sites
/// into dark-on-dark. Pages that support dark mode paint their own background over it.
/// Tabs start on `blank_canvas()` instead and switch to this when content begins loading.
pub(super) const WEB_CANVAS: COREWEBVIEW2_COLOR = COREWEBVIEW2_COLOR {
    A: 255,
    R: 255,
    G: 255,
    B: 255,
};

/// Canvas colour of a tab that has not committed a page yet (packed 0xRRGGBB): the chrome's
/// page colour, so blank / loading tabs never flash white. Switched to `WEB_CANVAS` once the
/// first document starts loading.
static BLANK_RGB: AtomicU32 = AtomicU32::new(0x0010_1114);

pub(super) fn set_blank_canvas(rgb: [u8; 3]) {
    let v = (rgb[0] as u32) << 16 | (rgb[1] as u32) << 8 | rgb[2] as u32;
    BLANK_RGB.store(v, Ordering::Relaxed);
}

pub(super) fn blank_canvas() -> COREWEBVIEW2_COLOR {
    let v = BLANK_RGB.load(Ordering::Relaxed);
    COREWEBVIEW2_COLOR {
        A: 255,
        R: (v >> 16) as u8,
        G: (v >> 8) as u8,
        B: v as u8,
    }
}

/// `WEBVIEW2_DEFAULT_BACKGROUND_COLOR` value (ARGB hex) for the blank canvas.
pub(super) fn blank_canvas_env() -> String {
    format!("FF{:06X}", BLANK_RGB.load(Ordering::Relaxed))
}

/// Colour scheme pages are told the browser prefers (`prefers-color-scheme`), set from the
/// active theme. Shared by all tabs, so new ones start with the current value.
static PREFER_DARK: AtomicBool = AtomicBool::new(true);
/// Ask sites without their own dark mode to render dark (Chromium auto-dark).
static FORCE_DARK: AtomicBool = AtomicBool::new(false);

pub(super) fn set_appearance(prefer_dark: bool, force_dark: bool) {
    PREFER_DARK.store(prefer_dark, Ordering::Relaxed);
    FORCE_DARK.store(force_dark, Ordering::Relaxed);
}

/// Password saving and form autofill (opt-in, off by default).
static SAVE_PASSWORDS: AtomicBool = AtomicBool::new(false);
static AUTOFILL_FORMS: AtomicBool = AtomicBool::new(false);

pub(super) fn set_autofill(passwords: bool, forms: bool) {
    SAVE_PASSWORDS.store(passwords, Ordering::Relaxed);
    AUTOFILL_FORMS.store(forms, Ordering::Relaxed);
}

/// Applies the password-saving and autofill switches to one tab's settings.
/// Always forced off in incognito mode.
pub(super) fn apply_autofill(settings: &ICoreWebView2Settings) {
    let incognito = crate::model::storage::is_incognito();
    if let Ok(s4) = settings.cast::<ICoreWebView2Settings4>() {
        unsafe {
            let _ = s4.SetIsPasswordAutosaveEnabled(!incognito && SAVE_PASSWORDS.load(Ordering::Relaxed));
            let _ = s4.SetIsGeneralAutofillEnabled(!incognito && AUTOFILL_FORMS.load(Ordering::Relaxed));
        }
    }
}

/// Applies the page colour scheme and auto-dark switch to one tab.
pub(super) fn apply_appearance(webview: &ICoreWebView2, tab: u64) {
    let scheme = if PREFER_DARK.load(Ordering::Relaxed) {
        COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK
    } else {
        COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT
    };
    if let Ok(wv13) = webview.cast::<ICoreWebView2_13>()
        && let Ok(profile) = unsafe { wv13.Profile() }
    {
        let _ = unsafe { profile.SetPreferredColorScheme(scheme) };
    }
    super::cdp::set_auto_dark(webview, tab, FORCE_DARK.load(Ordering::Relaxed));
}

/// Only web requests are worth crossing into Rust for; `data:`, `blob:`, `about:` and
/// internal schemes never match a network filter.
pub(super) const FILTER_URIS: [PCWSTR; 2] = [w!("http://*"), w!("https://*")];

/// Registers (or removes) the request filters. Newer runtimes also route service-worker and
/// shared-worker requests through the filter; older ones only see document-initiated requests.
pub(super) fn set_request_filters(webview: &ICoreWebView2, enabled: bool) {
    let all_sources = webview.cast::<ICoreWebView2_22>().ok();
    crate::engine::telemetry::log!(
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
                    crate::engine::telemetry::log!(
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

/// Longest a page's own document request is held for its scriptlet registration. The
/// registration normally finishes in milliseconds; this only bounds a callback that never comes.
pub(super) const GATE_MAX: Duration = Duration::from_millis(1500);

/// Holds a tab's document request until the newest scriptlet registration has completed.
///
/// Only the newest registration gates the page: a superseded one (its navigation was cancelled
/// or restarted) can never leave the gate shut, and the hold is capped at [`GATE_MAX`]. A
/// registration callback that is lost would otherwise hold every later load of the tab forever.
#[derive(Default)]
pub(super) struct DocGate {
    /// Generation of the registration in flight; 0 when none.
    inflight: Cell<u64>,
    since: Cell<Option<Instant>>,
    waiters: RefCell<Vec<ICoreWebView2Deferral>>,
    /// What the registration in flight is for, so a slow or lost one can be reported.
    tab: Cell<u64>,
    what: RefCell<String>,
}

/// A registration slower than this is written to the log, finished or not.
const GATE_SLOW: Duration = Duration::from_millis(250);

impl DocGate {
    pub(super) fn begin(&self, generation: u64, tab: u64, what: String) {
        self.release();
        self.inflight.set(generation);
        self.since.set(Some(Instant::now()));
        self.tab.set(tab);
        *self.what.borrow_mut() = what;
    }

    /// The registration of `generation` completed (or could not start). Stale ones are ignored.
    pub(super) fn finish(&self, generation: u64, ok: bool) {
        if self.inflight.get() == generation {
            if let Some(since) = self.since.get() {
                let age = since.elapsed();
                if age >= GATE_SLOW || !ok {
                    crate::engine::telemetry::log!(
                        self.tab.get(),
                        "GATE-SLOW",
                        format_args!("ms={} ok={ok} {}", age.as_millis(), self.what.borrow()),
                    );
                }
            }
            self.release();
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.inflight.get() != 0
    }

    pub(super) fn hold(&self, deferral: ICoreWebView2Deferral) {
        self.waiters.borrow_mut().push(deferral);
    }

    /// Lets every held request go and clears the in-flight registration.
    pub(super) fn release(&self) {
        self.inflight.set(0);
        self.since.set(None);
        let held = std::mem::take(&mut *self.waiters.borrow_mut());
        for deferral in held {
            unsafe {
                let _ = deferral.Complete();
            }
        }
    }

    /// Releases the gate once it has been shut for [`GATE_MAX`]; otherwise returns the time left.
    pub(super) fn expire(&self, now: Instant) -> Option<Duration> {
        let age = now.saturating_duration_since(self.since.get()?);
        if age >= GATE_MAX {
            crate::engine::telemetry::log!(
                self.tab.get(),
                "GATE-TIMEOUT",
                format_args!("age_ms={} held={} {}", age.as_millis(), self.waiters.borrow().len(), self.what.borrow()),
            );
            self.release();
            None
        } else {
            Some(GATE_MAX - age)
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
    /// Address and scroll offset to restore once the tab's page has loaded again (the tab was
    /// discarded while hidden).
    pub(super) restore_scroll: RefCell<Option<(String, f64)>>,
    /// Address and playback position (seconds) of the main video to resume once the page has
    /// loaded again (session restore, or the tab was discarded while hidden).
    pub(super) restore_media: RefCell<Option<(String, f64)>>,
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
    /// In-flight HTTPS-First upgrade: `(upgraded_https_url, original_http_url)`.
    pub(super) https_upgrade: RefCell<Option<(String, String)>>,
    /// Holds the page's document request while its scriptlets are being registered.
    pub(super) gate: Rc<DocGate>,
}

pub(super) struct Slot {
    pub(super) live: Option<Live>,
    pub(super) pending_url: Option<String>,
    pub(super) bounds: Option<PhysicalRect>,
    pub(super) visible: bool,
    /// Set while a freshly created view is kept hidden (the chrome's page colour shows
    /// instead of an empty web view) until its page starts loading; value = since when.
    pub(super) hold: Option<Instant>,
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
    /// Where hidden tabs were scrolled to (address, offset), kept past a discard so the page
    /// can be put back where it was left.
    pub(super) scroll: HashMap<u64, (String, f64)>,
    /// Playback positions to resume when a tab's view is next created (see [`media_script`]).
    pub(super) media: HashMap<u64, (String, f64)>,
    /// Zoom factor and mute state of discarded tabs, re-applied when their view is recreated.
    pub(super) parked: HashMap<u64, (f64, bool)>,
    /// The shared Start Page web view (custom New Tab themes).
    pub(super) start: super::startpage::StartPage,
    /// Live WebView2 download operations and default download directory.
    pub(super) downloads: super::downloads::DownloadStore,
    /// Set by `ICoreWebView2Environment5::add_BrowserProcessExited` during shutdown.
    pub(super) browser_exited: Cell<bool>,
    /// PID of the WebView2 browser process hosting this environment (for clean shutdown waits).
    pub(super) browser_pid: Cell<u32>,
    /// Hosts allowed to stay on plain HTTP for this session after an HTTPS-First fallback.
    pub(super) http_allowlist: HashSet<String>,
}
/// Page script run when a tab is hidden: its address and vertical scroll offset.
pub(super) const SCROLL_PROBE: &str =
    "JSON.stringify([location.href, Math.round(window.scrollY || 0)])";

/// Parses the result of [`SCROLL_PROBE`] (a JSON string holding a JSON array).
pub(super) fn parse_scroll(json: &str) -> Option<(String, f64)> {
    let inner: String = serde_json::from_str(json).ok()?;
    serde_json::from_str(&inner).ok()
}

/// The address without its fragment or trailing slash, to tell whether a discarded tab is
/// being reopened on the same page.
pub(super) fn page_key(url: &str) -> &str {
    url.split('#').next().unwrap_or(url).trim_end_matches('/')
}

/// Scrolls back to `y` on the page at `url`, retrying while the page grows, and gives up as
/// soon as the user scrolls or presses a key.
pub(super) fn restore_script(url: &str, y: f64) -> String {
    let url = serde_json::to_string(url).unwrap_or_default();
    format!(
        "(function(u,y){{var n=function(s){{return String(s).split('#')[0].replace(/\\/$/,'')}};\
         if(n(location.href)!==n(u))return;var t=0,stop=false;\
         ['wheel','keydown','touchstart','mousedown'].forEach(function(e){{\
         addEventListener(e,function(){{stop=true}},{{once:true,passive:true,capture:true}})}});\
         (function go(){{if(stop)return;scrollTo(0,y);\
         if(Math.abs(window.scrollY-y)>2&&t++<20)setTimeout(go,150)}})()}})({url},{y})"
    )
}

/// Seeks the page's main video (the first one long enough to hold `secs`) to `secs` once it has
/// loaded, keeps it there for a few seconds while the site's own player settles, and gives up as
/// soon as the user presses a key, clicks, or the page moves to another address.
pub(super) fn media_script(url: &str, secs: f64) -> String {
    let url = serde_json::to_string(url).unwrap_or_default();
    format!(
        "(function(u,s){{var n=function(x){{return String(x).split('#')[0].replace(/\\/$/,'')}};\
         if(n(location.href)!==n(u))return;var stop=false,tries=0,until=0;\
         ['keydown','mousedown','touchstart'].forEach(function(e){{\
         addEventListener(e,function(ev){{if(ev.isTrusted)stop=true}},{{once:true,passive:true,capture:true}})}});\
         (function go(){{if(stop||n(location.href)!==n(u))return;var v=null,vs=document.getElementsByTagName('video');\
         for(var i=0;i<vs.length;i++){{if(vs[i].readyState>=1&&isFinite(vs[i].duration)&&vs[i].duration>s+5){{v=vs[i];break}}}}\
         if(v){{if(!until)until=Date.now()+4000;if(v.currentTime<s-3)v.currentTime=s;if(Date.now()<until)setTimeout(go,400);return}}\
         if(tries++<120)setTimeout(go,500)}})()}})({url},{secs})"
    )
}

pub(super) fn set_canvas(controller: &ICoreWebView2Controller, color: COREWEBVIEW2_COLOR) {
    if let Ok(c2) = controller.cast::<ICoreWebView2Controller2>() {
        unsafe {
            let _ = c2.SetDefaultBackgroundColor(color);
        }
    }
}

/// True when the root canvas shows through: `html` and `body` have no background and the page
/// doesn't declare a dark colour scheme (so its default text is dark).
const CANVAS_PROBE: &str = r#"(()=>{try{const t=e=>{const c=getComputedStyle(e).backgroundColor;return c==='rgba(0, 0, 0, 0)'||c==='transparent'};const d=document.documentElement;return t(d)&&(!document.body||t(document.body))&&!/dark/.test(getComputedStyle(d).colorScheme||'')}catch(e){return false}})()"#;

/// Called at DOMContentLoaded: an unstyled light page gets the white canvas it expects; styled
/// or dark-aware pages keep the dark one, so they never flash white behind their own colours.
pub(super) fn settle_canvas(controller: &ICoreWebView2Controller, webview: &ICoreWebView2) {
    if !PREFER_DARK.load(Ordering::Relaxed) || FORCE_DARK.load(Ordering::Relaxed) {
        return;
    }
    let controller = controller.clone();
    run_script(webview, CANVAS_PROBE, move |json| {
        if json.trim() == "true" {
            set_canvas(&controller, WEB_CANVAS);
        }
    });
}

/// Show a tab whose view was held back until its page started loading (or failed).
pub(super) fn reveal_if_held(shared: &Rc<RefCell<Shared>>, tab: u64) {
    let Ok(mut sh) = shared.try_borrow_mut() else {
        return;
    };
    let Some(slot) = sh.slots.get_mut(&tab) else {
        return;
    };
    if slot.hold.take().is_some()
        && slot.visible
        && let Some(live) = &slot.live
    {
        apply_visibility(live, true);
    }
}

/// Runs `script` in the page and hands its JSON result to `done`.
pub(super) fn run_script(webview: &ICoreWebView2, script: &str, done: impl FnOnce(String) + 'static) {
    let mut done = Some(done);
    let handler = ExecuteScriptCompletedHandler::create(Box::new(move |res, json| {
        if res.is_ok()
            && let Some(done) = done.take()
        {
            done(json);
        }
        Ok(())
    }));
    let script = HSTRING::from(script);
    unsafe {
        let _ = webview.ExecuteScript(PCWSTR(script.as_ptr()), &handler);
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_probe_result_parses() {
        // ExecuteScript returns the JSON encoding of the script's string result.
        let json = serde_json::to_string(r#"["https://a.test/x#y",1234]"#).unwrap();
        assert_eq!(parse_scroll(&json), Some(("https://a.test/x#y".to_string(), 1234.0)));
        assert_eq!(parse_scroll("null"), None);
    }

    #[test]
    fn same_page_ignores_fragment_and_trailing_slash() {
        assert_eq!(page_key("https://a.test/p/#top"), page_key("https://a.test/p"));
        assert_ne!(page_key("https://a.test/p"), page_key("https://a.test/q"));
    }

    #[test]
    fn restore_script_embeds_escaped_url_and_offset() {
        let js = restore_script("https://a.test/?q=\"x\"", 812.0);
        assert!(js.contains(r#"("https://a.test/?q=\"x\"",812)"#), "{js}");
    }

    #[test]
    fn media_script_embeds_escaped_url_and_position() {
        let js = media_script("https://a.test/watch?v=\"x\"", 480.0);
        assert!(js.contains(r#"("https://a.test/watch?v=\"x\"",480)"#), "{js}");
    }
}
