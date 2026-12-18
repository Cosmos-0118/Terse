//! The shared Start Page web view: one WebView2 reused by every New Tab when the user picked a
//! custom theme (HTML/CSS/JS served from `<data dir>/themes/<id>` through virtual host names).
//!
//! It deliberately bypasses the tab machinery: no ad filter and no page guards (it only ever
//! shows the user's own files), but a stricter sandbox of its own. Unless the theme opts in with
//! `allow_network`, every request leaving the three virtual hosts is answered with 403, and
//! navigations and popups are turned into ordinary tab navigations by the shell.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;
use std::time::{Duration, Instant};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_COLOR, COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
    COREWEBVIEW2_PROCESS_FAILED_KIND, COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
    COREWEBVIEW2_WEB_ERROR_STATUS, COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL, ICoreWebView2, ICoreWebView2Controller,
    ICoreWebView2Controller2, ICoreWebView2Environment, ICoreWebView2_3,
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, FocusChangedEventHandler,
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, ProcessFailedEventHandler, TrySuspendCompletedHandler,
    WebMessageReceivedEventHandler,
    WebResourceRequestedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows_core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR, w};

use super::controller::{Live, apply_bounds, apply_visibility, set_memory_level};
use super::environment::ControllerCtx;
use super::guards::is_web;
use super::{PhysicalRect, WebEvent, WebViewHost};
use crate::model::themes::{self, EDITOR_HOST, EFFECTS_HOST, SDK_HOST, START_HOST};

/// Hidden for this long, the web view is suspended (timers and scripts frozen).
const SUSPEND_AFTER: Duration = Duration::from_secs(20);
/// Messages from the page larger than this are ignored (theme files are up to 512 KB).
const MAX_MESSAGE: usize = 1024 * 1024;
/// Saves in the editor snapshot the theme first, at most this often.
const SNAPSHOT_EVERY: Duration = Duration::from_secs(60);
/// A visible Start Page that has not finished loading after this long is rebuilt.
const LOAD_TIMEOUT: Duration = Duration::from_secs(15);
/// A web view whose creation callback never arrives is abandoned after this long.
const CREATE_TIMEOUT: Duration = Duration::from_secs(10);
/// Failures closer together than this count as one streak and back off.
const FAILURE_STREAK: Duration = Duration::from_secs(60);

/// What the shared web view shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartView<'a> {
    /// The theme's own Start Page.
    Theme(&'a str),
    /// The code editor for the theme.
    Editor(&'a str),
}

impl<'a> StartView<'a> {
    fn id(self) -> &'a str {
        match self {
            StartView::Theme(id) | StartView::Editor(id) => id,
        }
    }

    fn editor(self) -> bool {
        matches!(self, StartView::Editor(_))
    }
}

/// Where the shared web view stands. `Shared` owns one.
#[derive(Default)]
pub(super) struct StartPage {
    live: Option<Live>,
    creating: bool,
    visible: bool,
    /// The native view is actually shown: only once its page has loaded, so the shell colour
    /// is what you see until then.
    shown: bool,
    bounds: Option<PhysicalRect>,
    /// What the web view currently shows: `(is the editor, theme id)`.
    view: Option<(bool, String)>,
    /// Theme the editor reads and writes (set while the editor is shown).
    editor_theme: Rc<RefCell<Option<String>>>,
    last_snapshot: Rc<Cell<Option<Instant>>>,
    /// Page background colour (shown until the page paints).
    bg: [u8; 3],
    /// JSON pushed to the page after every load (shortcuts, theme colours).
    init: Rc<RefCell<String>>,
    /// The current theme lets the page reach the internet.
    allow_network: Rc<Cell<bool>>,
    hidden_since: Option<Instant>,
    suspended: bool,
    /// The page finished loading, so messages can be posted to it.
    loaded: Rc<Cell<bool>>,
    /// Set (from web view callbacks) when the view is broken (renderer or GPU process died,
    /// the page failed to load): the next `start_page_sync` throws it away and builds a new one.
    failed: Rc<Cell<bool>>,
    /// Don't build a new web view before this (backoff while it keeps failing).
    retry_after: Option<Instant>,
    failures: u32,
    last_failure: Option<Instant>,
    creating_since: Option<Instant>,
    /// Since when the visible page has been waiting to finish loading.
    pending_since: Option<Instant>,
}

