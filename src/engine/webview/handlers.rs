//! WebView2 event handler registration: ad filtering, navigation, title/favicon, popups, keys.

use std::rc::Rc;

use crate::model::blocklog::BlockKind;
use crate::model::shortcuts::Shortcut;
use super::WebEvent;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use crate::engine::adblock::{AdblockShield, CosmeticPage, RedirectHit, Verdict};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND, COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG,
    COREWEBVIEW2_KEY_EVENT_KIND, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN,
    COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN, COREWEBVIEW2_PHYSICAL_KEY_STATUS,
    COREWEBVIEW2_WEB_ERROR_STATUS, COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED,
    COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST, ICoreWebView2, ICoreWebView2_2,
    ICoreWebView2_8, ICoreWebView2_10, ICoreWebView2_11, ICoreWebView2_15,
    ICoreWebView2Controller, ICoreWebView2Environment, ICoreWebView2Environment9,
    ICoreWebView2WebResourceResponse, COREWEBVIEW2_NAVIGATION_KIND_NEW_DOCUMENT,
    ICoreWebView2NavigationStartingEventArgs,
    ICoreWebView2NavigationStartingEventArgs3, ICoreWebView2NewWindowRequestedEventArgs,
    ICoreWebView2NewWindowRequestedEventArgs3,
};
use webview2_com::{
    AcceleratorKeyPressedEventHandler, AddScriptToExecuteOnDocumentCreatedCompletedHandler,
    BasicAuthenticationRequestedEventHandler, ContainsFullScreenElementChangedEventHandler,
    ContentLoadingEventHandler, ContextMenuRequestedEventHandler, CustomItemSelectedEventHandler,
    DOMContentLoadedEventHandler, DocumentTitleChangedEventHandler, FaviconChangedEventHandler,
    GetFaviconCompletedHandler, IsDocumentPlayingAudioChangedEventHandler,
    IsMutedChangedEventHandler,
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, SourceChangedEventHandler, WebMessageReceivedEventHandler,
    WebResourceRequestedEventHandler, WindowCloseRequestedEventHandler,
    ZoomFactorChangedEventHandler, take_pwstr,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows_core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR, w};
use std::time::{Duration, Instant};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_PROCESS_FAILED_KIND, COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_EVENT_SOURCE, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_OTHER, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET,
};
use webview2_com::{FocusChangedEventHandler, ProcessFailedEventHandler};

use super::controller::{TabNav, set_request_filters};
use crate::engine::telemetry;
use super::environment::ControllerCtx;
use super::guards::{self, FrameCtx, TAB_UNDER_WINDOW, host_of, is_web};

/// Ask WebView2 for the page's favicon as PNG. The browser has already fetched, decoded and
/// rasterised it (SVG, redirects, cookies, CSP all handled), so this is far more reliable than
/// downloading the URL ourselves.
fn request_favicon_png(wv: &ICoreWebView2_15, uri: String, tx: super::EventTx) {
    const MAX: usize = 512 * 1024;
    let handler = GetFaviconCompletedHandler::create(Box::new(move |res, stream| {
        if res.is_ok()
            && let Some(stream) = stream
        {
            let mut bytes: Vec<u8> = Vec::new();
            let mut buf = [0u8; 8192];
            loop {
                let mut read = 0u32;
                let hr = unsafe {
                    stream.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut read))
                };
                if hr.is_err() || read == 0 || bytes.len() + read as usize > MAX {
                    break;
                }
                bytes.extend_from_slice(&buf[..read as usize]);
            }
            if !bytes.is_empty() {
                let _ = tx.send(WebEvent::FaviconData(uri, bytes));
            }
        }
        Ok(())
    }));
    unsafe {
        let _ = wv.GetFavicon(COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG, &handler);
    }
}

/// Report the page's current favicon URI (empty when it has none, so the shell can fall back
/// to `/favicon.ico` instead of keeping a stale icon) and fetch its rendered PNG. Called on
/// `FaviconChanged` and again when a navigation completes: `GetFavicon` can come back empty
/// if asked before the icon finished loading, and a missed event would leave a letter badge.
fn sync_favicon(wv: &ICoreWebView2_15, tab: u64, tx: &super::EventTx) {
    let mut uri = PWSTR::null();
    if unsafe { wv.FaviconUri(&mut uri) }.is_err() {
        return;
    }
    let uri = take_pwstr(uri);
    let _ = tx.send(WebEvent::FaviconChanged(tab, uri.clone()));
    if !uri.is_empty() {
        request_favicon_png(wv, uri, tx.clone());
    }
}

/// Browser shortcuts pressed while a page has focus are forwarded to the shell.
pub(super) fn forward_shortcuts(controller: &ICoreWebView2Controller, tx: super::EventTx) {
    let mut token = Default::default();
    let _ = unsafe {
        controller.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                let _ = args.KeyEventKind(&mut kind);
                if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                    && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
                {
                    return Ok(());
                }
                let mut status = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
                let _ = args.PhysicalKeyStatus(&mut status);
                let mut vk = 0u32;
                let _ = args.VirtualKey(&mut vk);
                let down = |k: u16| GetKeyState(k as i32) < 0;
                let shortcut = crate::model::shortcuts::from_virtual_key(
                    vk,
                    down(VK_CONTROL.0),
                    down(VK_SHIFT.0),
                    down(VK_MENU.0),
                );
                if let Some(s) = shortcut {
                    let _ = args.SetHandled(true);
                    // Ignore auto-repeat except for tab cycling.
                    let repeat = status.WasKeyDown.as_bool();
                    if !repeat || matches!(s, Shortcut::NextTab | Shortcut::PrevTab) {
                        let _ = tx.send(WebEvent::Shortcut(s));
                    }
                }
                Ok(())
            })),
            &mut token,
        )
    };
}

/// Per-tab state for the cosmetic bootstrap script.
#[derive(Default)]
struct CosmeticState {
    /// Id of the script currently registered with `AddScriptToExecuteOnDocumentCreated`.
    script_id: RefCell<Option<String>>,
    /// Bumped on every navigation, so a registration that completes late can be undone.
    generation: Cell<u64>,
    /// URL most recently restarted without tracking params (loop guard).
    last_stripped: RefCell<Option<String>>,
    /// Exceptions for the current page's generic cosmetic lookup.
    exceptions: RefCell<HashSet<String>>,
}

impl CosmeticState {
    /// Replace the registered script with the one for `page` (or just drop the old one).
    ///
    /// The page's document request is never held for this: the registration completes a few
    /// milliseconds after the response commits, and holding the request for it only ever added
    /// load time. A registration that finishes after a newer navigation started removes itself
    /// (generation check below).
    fn register(self: &Rc<Self>, webview: &ICoreWebView2, page: Option<CosmeticPage>) {
        self.generation.set(self.generation.get() + 1);
        if let Some(old) = self.script_id.borrow_mut().take() {
            remove_script(webview, &old);
        }
        let Some(page) = page else {
            self.exceptions.borrow_mut().clear();
            return;
        };
        *self.exceptions.borrow_mut() = page.exceptions;

        let this = Rc::clone(self);
        let wv = webview.clone();
        let generation = self.generation.get();
        let handler = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
            move |res, id| {
                if res.is_err() {
                    return Ok(());
                }
                if this.generation.get() == generation {
                    *this.script_id.borrow_mut() = Some(id);
                } else {
                    // A newer navigation started first: this script is already stale.
                    remove_script(&wv, &id);
                }
                Ok(())
            },
        ));
        let script = HSTRING::from(page.script);
        unsafe {
            let _ = webview.AddScriptToExecuteOnDocumentCreated(PCWSTR(script.as_ptr()), &handler);
        }
    }
}

pub(super) fn remove_script(webview: &ICoreWebView2, id: &str) {
    let id = HSTRING::from(id);
    unsafe {
        let _ = webview.RemoveScriptToExecuteOnDocumentCreated(PCWSTR(id.as_ptr()));
    }
}

/// A `200` response carrying a `$redirect` surrogate. `None` when the stream can't be built.
fn surrogate_response(
    env: &ICoreWebView2Environment,
    mime: &str,
    body: &[u8],
) -> Option<ICoreWebView2WebResourceResponse> {
    let stream = unsafe { SHCreateMemStream(Some(body)) }?;
    // CORS header: surrogate scripts are often loaded with `crossorigin`.
    let headers = HSTRING::from(format!(
        "Content-Type: {mime}\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: no-store"
    ));
    unsafe {
        env.CreateWebResourceResponse(&stream, 200, w!("OK"), PCWSTR(headers.as_ptr()))
            .ok()
    }
}

/// How long after a blocked popup a page-initiated navigation to the same host is treated as
/// the `if (!window.open(ad)) location.href = ad` fallback.
const POPUP_FALLBACK_WINDOW: Duration = Duration::from_millis(1200);

/// Anti-redirect guard for a top-level navigation or one HTTP-redirect hop of it. Returns
/// `true` when it must be cancelled. Nothing is cancelled unless a filter rule matches (or it
/// is the fallback of a popup just blocked), and browser-initiated navigations (omnibox,
/// reload, back/forward) are never touched, so typed URLs always load.
fn guard_navigation(
    shield: &AdblockShield,
    nav: &TabNav,
    source: &RefCell<String>,
    args: &ICoreWebView2NavigationStartingEventArgs,
    uri: &str,
    redirected: bool,
) -> bool {
    if !redirected {
        let mut user = BOOL(0);
        let _ = unsafe { args.IsUserInitiated(&mut user) };
        let new_document = args
            .cast::<ICoreWebView2NavigationStartingEventArgs3>()
            .ok()
            .is_none_or(|a3| {
                let mut kind = COREWEBVIEW2_NAVIGATION_KIND_NEW_DOCUMENT;
                unsafe { a3.NavigationKind(&mut kind) }.is_err()
                    || kind == COREWEBVIEW2_NAVIGATION_KIND_NEW_DOCUMENT
            });
        nav.chain_host.set(nav.host_nav.replace(false) || !new_document);
        nav.chain_user.set(user.as_bool());
        nav.chain_started.set(Some(Instant::now()));
        *nav.origin.borrow_mut() = source.borrow().clone();
        // A hosted popup's vetted first hop; its redirects fall through to the checks below.
        let first = nav.popup_first.borrow_mut().take();
        if first.is_some_and(|f| same_url(&f, uri)) {
            return false;
        }
    }
    let origin = nav.origin.borrow();
    if nav.chain_host.get() || !shield.is_enabled() || shield.site_disabled(&origin) {
        return false;
    }
    let clicked = nav.chain_user.get();
    // The gesture only counts as the user's own when it was a click on a link to this very
    // site; a click handler on a button or an invisible layer that sets `location` carries
    // the same user-gesture flag but is how click-hijack ads redirect.
    let linked = clicked && link_click_to(nav, shield, uri);
    let hijacked = clicked
        && !linked
        && (glass_click(nav) || (!redirected && link_click_elsewhere(nav, shield, uri)));
    // A deliberate click on a domain-level rule (newsletter/affiliate links) is the user's
    // call; `$popup` rules still stop redirect hops and script redirects behind a click.
    let mut cancel = match shield.check_navigation(uri, &origin) {
        RedirectHit::Strict => redirected || !linked,
        RedirectHit::Loose => !clicked || hijacked || (redirected && nav.popup_child.get()),
        RedirectHit::None => false,
    };
    // An invisible full-viewport layer was just clicked and this navigation (or a redirect
    // hop of it) leaves the site without a real link behind the click: a click-hijack.
    if !cancel
        && !linked
        && ((glass_click(nav) && nav.last_click.borrow().is_none()) || nav.overlay_frame.get())
        && shield.cross_site(uri, &origin)
    {
        cancel = true;
    }
    if !cancel
        && !linked
        && !redirected
        && let Some((at, blocked)) = nav.last_popup_block.borrow().as_ref()
        && at.elapsed() < POPUP_FALLBACK_WINDOW
        && let (Some(target), Some(from)) = (host_of(uri), host_of(&origin))
    {
        cancel = target != from && host_of(blocked).as_deref() == Some(target.as_str());
    }
    // A click on plain page content (not a link or control) that sends this tab to another site.
    if !cancel && !linked && !redirected && clicked && blind_click(nav) && shield.cross_site(uri, &origin) {
        cancel = true;
    }
    if !cancel && !linked && !redirected && shield.cross_site(uri, &origin) {
        // Tab-under: a script opened a window and, in the same moment, sent this tab to a
        // third site (not the opener's, not what was opened).
        let tab_under = nav
            .last_popup_ok
            .borrow()
            .as_ref()
            .is_some_and(|(at, target)| {
                at.elapsed() < TAB_UNDER_WINDOW && shield.cross_site(uri, target)
            });
        // A frame under a `$csp=sandbox` rule without `allow-top-navigation`.
        let sandboxed = nav.sandbox.borrow().values().any(|p| p.no_top_nav);
        cancel = tab_under || (!clicked && sandboxed);
    }
    cancel
}

/// Same page URL, ignoring case and a trailing slash (the runtime normalises the URL it loads).
fn same_url(a: &str, b: &str) -> bool {
    a.trim_end_matches('/').eq_ignore_ascii_case(b.trim_end_matches('/'))
}

/// A recent trusted click on a link that points to the same site as `uri`.
fn link_click_to(nav: &TabNav, shield: &AdblockShield, uri: &str) -> bool {
    nav.last_click
        .borrow()
        .as_ref()
        .is_some_and(|(at, href)| at.elapsed() < guards::CLICK_WINDOW && !shield.cross_site(uri, href))
}

/// A recent trusted click on a link that points somewhere other than `uri`.
fn link_click_elsewhere(nav: &TabNav, shield: &AdblockShield, uri: &str) -> bool {
    nav.last_click
        .borrow()
        .as_ref()
        .is_some_and(|(at, href)| at.elapsed() < guards::CLICK_WINDOW && shield.cross_site(uri, href))
}

/// A recent trusted click landed on an invisible viewport-sized layer.
fn glass_click(nav: &TabNav) -> bool {
    nav.glass_click.get().is_some_and(|at| at.elapsed() < guards::CLICK_WINDOW)
}

/// A recent trusted click that hit neither a link nor anything that looks clickable.
fn blind_click(nav: &TabNav) -> bool {
    nav.blind_click.get().is_some_and(|at| at.elapsed() < Duration::from_millis(1500))
}