fn is_own_host(host: &str) -> bool {
    [START_HOST, SDK_HOST, EFFECTS_HOST, EDITOR_HOST].contains(&host)
}

fn host_of_uri(uri: &str) -> &str {
    let rest = uri.split_once("://").map_or(uri, |(_, r)| r);
    let end = rest.find(['/', '?', '#', ':']).unwrap_or(rest.len());
    &rest[..end]
}

fn map_folder(wv3: &ICoreWebView2_3, host: &str, folder: &std::path::Path) {
    let _ = std::fs::create_dir_all(folder);
    let h = HSTRING::from(host);
    let f = HSTRING::from(folder.as_os_str());
    unsafe {
        let _ = wv3.SetVirtualHostNameToFolderMapping(
            PCWSTR(h.as_ptr()),
            PCWSTR(f.as_ptr()),
            COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
        );
    }
}

fn view_url(editor: bool) -> HSTRING {
    HSTRING::from(if editor {
        format!("https://{EDITOR_HOST}/index.html")
    } else {
        format!("https://{START_HOST}/index.html")
    })
}

fn cdp(webview: &ICoreWebView2, method: &str, params: &str) {
    let m = HSTRING::from(method);
    let p = HSTRING::from(params);
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
    unsafe {
        let _ = webview.CallDevToolsProtocolMethod(PCWSTR(m.as_ptr()), PCWSTR(p.as_ptr()), &done);
    }
}

fn post_json(webview: &ICoreWebView2, json: &str) {
    let h = HSTRING::from(json);
    unsafe {
        let _ = webview.PostWebMessageAsJson(PCWSTR(h.as_ptr()));
    }
}

fn set_background(controller: &ICoreWebView2Controller, rgb: [u8; 3]) {
    if let Ok(c2) = controller.cast::<ICoreWebView2Controller2>() {
        unsafe {
            let _ = c2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                A: 255,
                R: rgb[0],
                G: rgb[1],
                B: rgb[2],
            });
        }
    }
}

/// Reloads ignoring the HTTP cache, so edited theme files show up.
fn hard_reload(webview: &ICoreWebView2) {
    let m = HSTRING::from("Page.reload");
    let p = HSTRING::from(r#"{"ignoreCache":true}"#);
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
    unsafe {
        if webview
            .CallDevToolsProtocolMethod(PCWSTR(m.as_ptr()), PCWSTR(p.as_ptr()), &done)
            .is_err()
        {
            let _ = webview.Reload();
        }
    }
}

impl StartPage {
    /// Close the web view and forget everything about it, keeping what outlives a view (the
    /// shared handles its callbacks hold and the failure backoff).
    fn reset(&mut self) {
        if let Some(live) = self.live.take() {
            unsafe {
                let _ = live.controller.SetIsVisible(false);
                let _ = live.controller.Close();
            }
        }
        *self = StartPage {
            init: self.init.clone(),
            allow_network: self.allow_network.clone(),
            loaded: self.loaded.clone(),
            editor_theme: self.editor_theme.clone(),
            last_snapshot: self.last_snapshot.clone(),
            failed: self.failed.clone(),
            retry_after: self.retry_after,
            failures: self.failures,
            last_failure: self.last_failure,
            ..StartPage::default()
        };
        self.loaded.set(false);
    }

    /// Record a failure: the next web view is built after a growing delay (0, 2, 5, then 15 s).
    fn schedule_retry(&mut self) {
        let now = Instant::now();
        let streak = self.last_failure.is_some_and(|t| now.duration_since(t) < FAILURE_STREAK);
        self.failures = if streak { self.failures.saturating_add(1) } else { 1 };
        self.last_failure = Some(now);
        let delay = match self.failures {
            1 => 0,
            2 => 2,
            3 => 5,
            _ => 15,
        };
        self.retry_after = (delay > 0).then(|| now + Duration::from_secs(delay));
    }

    fn may_create(&self) -> bool {
        self.retry_after.is_none_or(|t| Instant::now() >= t)
    }

    pub(super) fn webview(&self) -> Option<ICoreWebView2> {
        self.live.as_ref().map(|l| l.webview.clone())
    }
    fn push_visibility(&self) {
        if let Some(live) = &self.live
            && self.loaded.get()
        {
            post_json(&live.webview, &format!(r#"{{"type":"visibility","visible":{}}}"#, self.visible));
        }
    }
}

impl WebViewHost {
    /// Keeps the shared Start Page in step with the shell. Call every frame: `view` is what to show
    /// (`None` closes the web view), `rect` where it should be shown (`None` hides it).
    pub fn start_page_sync(&mut self, view: Option<StartView<'_>>, rect: Option<PhysicalRect>, bg: [u8; 3]) {
        if self.net.incognito {
            return;
        }
        let env = {
            let sh = self.shared.borrow();
            match &sh.env {
                super::controller::EnvState::Ready(env) => Some(env.clone()),
                _ => None,
            }
        };
        let mut create_for: Option<(bool, String)> = None;
        {
            let mut sh = self.shared.borrow_mut();
            let sp = &mut sh.start;
            let Some(view) = view else {
                sp.reset();
                sp.failed.set(false);
                return;
            };
            // A broken web view (dead renderer/GPU process, failed load) is never repaired in
            // place: drop it and build a fresh one below.
            if sp.failed.replace(false) {
                sp.reset();
                sp.schedule_retry();
            }
            if sp.creating && sp.creating_since.is_some_and(|t| t.elapsed() >= CREATE_TIMEOUT) {
                sp.creating = false;
                sp.schedule_retry();
            }
            if sp.bg != bg {
                sp.bg = bg;
                if let Some(live) = &sp.live {
                    set_background(&live.controller, bg);
                }
            }
            match &sp.live {
                None => {
                    if rect.is_some() && !sp.creating && env.is_some() && sp.may_create() {
                        sp.creating = true;
                        sp.creating_since = Some(Instant::now());
                        create_for = Some((view.editor(), view.id().to_string()));
                    }
                }
                Some(live) => {
                    if sp.view.as_ref().map(|(e, id)| (*e, id.as_str())) != Some((view.editor(), view.id())) {
                        sp.view = Some((view.editor(), view.id().to_string()));
                        *sp.editor_theme.borrow_mut() = view.editor().then(|| view.id().to_string());
                        sp.loaded.set(false);
                        if let Ok(wv3) = live.webview.cast::<ICoreWebView2_3>() {
                            map_folder(&wv3, START_HOST, &themes::dir(view.id()));
                        }
                        sp.allow_network.set(!view.editor() && themes::manifest(view.id()).allow_network);
                        let url = view_url(view.editor());
                        unsafe {
                            let _ = live.webview.Navigate(PCWSTR(url.as_ptr()));
                        }
                    }
                    if let Some(r) = rect
                        && sp.bounds != Some(r)
                    {
                        sp.bounds = Some(r);
                        apply_bounds(live, r);
                    }
                    let show = rect.is_some();
                    if show != sp.visible {
                        sp.visible = show;
                        sp.shown = show && sp.loaded.get();
                        apply_visibility(live, sp.shown);
                        if show {
                            sp.hidden_since = None;
                            sp.suspended = false;
                        } else {
                            sp.hidden_since = Some(Instant::now());
                        }
                        sp.push_visibility();
                    }
                    // Self-heal: loaded and wanted on screen, but still hidden (the reveal in
                    // the load callback is skipped when the state is borrowed at that moment).
                    if sp.visible && !sp.shown && sp.loaded.get() {
                        sp.shown = true;
                        apply_visibility(live, true);
                        sp.push_visibility();
                    }
                }
            }
        }
        if let (Some((editor, theme)), Some(env)) = (create_for, env) {
            self.shared.borrow_mut().start.view = Some((editor, theme.clone()));
            self.ctx().create_start_page(&env, editor, &theme, rect);
        }
    }

    /// The JSON the page receives after each load (shortcuts, colours); sent now if it is loaded.
    pub fn start_page_set_init(&mut self, json: String) {
        let sh = self.shared.borrow();
        let sp = &sh.start;
        if *sp.init.borrow() == json {
            return;
        }
        *sp.init.borrow_mut() = json.clone();
        if let Some(live) = &sp.live
            && sp.loaded.get()
        {
            post_json(&live.webview, &json);
        }
    }

    /// Reload the Start Page from disk (after the theme's files changed).
    pub fn start_page_reload(&mut self) {
        let mut sh = self.shared.borrow_mut();
        let sp = &mut sh.start;
        if let Some((editor, theme)) = sp.view.clone() {
            sp.allow_network.set(!editor && themes::manifest(&theme).allow_network);
        }
        if let Some(live) = &sp.live {
            sp.loaded.set(false);
            hard_reload(&live.webview);
        }
    }

    pub fn start_page_live(&self) -> bool {
        self.shared.borrow().start.live.is_some()
    }

    /// Nothing is pending on the Start Page: if it is wanted on screen it exists, has loaded
    /// and is shown; if not, it is hidden. While it is not settled, `start_page_sync` must keep
    /// being called every frame.
    pub fn start_page_settled(&self, wanted: bool) -> bool {
        let sh = self.shared.borrow();
        let sp = &sh.start;
        if sp.creating || sp.failed.get() {
            return false;
        }
        match &sp.live {
            None => !wanted,
            Some(_) if wanted => sp.visible && sp.shown && sp.loaded.get(),
            Some(_) => !sp.visible,
        }
    }

    /// Suspend the Start Page once it has been hidden a while. Returns when it next needs a call.
    pub fn start_page_maintain(&mut self) -> Option<Duration> {
        let mut sh = self.shared.borrow_mut();
        let sp = &mut sh.start;
        let now = Instant::now();
        let Some(live) = &sp.live else {
            // Waiting out the backoff before the next web view.
            sp.pending_since = None;
            return sp.retry_after.and_then(|t| t.checked_duration_since(now)).filter(|d| !d.is_zero());
        };
        let mut next: Option<Duration> = None;
        let mut soonest = |d: Duration| next = Some(next.map_or(d, |n| n.min(d)));

        // Watchdog: a page the user is waiting for must finish loading.
        if sp.visible && !sp.loaded.get() {
            let waited = now.duration_since(*sp.pending_since.get_or_insert(now));
            if waited >= LOAD_TIMEOUT {
                sp.pending_since = None;
                sp.failed.set(true);
                soonest(Duration::from_millis(50));
            } else {
                soonest(LOAD_TIMEOUT - waited);
            }
        } else {
            sp.pending_since = None;
        }

        if let Some(since) = sp.hidden_since
            && !sp.suspended
        {
            let hidden_for = since.elapsed();
            if hidden_for < SUSPEND_AFTER {
                soonest(SUSPEND_AFTER - hidden_for);
            } else {
                set_memory_level(live, false);
                if let Ok(wv3) = live.webview.cast::<ICoreWebView2_3>() {
                    sp.suspended = true;
                    let handler = TrySuspendCompletedHandler::create(Box::new(|_, _| Ok(())));
                    unsafe {
                        let _ = wv3.TrySuspend(&handler);
                    }
                }
            }
        }
        next
    }
}

impl ControllerCtx {
    pub(super) fn create_start_page(
        &self,
        env: &ICoreWebView2Environment,
        editor: bool,
        theme: &str,
        rect: Option<PhysicalRect>,
    ) {
        let ctx = self.clone();
        let theme = theme.to_string();
        let handler = webview2_com::CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |res, controller| {
                let Some(controller) = controller.filter(|_| res.is_ok()) else {
                    let mut sh = ctx.shared.borrow_mut();
                    sh.start.creating = false;
                    sh.start.schedule_retry();
                    return Ok(());
                };
                ctx.attach_start_page(editor, &theme, controller, rect);
                Ok(())
            },
        ));
        unsafe {
            if env
                .CreateCoreWebView2Controller(HWND(self.parent as *mut c_void), &handler)
                .is_err()
            {
                let mut sh = self.shared.borrow_mut();
                sh.start.creating = false;
                sh.start.schedule_retry();
            }
        }
    }

    fn attach_start_page(
        &self,
        editor: bool,
        theme: &str,
        controller: ICoreWebView2Controller,
        rect: Option<PhysicalRect>,
    ) {
        let Ok(webview) = (unsafe { controller.CoreWebView2() }) else {
            unsafe {
                let _ = controller.Close();
            }
            let mut sh = self.shared.borrow_mut();
            sh.start.creating = false;
            sh.start.schedule_retry();
            return;
        };
        let (init, allow_network, loaded, bg, editor_theme, last_snapshot, failed) = {
            let sh = self.shared.borrow();
            let sp = &sh.start;
            (
                sp.init.clone(),
                sp.allow_network.clone(),
                sp.loaded.clone(),
                sp.bg,
                sp.editor_theme.clone(),
                sp.last_snapshot.clone(),
                sp.failed.clone(),
            )
        };
        allow_network.set(!editor && themes::manifest(theme).allow_network);
        *editor_theme.borrow_mut() = editor.then(|| theme.to_string());
        loaded.set(false);
        set_background(&controller, bg);

        unsafe {
            if let Ok(settings) = webview.Settings() {
                let _ = settings.SetIsStatusBarEnabled(false);
                let _ = settings.SetIsZoomControlEnabled(false);
            }
            if let Ok(wv3) = webview.cast::<ICoreWebView2_3>() {
                map_folder(&wv3, START_HOST, &themes::dir(theme));
                map_folder(&wv3, SDK_HOST, &themes::sdk_dir());
                map_folder(&wv3, EFFECTS_HOST, &themes::effects_dir());
                map_folder(&wv3, EDITOR_HOST, &themes::sdk_dir().join("editor"));
            }
            // Files are read straight from disk on every load; never serve a stale copy.
            cdp(&webview, "Network.enable", "{}");
            cdp(&webview, "Network.setCacheDisabled", r#"{"cacheDisabled":true}"#);
            super::guards::add_script(&webview, themes::BRIDGE_JS, |_| {});

            let mut token = Default::default();

            // Network sandbox: only the three virtual hosts, unless the theme opts in.
            let env_for_resp = {
                use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_2;
                webview.cast::<ICoreWebView2_2>().ok().and_then(|w2| w2.Environment().ok())
            };
            let allow = allow_network.clone();
            let _ = webview.AddWebResourceRequestedFilter(w!("http://*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL);
            let _ = webview.AddWebResourceRequestedFilter(w!("https://*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL);
            let _ = webview.add_WebResourceRequested(
                &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    if allow.get() {
                        return Ok(());
                    }
                    let Ok(req) = args.Request() else { return Ok(()) };
                    let mut uri = PWSTR::null();
                    if req.Uri(&mut uri).is_err() {
                        return Ok(());
                    }
                    let uri = take_pwstr(uri);
                    if is_own_host(host_of_uri(&uri)) {
                        return Ok(());
                    }
                    if let Some(env) = &env_for_resp
                        && let Some(stream) = SHCreateMemStream(Some(b"blocked"))
                        && let Ok(resp) = env.CreateWebResourceResponse(
                            &stream,
                            403,
                            w!("Blocked"),
                            w!("Content-Type: text/plain"),
                        )
                    {
                        let _ = args.SetResponse(&resp);
                    }
                    Ok(())
                })),
                &mut token,
            );

            // Links leave the Start Page as ordinary navigations in the active tab.
            let tx = self.tx.clone();
            let _ = webview.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut uri = PWSTR::null();
                    if args.Uri(&mut uri).is_err() {
                        return Ok(());
                    }
                    let uri = take_pwstr(uri);
                    if uri.starts_with("data:") || uri.starts_with("blob:") || uri == "about:blank" {
                        return Ok(());
                    }
                    if !is_own_host(host_of_uri(&uri)) {
                        let _ = args.SetCancel(true);
                        if is_web(&uri) {
                            let _ = tx.send(WebEvent::StartNavigate { url: uri, new_tab: false });
                        }
                    }
                    Ok(())
                })),
                &mut token,
            );
            let tx = self.tx.clone();
            let _ = webview.add_NewWindowRequested(
                &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let _ = args.SetHandled(true);
                    let mut uri = PWSTR::null();
                    if args.Uri(&mut uri).is_ok() {
                        let uri = take_pwstr(uri);
                        if is_web(&uri) {
                            let _ = tx.send(WebEvent::StartNavigate { url: uri, new_tab: true });
                        }
                    }
                    Ok(())
                })),
                &mut token,
            );

            // Crash recovery: a dead renderer or GPU process leaves the page blank for good, so
            // flag the view for rebuilding (done by `start_page_sync`, never from this callback).
            let failed_c = failed.clone();
            let tx = self.tx.clone();
            let _ = webview.add_ProcessFailed(
                &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                    let _ = args.ProcessFailedKind(&mut kind);
                    if [
                        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
                        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
                        COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED,
                        COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED,
                    ]
                    .contains(&kind)
                    {
                        failed_c.set(true);
                        let _ = tx.send(WebEvent::StartPageReady); // wakes the shell
                    }
                    Ok(())
                })),
                &mut token,
            );

            // Page loaded: hand it the current shortcuts / colours / visibility.
            let init_c = init.clone();
            let loaded_c = loaded.clone();
            let failed_c = failed.clone();
            let tx = self.tx.clone();
            let shared = Rc::clone(&self.shared);
            let _ = webview.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                    // A load that really failed (not one superseded by a newer navigation).
                    if let Some(args) = args {
                        let mut ok = BOOL(1);
                        let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                        let _ = args.IsSuccess(&mut ok);
                        let _ = args.WebErrorStatus(&mut status);
                        if !ok.as_bool() && status != COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED {
                            failed_c.set(true);
                            let _ = tx.send(WebEvent::StartPageReady);
                            return Ok(());
                        }
                    }
                    loaded_c.set(true);
                    // Loaded: reveal the view now if the shell wants it on screen.
                    if let Ok(mut sh) = shared.try_borrow_mut() {
                        let sp = &mut sh.start;
                        if sp.visible
                            && !sp.shown
                            && let Some(live) = &sp.live
                        {
                            apply_visibility(live, true);
                            sp.shown = true;
                            sp.push_visibility();
                        }
                    }
                    if let Some(wv) = sender {
                        let json = init_c.borrow();
                        if !json.is_empty() {
                            post_json(&wv, &json);
                        }
                    }
                    Ok(())
                })),
                &mut token,
            );

            // Calls from `window.terse`.
            let tx = self.tx.clone();
            let _ = webview.add_WebMessageReceived(
                &WebMessageReceivedEventHandler::create(Box::new(move |sender, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut json = PWSTR::null();
                    if args.WebMessageAsJson(&mut json).is_err() {
                        return Ok(());
                    }
                    let json = take_pwstr(json);
                    if json.len() > MAX_MESSAGE {
                        return Ok(());
                    }
                    let mut source = PWSTR::null();
                    let source = if args.Source(&mut source).is_ok() { take_pwstr(source) } else { String::new() };
                    if let Some(req) = parse_fs(&json) {
                        // File access: only the editor page, only while the editor is on screen.
                        let theme = editor_theme.borrow().clone();
                        let allowed = host_of_uri(&source) == EDITOR_HOST;
                        if let (Some(wv), Some(theme), true) = (sender, theme, allowed) {
                            let reply = handle_fs(&theme, &req, &last_snapshot);
                            post_json(&wv, &reply);
                        }
                        return Ok(());
                    }
                    if let Some(ev) = parse_message(&json) {
                        let _ = tx.send(ev);
                    }
                    Ok(())
                })),
                &mut token,
            );

            // Browser shortcuts keep working while the page has focus (Ctrl+T, Ctrl+L, ...),
            // so a broken theme can never trap the user.
            super::handlers::forward_shortcuts(&controller, self.tx.clone());
            let tx = self.tx.clone();
            let _ = controller.add_GotFocus(
                &FocusChangedEventHandler::create(Box::new(move |_, _| {
                    let _ = tx.send(WebEvent::PageFocused);
                    Ok(())
                })),
                &mut token,
            );
        }

        let live = Live { controller, webview };
        {
            let mut sh = self.shared.borrow_mut();
            let sp = &mut sh.start;
            sp.creating = false;
            if let Some(r) = rect {
                sp.bounds = Some(r);
                apply_bounds(&live, r);
            }
            sp.visible = rect.is_some();
            sp.shown = false;
            apply_visibility(&live, false);
            let url = view_url(editor);
            unsafe {
                let _ = live.webview.Navigate(PCWSTR(url.as_ptr()));
            }
            if let Some(old) = sp.live.replace(live) {
                // A stale creation finished late: never leave two views stacked.
                unsafe {
                    let _ = old.controller.SetIsVisible(false);
                    let _ = old.controller.Close();
                }
            }
            sp.creating_since = None;
            sp.push_visibility();
        }
        let _ = self.tx.send(WebEvent::StartPageReady);
    }
}