/// Tells the page guard to disable the glass pane it last saw clicked.
fn zap_glass(wv: Option<&ICoreWebView2>) {
    if let Some(wv) = wv {
        let json = HSTRING::from(r#"{"t":"zap"}"#);
        let _ = unsafe { wv.PostWebMessageAsJson(PCWSTR(json.as_ptr())) };
    }
}

/// Tells the page guard to remove the overlay iframe the user was last interacting with.
fn zap_overlay(wv: Option<&ICoreWebView2>) {
    if let Some(wv) = wv {
        let json = HSTRING::from(r#"{"t":"zap","f":1}"#);
        let _ = unsafe { wv.PostWebMessageAsJson(PCWSTR(json.as_ptr())) };
    }
}

/// A page-guard `{"t":"log","m":text}` telemetry line (only when telemetry is on).
fn parse_log(message: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Line {
        t: String,
        m: String,
    }
    if !telemetry::enabled() || message.len() > 4096 {
        return None;
    }
    let line: Line = serde_json::from_str(message).ok()?;
    (line.t == "log").then(|| one_line(&line.m))
}

/// Page text for a log record: control characters (newlines) become spaces, so a page can never
/// forge a record of its own.
fn one_line(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// A page-guard `{"t":"ad","d":details}` message: the page script removed an unprompted ad
/// overlay. Returns the details (empty unless diagnostics are on and the guard sent them).
fn parse_ad(message: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Ad {
        t: String,
        #[serde(default)]
        d: String,
    }
    if message.len() > 1024 {
        return None;
    }
    let ad: Ad = serde_json::from_str(message).ok()?;
    (ad.t == "ad").then(|| if telemetry::enabled() { one_line(&ad.d) } else { String::new() })
}

/// A page-guard `{"t":"ov","v":bool}` message: whether a viewport-sized overlay iframe has focus.
fn parse_overlay(message: &str) -> Option<bool> {
    #[derive(serde::Deserialize)]
    struct Overlay {
        t: String,
        v: bool,
    }
    if message.len() > 256 {
        return None;
    }
    let ov: Overlay = serde_json::from_str(message).ok()?;
    (ov.t == "ov").then_some(ov.v)
}

/// A media tracker `{"t":"media","h":href,"s":secs}` message: how far the main video played.
fn parse_media(message: &str) -> Option<(String, f64)> {
    #[derive(serde::Deserialize)]
    struct Media {
        t: String,
        h: String,
        s: f64,
    }
    if message.len() > 4096 {
        return None;
    }
    let m: Media = serde_json::from_str(message).ok()?;
    (m.t == "media" && m.s.is_finite() && m.s >= 0.0).then_some((m.h, m.s))
}

/// The clicked link of a page-guard `{"t":"click","h":href,"o":glass}` message (empty when
/// the click wasn't on an `http(s)` link) and whether it hit an invisible full-viewport layer.
/// `None` for any other message.
fn parse_click(message: &str) -> Option<(String, bool, bool)> {
    #[derive(serde::Deserialize)]
    struct Click {
        t: String,
        h: String,
        #[serde(default)]
        o: bool,
        #[serde(default = "yes")]
        i: bool,
    }
    fn yes() -> bool {
        true
    }
    if message.len() > 4096 {
        return None;
    }
    let click: Click = serde_json::from_str(message).ok()?;
    (click.t == "click").then(|| {
        (if is_web(&click.h) { click.h } else { String::new() }, click.o, click.i)
    })
}

/// URL of the frame that called `window.open`, when it differs from the top-level page.
fn opener_frame_url(args: &ICoreWebView2NewWindowRequestedEventArgs) -> Option<String> {
    let args3 = args.cast::<ICoreWebView2NewWindowRequestedEventArgs3>().ok()?;
    let info = unsafe { args3.OriginalSourceFrameInfo() }.ok()?;
    let mut src = PWSTR::null();
    unsafe { info.Source(&mut src) }.ok()?;
    let src = take_pwstr(src);
    (!src.is_empty()).then_some(src)
}

/// Answers the page's `{"c": [classes], "i": [ids]}` report (see `cosmetic.js`) with the generic
/// selectors that apply. The message comes from page script, so it is size-limited and parsed
/// strictly; anything malformed is ignored.
fn generic_hide_reply(
    shield: &AdblockShield,
    exceptions: &HashSet<String>,
    message: &str,
) -> Option<String> {
    const MAX_BYTES: usize = 64 * 1024;
    const MAX_ITEMS: usize = 1000;
    const MAX_LEN: usize = 128;

    #[derive(serde::Deserialize)]
    struct Report {
        c: Vec<String>,
        i: Vec<String>,
    }
    if message.len() > MAX_BYTES {
        return None;
    }
    let report: Report = serde_json::from_str(message).ok()?;
    if report.c.len() > MAX_ITEMS || report.i.len() > MAX_ITEMS {
        return None;
    }
    if report.c.iter().chain(&report.i).any(|s| s.len() > MAX_LEN) {
        return None;
    }
    let selectors = shield.generic_selectors(&report.c, &report.i, exceptions);
    if selectors.is_empty() {
        return None;
    }
    Some(serde_json::json!({ "t": "hide", "s": selectors }).to_string())
}

/// Contexts the ad filter inspects. `MEDIA` is left out on purpose: video/audio segment
/// requests are numerous and large, and crossing COM for each one is pure overhead.
pub(super) const FILTER_CONTEXTS: [COREWEBVIEW2_WEB_RESOURCE_CONTEXT; 10] = [
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_EVENT_SOURCE,
];

impl ControllerCtx {
    pub(super) fn register_handlers(
        &self,
        env: &ICoreWebView2Environment,
        tab: u64,
        controller: &ICoreWebView2Controller,
        webview: &ICoreWebView2,
        source: Rc<RefCell<String>>,
        nav: Rc<TabNav>,
    ) {
        unsafe {
            let mut token = 0i64;
            *nav.webview.borrow_mut() = Some(webview.clone());

            // Cosmetic filtering + scriptlets: a bootstrap script registered per navigation, plus
            // the host side of its generic class/id lookup.
            let cosmetic = Rc::new(CosmeticState::default());

            // Ad & tracker blocking (and Incognito Sec-GPC / Referer trimming).
            let gpc_referer = self.net.incognito && self.net.gpc_and_referer;
            if self.shield.is_enabled() || gpc_referer {
                set_request_filters(webview, true);
            }
            if self.shield.is_enabled() {
                guards::set_guard_script(webview, &nav, true);
            }
            guards::add_script(webview, guards::MEDIA_JS, |_| {});
            {
                let env = env.clone();
                let shield = Rc::clone(&self.shield);
                let source = Rc::clone(&source);
                let tx = self.tx.clone();
                let added = webview.add_WebResourceRequested(
                    &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                        let Some(args) = args else { return Ok(()) };
                        let Ok(req) = args.Request() else {
                            return Ok(());
                        };
                        let mut uri = PWSTR::null();
                        if req.Uri(&mut uri).is_err() {
                            return Ok(());
                        }
                        let uri = take_pwstr(uri);
                        if gpc_referer
                            && let Ok(headers) = req.Headers()
                        {
                            let _ = headers.SetHeader(w!("Sec-GPC"), w!("1"));
                            let mut ref_raw = PWSTR::null();
                            if headers.GetHeader(w!("Referer"), &mut ref_raw).is_ok() {
                                let ref_val = take_pwstr(ref_raw);
                                match trim_cross_origin_referer(&ref_val, &uri) {
                                    Some(Some(trimmed)) => {
                                        let h = HSTRING::from(trimmed);
                                        let _ = headers.SetHeader(w!("Referer"), PCWSTR(h.as_ptr()));
                                    }
                                    Some(None) => {
                                        let _ = headers.RemoveHeader(w!("Referer"));
                                    }
                                    None => {}
                                }
                            }
                        }
                        let mut kind = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
                        let _ = args.ResourceContext(&mut kind);
                        let src = source.borrow();
                        // The page's own document (top-level navigations, PDF self-fetches) is
                        // never blocked here, and never held.
                        if uri == *src || !shield.is_enabled() {
                            return Ok(());
                        }
                        // The CDP tap already judged this kind of request (`Fetch.requestPaused`);
                        // a second `shield.check` on the UI thread only repeats its answer.
                        if super::cdp::covers(kind) {
                            return Ok(());
                        }
                        let mut method = PWSTR::null();
                        let method = if req.Method(&mut method).is_ok() {
                            take_pwstr(method)
                        } else {
                            String::from("GET")
                        };
                        let verdict = shield.check(&uri, &src, resource_type(kind), &method);
                        if telemetry::enabled() {
                            static EVENTS: std::sync::atomic::AtomicUsize =
                                std::sync::atomic::AtomicUsize::new(0);
                            let n = EVENTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            if n < 40 || n % 100 == 0 {
                                telemetry::log!(
                                    tab,
                                    "SHIELD-EVT",
                                    format_args!(
                                        "n={n} rules={} blocked_total={} verdict={} type={} url={uri:?} page={:?}",
                                        shield.rule_count(),
                                        shield.total_blocked(),
                                        match &verdict {
                                            Verdict::Allow => "allow",
                                            Verdict::Block => "block",
                                            Verdict::Redirect { .. } => "redirect",
                                        },
                                        resource_type(kind),
                                        *src
                                    ),
                                );
                            }
                        }
                        let replaced = matches!(verdict, Verdict::Redirect { .. });
                        let response = match verdict {
                            Verdict::Allow => return Ok(()),
                            Verdict::Redirect { mime, body } => surrogate_response(&env, &mime, &body),
                            Verdict::Block => None,
                        }
                        // An error status (like a blocker's ERR_BLOCKED_BY_CLIENT) stops
                        // ad SDKs retrying, unlike an empty "success".
                        .or_else(|| {
                            env.CreateWebResourceResponse(None, 403, w!("Blocked"), w!(""))
                                .ok()
                        });
                        if let Some(resp) = response {
                            telemetry::log!(
                                tab,
                                "SHIELD-BLOCK",
                                format_args!("{method} type={} url={uri:?} page={:?}", resource_type(kind), *src),
                            );
                            let _ = args.SetResponse(&resp);
                            let _ = tx.send(WebEvent::AdBlocked(tab));
                            let _ = tx.send(WebEvent::BlockLog {
                                kind: if replaced { BlockKind::Replaced } else { BlockKind::Blocked },
                                url: uri.clone(),
                                resource: resource_type(kind),
                                page: src.clone(),
                            });
                        }
                        Ok(())
                    })),
                    &mut token,
                );
                telemetry::log!(tab, "SHIELD-HANDLER", format_args!("registered={added:?}"));
            }

            {
                let shield = Rc::clone(&self.shield);
                let cosmetic = Rc::clone(&cosmetic);
                let nav = Rc::clone(&nav);
                let tx = self.tx.clone();
                let _ = webview.add_WebMessageReceived(
                    &WebMessageReceivedEventHandler::create(Box::new(move |sender, args| {
                        let (Some(wv), Some(args)) = (sender, args) else {
                            return Ok(());
                        };
                        let mut msg = PWSTR::null();
                        if args.TryGetWebMessageAsString(&mut msg).is_err() {
                            return Ok(());
                        }
                        let msg = take_pwstr(msg);
                        if let Some((href, glass, interactive)) = parse_click(&msg) {
                            telemetry::log!(
                                tab,
                                "CLICK",
                                format_args!("href={href:?} glass={glass} interactive={interactive}"),
                            );
                            let now = Instant::now();
                            nav.blind_click
                                .set((!interactive && !glass && href.is_empty()).then_some(now));
                            nav.last_gesture.set(Some(now));
                            nav.glass_click.set(glass.then_some(now));
                            *nav.last_click.borrow_mut() = (!href.is_empty()).then_some((now, href));
                            return Ok(());
                        }
                        if let Some(line) = parse_log(&msg) {
                            telemetry::log!(tab, "JS", format_args!("{line}"));
                            return Ok(());
                        }
                        if let Some(detail) = parse_ad(&msg) {
                            telemetry::log!(tab, "AD-ZAPPED", format_args!("by page guard {detail}"));
                            let _ = tx.send(WebEvent::AdBlocked(tab));
                            return Ok(());
                        }
                        if let Some(open) = parse_overlay(&msg) {
                            telemetry::log!(tab, "OVERLAY-FOCUS", format_args!("{open}"));
                            nav.overlay_frame.set(open);
                            return Ok(());
                        }
                        if let Some((url, secs)) = parse_media(&msg) {
                            let _ = tx.send(WebEvent::MediaTime { tab, url, secs });
                            return Ok(());
                        }
                        let json =
                            generic_hide_reply(&shield, &cosmetic.exceptions.borrow(), &msg);
                        if let Some(json) = json {
                            let json = HSTRING::from(json);
                            let _ = wv.PostWebMessageAsJson(PCWSTR(json.as_ptr()));
                        }
                        Ok(())
                    })),
                    &mut token,
                );
            }

            // Navigation lifecycle.
            {
                let tx = self.tx.clone();
                let source = Rc::clone(&source);
                let shield = Rc::clone(&self.shield);
                let cosmetic = Rc::clone(&cosmetic);
                let nav = Rc::clone(&nav);
                let shared = Rc::clone(&self.shared);
                let https_first = self.net.incognito && self.net.https_first;
                let _ = webview.add_NavigationStarting(
                    &NavigationStartingEventHandler::create(Box::new(move |sender, args| {
                        if let Some(args) = args {
                            let mut uri = PWSTR::null();
                            if args.Uri(&mut uri).is_ok() {
                                let uri = take_pwstr(uri);
                                let mut redirected = BOOL(0);
                                let _ = args.IsRedirected(&mut redirected);
                                let cancel = guard_navigation(
                                    &shield,
                                    &nav,
                                    &source,
                                    &args,
                                    &uri,
                                    redirected.as_bool(),
                                );
                                if !cancel {
                                    telemetry::nav_started(tab, &uri);
                                }
                                if telemetry::enabled() {
                                    let origin = nav.origin.borrow().clone();
                                    telemetry::log!(
                                        tab,
                                        "NAV",
                                        format_args!(
                                            "uri={uri:?} origin={origin:?} redirected={} user={} \
                                             host_chain={} popup_child={} list={:?} glass_click={} \
                                             overlay_frame={} last_click_ms={:?} => {}",
                                            redirected.as_bool(),
                                            nav.chain_user.get(),
                                            nav.chain_host.get(),
                                            nav.popup_child.get(),
                                            shield.check_navigation(&uri, &origin),
                                            glass_click(&nav),
                                            nav.overlay_frame.get(),
                                            nav.last_click
                                                .borrow()
                                                .as_ref()
                                                .map(|(t, _)| t.elapsed().as_millis()),
                                            if cancel { "CANCEL" } else { "ALLOW" }
                                        ),
                                    );
                                }
                                if cancel {
                                    let _ = args.SetCancel(true);
                                    // A cancelled hop leaves the page where it was.
                                    *source.borrow_mut() = nav.origin.borrow().clone();
                                    if glass_click(&nav) {
                                        zap_glass(sender.as_ref());
                                    }
                                    if nav.overlay_frame.replace(false) {
                                        zap_overlay(sender.as_ref());
                                    }
                                    let _ = tx.send(WebEvent::AdBlocked(tab));
                                    let _ = tx.send(WebEvent::BlockLog {
                                        kind: BlockKind::Redirect,
                                        url: uri.clone(),
                                        resource: "",
                                        page: source.borrow().clone(),
                                    });
                                    let _ = tx.send(WebEvent::Blocked {
                                        tab,
                                        popup: false,
                                        url: uri.clone(),
                                    });
                                    // An opened window that never got a page has nothing to show.
                                    if nav.popup_child.get() && !nav.committed_web.get() {
                                        let _ = tx.send(WebEvent::CloseRequested(tab));
                                    }
                                    let (back, fwd) = nav_flags(sender.as_ref());
                                    let _ = tx.send(WebEvent::NavState {
                                        tab,
                                        loading: Some(false),
                                        can_go_back: back,
                                        can_go_forward: fwd,
                                    });
                                    return Ok(());
                                }
                                if !redirected.as_bool() {
                                    guards::reset_page_state(&nav);
                                    nav.overlay_frame.set(false);
                                    // A new navigation must not inherit a stale download handoff.
                                    nav.download_handoff.set(None);
                                    shared.borrow_mut().downloads.clear_pending_start(tab);
                                }
                                // `$csp=sandbox` on the document itself: no popups from it.
                                if let Some(mut policy) = shield.sandbox_policy(&uri, &uri, false)
                                    && let Some(host) = host_of(&uri)
                                {
                                    policy.no_top_nav = false;
                                    nav.sandbox.borrow_mut().insert(host, policy);
                                }
                                // HTTPS-First in Incognito: detect an upgraded HTTPS site redirecting
                                // back to HTTP and allowlist that host for this session to avoid loops.
                                if https_first
                                    && redirected.as_bool()
                                    && uri.starts_with("http://")
                                    && let Some((ref upgraded, _)) = *nav.https_upgrade.borrow()
                                    && host_of(upgraded) == host_of(&uri)
                                    && let Some(h) = host_of(&uri)
                                {
                                    shared.borrow_mut().http_allowlist.insert(h);
                                    nav.https_upgrade.borrow_mut().take();
                                }

                                // HTTPS-First in Incognito: upgrade eligible `http://` GET navigations
                                // to `https://` with automatic fallback on TLS/connection failure.
                                if https_first
                                    && !redirected.as_bool()
                                    && let Some(upgraded) = https_first_upgrade_url(&uri)
                                    && let Some(host) = host_of(&uri)
                                    && !shared.borrow().http_allowlist.contains(&host)
                                    && !has_request_body(&args)
                                    && let Some(wv) = sender.as_ref()
                                {
                                    *nav.https_upgrade.borrow_mut() = Some((upgraded.clone(), uri.clone()));
                                    let _ = args.SetCancel(true);
                                    nav.host_nav.set(true);
                                    let h = HSTRING::from(upgraded);
                                    let _ = wv.Navigate(PCWSTR(h.as_ptr()));
                                    return Ok(());
                                }

                                // `$removeparam`: restart the navigation without tracking params.
                                // Never on server redirects, and never twice for the same URL:
                                // a site that re-adds the params would otherwise loop forever.
                                if !redirected.as_bool()
                                    && cosmetic.last_stripped.borrow().as_deref() != Some(uri.as_str())
                                    && let Some(clean) = shield.strip_tracking_params(&uri)
                                    && let Some(wv) = sender.as_ref()
                                {
                                    *cosmetic.last_stripped.borrow_mut() = Some(uri.clone());
                                    let _ = args.SetCancel(true);
                                    nav.host_nav.set(true);
                                    let clean = HSTRING::from(clean);
                                    let _ = wv.Navigate(PCWSTR(clean.as_ptr()));
                                    return Ok(());
                                }
                                if let Some(wv) = sender.as_ref() {
                                    let page_cosmetic = if is_pdf_url(&uri) {
                                        None
                                    } else {
                                        shield.cosmetic_page(&uri, false)
                                    };
                                    cosmetic.register(wv, page_cosmetic);
                                }
                                *source.borrow_mut() = uri;
                            }
                        }
                        let (back, fwd) = nav_flags(sender.as_ref());
                        let _ = tx.send(WebEvent::NavState {
                            tab,
                            loading: Some(true),
                            can_go_back: back,
                            can_go_forward: fwd,
                        });
                        Ok(())
                    })),
                    &mut token,
                );
            }
            {
                let tx = self.tx.clone();
                let controller = controller.clone();
                let shared = Rc::clone(&self.shared);
                let _ = webview.add_ContentLoading(
                    &ContentLoadingEventHandler::create(Box::new(move |_, _| {
                        // A new document: back to the chrome colour. `settle_canvas` switches to
                        // white at DOMContentLoaded only for unstyled light pages.
                        super::controller::set_canvas(&controller, super::controller::blank_canvas());
                        super::controller::reveal_if_held(&shared, tab);
                        let _ = tx.send(WebEvent::ContentLoading(tab));
                        Ok(())
                    })),
                    &mut token,
                );
            }
            if let Ok(wv2) = webview.cast::<ICoreWebView2_2>() {
                let tx = self.tx.clone();
                let controller = controller.clone();
                let _ = wv2.add_DOMContentLoaded(
                    &DOMContentLoadedEventHandler::create(Box::new(move |sender, _| {
                        if let Some(wv) = sender.as_ref() {
                            super::controller::settle_canvas(&controller, wv);
                        }
                        let _ = tx.send(WebEvent::DomReady(tab));
                        Ok(())
                    })),
                    &mut token,
                );
            }
            {
                let tx = self.tx.clone();
                let nav = Rc::clone(&nav);
                let shared = Rc::clone(&self.shared);
                let https_first = self.net.incognito && self.net.https_first;
                let _ = webview.add_NavigationCompleted(
                    &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                        // Covers failed loads that never reach ContentLoading.
                        super::controller::reveal_if_held(&shared, tab);
                        let mut ok = BOOL(1);
                        let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                        let failed = args.as_ref().is_some_and(|a| {
                            a.IsSuccess(&mut ok).is_ok()
                                && !ok.as_bool()
                                && a.WebErrorStatus(&mut status).is_ok()
                        });
                        // A navigation superseded by a newer one reports `OperationCanceled` after the
                        // new one has started; only a real end stops the stall watch.
                        if !(failed && status == COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED) {
                            telemetry::nav_finished(tab);
                        }
                        if failed {
                            telemetry::log!(tab, "NAV-FAIL", format_args!("status={}", status.0));
                        }
                        if https_first {
                            let pending = nav.https_upgrade.borrow_mut().take();
                            if failed && status == COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED {
                                // Our own `SetCancel(true)` on the original `http://` request:
                                // keep the pending upgrade slot alive for the incoming `https://` load.
                                *nav.https_upgrade.borrow_mut() = pending;
                                return Ok(());
                            }
                            if failed
                                && is_https_fallback_error(status)
                                && let Some((_, orig_http)) = pending
                                && let Some(wv) = sender.as_ref()
                            {
                                if let Some(host) = host_of(&orig_http) {
                                    shared.borrow_mut().http_allowlist.insert(host);
                                }
                                nav.host_nav.set(true);
                                let h = HSTRING::from(orig_http);
                                let _ = wv.Navigate(PCWSTR(h.as_ptr()));
                                return Ok(());
                            }
                        }
                        if let Some(wv) = sender.as_ref() {
                            let mut src = PWSTR::null();
                            let src = if wv.Source(&mut src).is_ok() {
                                take_pwstr(src)
                            } else {
                                String::new()
                            };
                            if !failed {
                                if is_web(&src) {
                                    nav.committed_web.set(true);
                                    if let Ok(wv15) = wv.cast::<ICoreWebView2_15>() {
                                        sync_favicon(&wv15, tab, &tx);
                                    }
                                }
                            } else {
                                // Network failure: replace the browser's error page with ours, but
                                // only if one actually committed (see `settle_script`).
                                let page = is_web(&src)
                                    .then(|| super::neterror::failure(status))
                                    .flatten();
                                // A link that became a download aborts its navigation and leaves
                                // the previous document on screen (or the initial blank one, on a
                                // tab's first navigation) while the shell shows the download URL.
                                let aborted = status == COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED;
                                if aborted {
                                    // `DownloadStarting` fires only after Chromium's async target
                                    // determination, so lease the tab now (before the settle script
                                    // can ask for it to be closed) and remember a user-requested chain.
                                    let now = Instant::now();
                                    shared.borrow_mut().downloads.arm_pending_start(tab, now);
                                    if nav.chain_host.get()
                                        || nav.chain_user.get()
                                        || (nav.popup_child.get() && !nav.committed_web.get())
                                    {
                                        nav.download_handoff.set(Some(now));
                                    }
                                }
                                let nav = Rc::clone(&nav);
                                let tx = tx.clone();
                                let shared_settle = Rc::clone(&shared);
                                super::controller::run_script(
                                    wv,
                                    &super::neterror::settle_script(&src, page.as_ref()),
                                    move |json| {
                                        let Ok(href) = serde_json::from_str::<String>(&json) else {
                                            return;
                                        };
                                        telemetry::log!(
                                            tab,
                                            "NAV-FAIL",
                                            format_args!("showing={href:?} aborted={aborted}"),
                                        );
                                        if href.is_empty() {
                                            // An error document is on screen for `src`.
                                            if is_web(&src) {
                                                nav.committed_web.set(true);
                                            }
                                            if aborted {
                                                // A real network error, not a download: drop the
                                                // lease so `sync_ops` reaps any parked controller
                                                // safely outside this COM callback.
                                                nav.download_handoff.set(None);
                                                shared_settle
                                                    .borrow_mut()
                                                    .downloads
                                                    .clear_pending_start(tab);
                                            }
                                            return;
                                        }
                                        if is_web(&href) {
                                            nav.committed_web.set(true);
                                        }
                                        // `Source` can't tell us the tab is stale: on a tab's first
                                        // navigation it stays `about:blank` while the shell already
                                        // shows the requested address, so always resync.
                                        if !aborted {
                                            return;
                                        }
                                        if nav.popup_child.get() && !nav.committed_web.get() {
                                            // A window opened only to start a download.
                                            let _ = tx.send(WebEvent::CloseRequested(tab));
                                        } else {
                                            let _ = tx.send(WebEvent::NavReverted(tab, href));
                                        }
                                    },
                                );
                            }
                        }
                        let restore = nav.restore_scroll.borrow_mut().take();
                        if let (Some(wv), Some((url, y))) = (sender.as_ref(), restore) {
                            super::controller::run_script(wv, &super::controller::restore_script(&url, y), |_| {});
                        }
                        let resume = nav.restore_media.borrow_mut().take();
                        if let (Some(wv), Some((url, secs))) = (sender.as_ref(), resume) {
                            super::controller::run_script(wv, &super::controller::media_script(&url, secs), |_| {});
                        }
                        let (back, fwd) = nav_flags(sender.as_ref());
                        let _ = tx.send(WebEvent::NavState {
                            tab,
                            loading: Some(false),
                            can_go_back: back,
                            can_go_forward: fwd,
                        });
                        Ok(())
                    })),
                    &mut token,
                );
            }
            {
                let tx = self.tx.clone();
                let source = Rc::clone(&source);
                let _ = webview.add_SourceChanged(
                    &SourceChangedEventHandler::create(Box::new(move |sender, _| {
                        if let Some(wv) = sender {
                            let mut uri = PWSTR::null();
                            if wv.Source(&mut uri).is_ok() {
                                let uri = take_pwstr(uri);
                                *source.borrow_mut() = uri.clone();
                                let _ = tx.send(WebEvent::UrlChanged(tab, uri));
                            }
                            let (back, fwd) = nav_flags(Some(&wv));
                            let _ = tx.send(WebEvent::NavState {
                                tab,
                                loading: None,
                                can_go_back: back,
                                can_go_forward: fwd,
                            });
                        }
                        Ok(())
                    })),
                    &mut token,
                );
            }
            {
                let tx = self.tx.clone();
                let _ = webview.add_DocumentTitleChanged(
                    &DocumentTitleChangedEventHandler::create(Box::new(move |sender, _| {
                        if let Some(wv) = sender {
                            let mut title = PWSTR::null();
                            if wv.DocumentTitle(&mut title).is_ok() {
                                let _ = tx.send(WebEvent::TitleChanged(tab, take_pwstr(title)));
                            }
                        }
                        Ok(())
                    })),
                    &mut token,
                );
            }

            // Favicons.
            if let Ok(wv15) = webview.cast::<ICoreWebView2_15>() {
                let tx = self.tx.clone();
                let _ = wv15.add_FaviconChanged(
                    &FaviconChangedEventHandler::create(Box::new(move |sender, _| {
                        if let Some(wv) = sender.and_then(|s| s.cast::<ICoreWebView2_15>().ok())
                        {
                            sync_favicon(&wv, tab, &tx);
                        }
                        Ok(())
                    })),
                    &mut token,
                );
            }

            // Popup guard first: a window opened without a user gesture, from a `$csp=sandbox`
            // document, to a `$popup`-listed target, or unrelated to the link just clicked never
            // opens (sized or not; pop-unders nearly always pass a size). Whatever is left is
            // hosted as a tab of its own, so `window.opener` flows (e.g. "Sign in with Google")
            // keep working while a `window.open('about:blank')` + redirect trampoline is still
            // caught by the navigation guard.
            {
                let tx = self.tx.clone();
                let shield = Rc::clone(&self.shield);
                let source = Rc::clone(&source);
                let nav = Rc::clone(&nav);
                let ctx = self.clone();
                let env = env.clone();
                let _ = webview.add_NewWindowRequested(
                    &NewWindowRequestedEventHandler::create(Box::new(move |sender, args| {
                        let Some(args) = args else { return Ok(()) };
                        let mut uri = PWSTR::null();
                        let uri = if args.Uri(&mut uri).is_ok() {
                            take_pwstr(uri)
                        } else {
                            String::new()
                        };
                        let lower = uri.to_ascii_lowercase();
                        let web = is_web(&uri);
                        if !web && !lower.is_empty() && lower != "about:blank" {
                            // Pages must not open internal/file URLs.
                            let _ = args.SetHandled(true);
                            return Ok(());
                        }
                        let page = source.borrow().clone();
                        telemetry::log!(
                            tab,
                            "NEWWIN",
                            format_args!(
                                "uri={uri:?} page={page:?} shield={} overlay_frame={}",
                                shield.is_enabled() && !shield.site_disabled(&page),
                                nav.overlay_frame.get()
                            ),
                        );
                        // An empty `about:blank` window opened from an overlay iframe is how the ad
                        // script gets a window it then points at the advert.
                        let blank = lower.is_empty() || lower == "about:blank";
                        if (web || (blank && nav.overlay_frame.get()))
                            && shield.is_enabled()
                            && !shield.site_disabled(&page)
                        {
                            let mut user = BOOL(0);
                            let _ = args.IsUserInitiated(&mut user);
                            let user = user.as_bool();
                            let frame = opener_frame_url(&args);
                            let mut openers = vec![page.as_str()];
                            openers.extend(frame.as_deref());
                            let sandboxed = frame
                                .as_deref()
                                .and_then(host_of)
                                .or_else(|| host_of(&page))
                                .is_some_and(|h| {
                                    nav.sandbox.borrow().get(&h).is_some_and(|p| p.no_popups)
                                });
                            // A click on one link, and a window for some unrelated third site.
                            let hijack = user
                                && nav.last_click.borrow().as_ref().is_some_and(|(at, href)| {
                                    at.elapsed() < guards::CLICK_WINDOW
                                        && shield.cross_site(&uri, &page)
                                        && shield.cross_site(&uri, href)
                                });
                            // A click on an invisible full-viewport layer that opens another site.
                            let glass = user && glass_click(&nav) && shield.cross_site(&uri, &page);
                            // `window.open` from inside a viewport-sized overlay iframe (the click
                            // never reached the top document, so no link/glass click was seen).
                            let overlay = user
                                && nav.overlay_frame.get()
                                && (blank || shield.cross_site(&uri, &page));
                            // A user gesture, yet no trusted click or key in the top document: it
                            // happened inside an embedded frame (an ad layer). Its window (opened by
                            // that frame, or relayed to the page by `postMessage`) must be for the
                            // frame's own site, like a sign-in or share widget, to be allowed.
                            let top_gesture = nav
                                .last_gesture
                                .get()
                                .is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(5));
                            // "Click anywhere": the click hit plain page content, not a link or a
                            // control, and a window for another site opened anyway.
                            let blind = user
                                && web
                                && blind_click(&nav)
                                && shield.cross_site(&uri, &page);
                            let overlay = overlay
                                || blind
                                || (user
                                    && web
                                    && !top_gesture
                                    && shield.cross_site(&uri, &page)
                                    && frame.as_deref().is_none_or(|f| {
                                        same_url(f, &page) || shield.cross_site(&uri, f)
                                    }));
                            // Plain domain rules (`||popads.net^`) count here too, unless the user
                            // clicked a link to that very site.
                            let listed = shield.check_popup(&uri, &openers)
                                || (!link_click_to(&nav, &shield, &uri)
                                    && openers
                                        .iter()
                                        .any(|o| shield.check_popup_domain(&uri, o)));
                            telemetry::log!(
                                tab,
                                "NEWWIN-DECIDE",
                                format_args!(
                                    "user={user} frame={frame:?} blind_click={blind} top_gesture={top_gesture} \
                                     last_gesture_ms={:?} link_click={:?} sandboxed={sandboxed} \
                                     hijack={hijack} glass={glass} overlay={overlay} listed={listed} \
                                     => {}",
                                    nav.last_gesture.get().map(|t| t.elapsed().as_millis()),
                                    nav.last_click
                                        .borrow()
                                        .as_ref()
                                        .map(|(t, h)| (t.elapsed().as_millis(), h.clone())),
                                    if !user || sandboxed || hijack || glass || overlay || listed {
                                        "BLOCK"
                                    } else {
                                        "ALLOW"
                                    }
                                ),
                            );
                            if !user || sandboxed || hijack || glass || overlay || listed {
                                if glass {
                                    zap_glass(sender.as_ref());
                                }
                                if overlay {
                                    nav.overlay_frame.set(false);
                                    zap_overlay(sender.as_ref());
                                }
                                let _ = args.SetHandled(true);
                                *nav.last_popup_block.borrow_mut() =
                                    Some((Instant::now(), uri.clone()));
                                let _ = tx.send(WebEvent::AdBlocked(tab));
                                let _ = tx.send(WebEvent::BlockLog {
                                    kind: BlockKind::Popup,
                                    url: uri.clone(),
                                    resource: "",
                                    page: page.clone(),
                                });
                                let _ = tx.send(WebEvent::Blocked {
                                    tab,
                                    popup: true,
                                    url: uri,
                                });
                                return Ok(());
                            }
                            *nav.last_popup_ok.borrow_mut() = Some((Instant::now(), uri.clone()));
                        }
                        if ctx.host_popup(&env, tab, &page, &uri, &args) {
                            return Ok(());
                        }
                        // Couldn't take the window over: links become plain tabs, anything
                        // else keeps WebView2's own window.
                        let mut has_size = BOOL(0);
                        if let Ok(features) = args.WindowFeatures() {
                            let _ = features.HasSize(&mut has_size);
                        }
                        if web && !has_size.as_bool() {
                            let _ = args.SetHandled(true);
                            let _ = tx.send(WebEvent::OpenInNewTab(uri));
                        }
                        Ok(())
                    })),
                    &mut token,
                );
            }

            // Frames, notification prompts, external-app launches and drive-by downloads.
            guards::hook_frames(
                webview,
                FrameCtx {
                    shield: Rc::clone(&self.shield),
                    nav: Rc::clone(&nav),
                    source: Rc::clone(&source),
                    tab,
                },
            );
            guards::register_extra_guards(webview, &self.shield, &source, &self.net, tab, &self.tx);
            // Custom HTTP/HTTPS proxy credentials (answered once per proxy URI to prevent 407 loops).
            if let Some(proxy) = &self.net.proxy
                && let Some((user, pass)) = proxy.auth.clone()
                && let Ok(wv10) = webview.cast::<ICoreWebView2_10>()
            {
                let proxy_host = proxy.host.clone();
                let tried: Rc<Cell<bool>> = Rc::new(Cell::new(false));
                let _ = wv10.add_BasicAuthenticationRequested(
                    &BasicAuthenticationRequestedEventHandler::create(Box::new(move |_, args| {
                        let Some(args) = args else { return Ok(()) };
                        let mut uri_raw = PWSTR::null();
                        if args.Uri(&mut uri_raw).is_err() {
                            return Ok(());
                        }
                        let uri = take_pwstr(uri_raw);
                        if !uri.to_ascii_lowercase().contains(&proxy_host.to_ascii_lowercase()) {
                            return Ok(());
                        }
                        if tried.replace(true) {
                            return Ok(());
                        }
                        if let Ok(resp) = args.Response() {
                            let u = HSTRING::from(&user);
                            let p = HSTRING::from(&pass);
                            let _ = resp.SetUserName(PCWSTR(u.as_ptr()));
                            let _ = resp.SetPassword(PCWSTR(p.as_ptr()));
                        }
                        Ok(())
                    })),
                    &mut token,
                );
            }
            super::downloads::register_download_handler(
                webview,
                &self.shared,
                &self.shield,
                &nav,
                &source,
                &self.tx,
                tab,
            );
            super::cdp::attach(
                webview,
                tab,
                super::cdp::NetShield::new(Rc::clone(&self.shield), Rc::clone(&source), self.tx.clone()),
            );

            {
                let tx = self.tx.clone();
                let _ = webview.add_WindowCloseRequested(
                    &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                        let _ = tx.send(WebEvent::CloseRequested(tab));
                        Ok(())
                    })),
                    &mut token,
                );
            }

            {
                let tx = self.tx.clone();
                let _ = webview.add_ContainsFullScreenElementChanged(
                    &ContainsFullScreenElementChangedEventHandler::create(Box::new(
                        move |sender, _| {
                            if let Some(wv) = sender {
                                let mut full = BOOL(0);
                                let _ = wv.ContainsFullScreenElement(&mut full);
                                let _ = tx.send(WebEvent::Fullscreen(full.as_bool()));
                            }
                            Ok(())
                        },
                    )),
                    &mut token,
                );
            }

            if let Ok(wv8) = webview.cast::<ICoreWebView2_8>() {
                fn emit_audio(tab: u64, wv8: &ICoreWebView2_8, tx: &super::EventTx) {
                    let mut playing = BOOL(0);
                    let mut muted = BOOL(0);
                    unsafe {
                        let _ = wv8.IsDocumentPlayingAudio(&mut playing);
                        let _ = wv8.IsMuted(&mut muted);
                    }
                    let _ = tx.send(WebEvent::AudioState {
                        tab,
                        playing: playing.as_bool(),
                        muted: muted.as_bool(),
                    });
                }
                let tx_play = self.tx.clone();
                let wv8_play = wv8.clone();
                let _ = wv8.add_IsDocumentPlayingAudioChanged(
                    &IsDocumentPlayingAudioChangedEventHandler::create(Box::new(move |_, _| {
                        emit_audio(tab, &wv8_play, &tx_play);
                        Ok(())
                    })),
                    &mut token,
                );
                let tx_mute = self.tx.clone();
                let wv8_mute = wv8.clone();
                let _ = wv8.add_IsMutedChanged(
                    &IsMutedChangedEventHandler::create(Box::new(move |_, _| {
                        emit_audio(tab, &wv8_mute, &tx_mute);
                        Ok(())
                    })),
                    &mut token,
                );
            }

            // Browser shortcuts pressed while the page has focus.
            forward_shortcuts(controller, self.tx.clone());

            // Add "Open link in Incognito/Tor window" to the native right-click menu on links.
            if let Ok(wv11) = webview.cast::<ICoreWebView2_11>()
                && let Ok(env9) = env.cast::<ICoreWebView2Environment9>()
            {
                let tx = self.tx.clone();
                let is_tor = self.net.tor;
                let _ = wv11.add_ContextMenuRequested(
                    &ContextMenuRequestedEventHandler::create(Box::new(move |_, args| {
                        let Some(args) = args else { return Ok(()) };
                        let Ok(target) = args.ContextMenuTarget() else { return Ok(()) };
                        let mut has_link = BOOL(0);
                        if target.HasLinkUri(&mut has_link).is_err() || !has_link.as_bool() {
                            return Ok(());
                        }
                        let mut raw = PWSTR::null();
                        if target.LinkUri(&mut raw).is_err() {
                            return Ok(());
                        }
                        let uri = take_pwstr(raw);
                        if !(uri.starts_with("http://") || uri.starts_with("https://")) {
                            return Ok(());
                        }
                        let Ok(items) = args.MenuItems() else { return Ok(()) };
                        let label = if is_tor {
                            w!("Open link in Tor window")
                        } else {
                            w!("Open link in Incognito window")
                        };
                        let Ok(custom) = env9.CreateContextMenuItem(
                            label,
                            None,
                            COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND,
                        ) else {
                            return Ok(());
                        };
                        let tx_click = tx.clone();
                        let mut item_token = 0i64;
                        let _ = custom.add_CustomItemSelected(
                            &CustomItemSelectedEventHandler::create(Box::new(move |_, _| {
                                let ev = if is_tor {
                                    WebEvent::OpenInTor(uri.clone())
                                } else {
                                    WebEvent::OpenInIncognito(uri.clone())
                                };
                                let _ = tx_click.send(ev);
                                Ok(())
                            })),
                            &mut item_token,
                        );
                        // Insert right after "Open link in new window/tab" when present.
                        let mut count = 0u32;
                        let _ = items.Count(&mut count);
                        let mut insert_at = count.min(1);
                        for i in 0..count {
                            if let Ok(existing) = items.GetValueAtIndex(i) {
                                let mut name_raw = PWSTR::null();
                                if existing.Name(&mut name_raw).is_ok() {
                                    let name = take_pwstr(name_raw);
                                    if name == "openLinkInNewWindow" {
                                        insert_at = i + 1;
                                        break;
                                    }
                                    if name == "openLinkInNewTab" {
                                        insert_at = i + 1;
                                    }
                                }
                            }
                        }
                        let _ = items.InsertValueAtIndex(insert_at, &custom);
                        Ok(())
                    })),
                    &mut token,
                );
            }

            {
                let tx = self.tx.clone();
                let _ = controller.add_ZoomFactorChanged(
                    &ZoomFactorChangedEventHandler::create(Box::new(move |sender, _| {
                        if let Some(ctrl) = sender {
                            let mut factor = 1.0f64;
                            if ctrl.ZoomFactor(&mut factor).is_ok() {
                                let _ = tx.send(WebEvent::ZoomChanged(tab, factor));
                            }
                        }
                        Ok(())
                    })),
                    &mut token,
                );
            }

            // Clicking into the page must clear the address bar's focus ring.
            {
                let tx = self.tx.clone();
                let _ = controller.add_GotFocus(
                    &FocusChangedEventHandler::create(Box::new(move |_, _| {
                        let _ = tx.send(WebEvent::PageFocused);
                        Ok(())
                    })),
                    &mut token,
                );
            }

            // Crash recovery: reload once if the renderer dies (not in a tight loop).
            {
                let last_crash: Rc<std::cell::Cell<Option<Instant>>> = Rc::default();
                let _ = webview.add_ProcessFailed(
                    &ProcessFailedEventHandler::create(Box::new(move |sender, args| {
                        let Some(args) = args else { return Ok(()) };
                        let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                        let _ = args.ProcessFailedKind(&mut kind);
                        telemetry::log!(tab, "PROCESS-FAILED", format_args!("kind={}", kind.0));
                        if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED {
                            let recent = last_crash
                                .get()
                                .is_some_and(|t| t.elapsed() < Duration::from_secs(10));
                            last_crash.set(Some(Instant::now()));
                            if !recent && let Some(wv) = sender {
                                telemetry::nav_started(tab, "crash reload");
                                let _ = wv.Reload();
                            }
                        }
                        Ok(())
                    })),
                    &mut token,
                );
            }
        }
    }
}