/// A file request from the editor page.
struct FsRequest {
    id: u64,
    op: String,
    path: String,
    text: String,
}

fn parse_fs(json: &str) -> Option<FsRequest> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    if v.get("type")?.as_str()? != "fs" {
        return None;
    }
    Some(FsRequest {
        id: v.get("id")?.as_u64()?,
        op: v.get("op")?.as_str()?.to_string(),
        path: v.get("path").and_then(|p| p.as_str()).unwrap_or_default().to_string(),
        text: v.get("text").and_then(|p| p.as_str()).unwrap_or_default().to_string(),
    })
}

/// Runs one file request against the theme and builds the JSON reply.
fn handle_fs(theme: &str, req: &FsRequest, last_snapshot: &Cell<Option<Instant>>) -> String {
    let result: Result<serde_json::Value, String> = match req.op.as_str() {
        "list" => Ok(serde_json::to_value(themes::list_files(theme)).unwrap_or_default()),
        "read" => themes::read_text(theme, &req.path).map(serde_json::Value::from),
        "write" => {
            // Keep an undo point: the theme as it was before this editing burst.
            let private = !req.path.starts_with(themes::EFFECTS_PREFIX);
            if private && last_snapshot.get().is_none_or(|t| t.elapsed() >= SNAPSHOT_EVERY) {
                let _ = themes::snapshot(theme);
                last_snapshot.set(Some(Instant::now()));
            }
            themes::write_text(theme, &req.path, &req.text).map(|()| serde_json::Value::Null)
        }
        _ => Err("unknown request".into()),
    };
    match result {
        Ok(data) => serde_json::json!({ "type": "fs", "id": req.id, "ok": true, "data": data }),
        Err(error) => serde_json::json!({ "type": "fs", "id": req.id, "ok": false, "error": error }),
    }
    .to_string()
}