pub(super) fn nav_flags(wv: Option<&ICoreWebView2>) -> (bool, bool) {
    let Some(wv) = wv else { return (false, false) };
    unsafe {
        let mut back = BOOL(0);
        let mut fwd = BOOL(0);
        let _ = wv.CanGoBack(&mut back);
        let _ = wv.CanGoForward(&mut fwd);
        (back.as_bool(), fwd.as_bool())
    }
}

pub(super) fn resource_type(ctx: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> &'static str {
    match ctx {
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT => "document",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET => "stylesheet",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE => "image",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA => "media",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT => "script",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT => "font",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING => "ping",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET => "websocket",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST
        | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH
        | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_EVENT_SOURCE => "xmlhttprequest",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_OTHER => "other",
        _ => "other",
    }
}
fn is_pdf_url(uri: &str) -> bool {
    url::Url::parse(uri)
        .ok()
        .is_some_and(|u| u.path().to_ascii_lowercase().ends_with(".pdf"))
}

/// Returns `Some(None)` to strip `Referer` (HTTPS -> HTTP downgrade), `Some(Some(origin))` to
/// trim a cross-origin `Referer` down to its origin, or `None` to leave it untouched.
pub(super) fn trim_cross_origin_referer(referer: &str, target: &str) -> Option<Option<String>> {
    let ref_url = url::Url::parse(referer).ok()?;
    let target_url = url::Url::parse(target).ok()?;
    if ref_url.origin() == target_url.origin() {
        return None;
    }
    if ref_url.scheme() == "https" && target_url.scheme() == "http" {
        return Some(None);
    }
    let origin = ref_url.origin().ascii_serialization();
    if origin == "null" {
        return Some(None);
    }
    let trimmed = format!("{origin}/");
    if referer == trimmed {
        None
    } else {
        Some(Some(trimmed))
    }
}

/// Upgrades an eligible public `http://` URL to `https://` for HTTPS-First mode.
/// Skips loopback, RFC1918 LAN IPs, `.onion`, `.local`, `.localhost`, and non-`http://` schemes.
pub(super) fn https_first_upgrade_url(uri: &str) -> Option<String> {
    let mut parsed = url::Url::parse(uri).ok()?;
    if parsed.scheme() != "http" {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".onion")
        || host.ends_with(".local")
    {
        return None;
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
        let exempt = match ip {
            std::net::IpAddr::V4(v4) => {
                v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified()
            }
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback() || v6.is_unspecified() || (v6.segments()[0] & 0xfe00) == 0xfc00
            }
        };
        if exempt {
            return None;
        }
    }
    parsed.set_scheme("https").ok()?;
    Some(parsed.to_string())
}

/// True when a `NavigationStarting` request carries a body (e.g. form POST), so HTTPS-First
/// must not cancel and re-issue it as a GET.
unsafe fn has_request_body(args: &ICoreWebView2NavigationStartingEventArgs) -> bool {
    let Ok(headers) = (unsafe { args.RequestHeaders() }) else {
        return false;
    };
    let mut has_ct = BOOL(0);
    let mut has_cl = BOOL(0);
    let _ = unsafe { headers.Contains(w!("Content-Type"), &mut has_ct) };
    let _ = unsafe { headers.Contains(w!("Content-Length"), &mut has_cl) };
    has_ct.as_bool() || has_cl.as_bool()
}