/// Validates a message from the page and turns it into a shell event.
fn parse_message(json: &str) -> Option<WebEvent> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let text = |k: &str, max: usize| v.get(k)?.as_str().filter(|s| s.len() <= max).map(str::to_owned);
    match v.get("type")?.as_str()? {
        "search" => Some(WebEvent::StartSearch(text("query", 2000)?)),
        "navigate" => {
            let url = text("url", 4000)?;
            is_web(&url).then(|| WebEvent::StartNavigate {
                url,
                new_tab: v.get("newTab").and_then(|b| b.as_bool()).unwrap_or(false),
            })
        }
        "customize" => Some(WebEvent::StartCustomize),
        "chrome" => Some(WebEvent::StartChrome(text("overrides", 4000)?)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_hosts() {
        assert_eq!(host_of_uri("https://start.terse.local/index.html"), "start.terse.local");
        assert_eq!(host_of_uri("https://example.com:8080/a?b"), "example.com");
        assert!(is_own_host("sdk.terse.local"));
        assert!(!is_own_host("evil.com"));
    }

    #[test]
    fn failures_back_off_and_reset_keeps_the_streak() {
        let mut sp = StartPage::default();
        assert!(sp.may_create());
        sp.schedule_retry();
        assert!(sp.may_create(), "the first failure retries at once");
        sp.schedule_retry();
        assert!(!sp.may_create(), "the second waits");
        sp.failed.set(true);
        sp.reset();
        assert_eq!(sp.failures, 2);
        assert!(sp.failed.get() && !sp.may_create());
    }

    #[test]
    fn validates_messages() {
        assert!(matches!(parse_message(r#"{"type":"search","query":"hi"}"#), Some(WebEvent::StartSearch(_))));
        assert!(parse_message(r#"{"type":"navigate","url":"javascript:alert(1)"}"#).is_none());
        assert!(matches!(parse_message(r#"{"type":"navigate","url":"https://a.com","newTab":true}"#), Some(WebEvent::StartNavigate { new_tab: true, .. })));
        assert!(parse_message(r#"{"type":"nope"}"#).is_none());
    }
}