/// WebView2 error statuses that warrant falling back from an auto-upgraded `https://` URL to the
/// original `http://` URL (TLS cert errors, unreachable TLS port, reset/timeout, bad response).
fn is_https_fallback_error(status: COREWEBVIEW2_WEB_ERROR_STATUS) -> bool {
    matches!(status.0, 1..=10 | 12 | 15)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_cross_origin_referer_and_strips_downgrades() {
        // Same-origin: leave untouched.
        assert_eq!(
            trim_cross_origin_referer("https://a.com/secret/page?x=1", "https://a.com/api"),
            None
        );
        // Cross-origin HTTPS -> HTTPS: trim to origin only.
        assert_eq!(
            trim_cross_origin_referer("https://a.com/secret/page?x=1", "https://b.com/img.png"),
            Some(Some("https://a.com/".into()))
        );
        // HTTPS -> HTTP downgrade: strip completely.
        assert_eq!(
            trim_cross_origin_referer("https://a.com/secret", "http://b.com/"),
            Some(None)
        );
    }

    #[test]
    fn https_first_upgrades_public_http_and_exempts_local_and_onion() {
        assert_eq!(
            https_first_upgrade_url("http://example.com/path?a=1"),
            Some("https://example.com/path?a=1".into())
        );
        assert_eq!(https_first_upgrade_url("https://example.com/"), None);
        assert_eq!(https_first_upgrade_url("http://localhost:8080/"), None);
        assert_eq!(https_first_upgrade_url("http://127.0.0.1:3000/"), None);
        assert_eq!(https_first_upgrade_url("http://[::1]:8000/"), None);
        assert_eq!(https_first_upgrade_url("http://192.168.1.1/admin"), None);
        assert_eq!(https_first_upgrade_url("http://printer.local/"), None);
        assert_eq!(
            https_first_upgrade_url("http://duckduckgogg42xjoc72x3sjasowoarfbgcmvfimaftt6twagswzczad.onion/"),
            None
        );
    }
}
