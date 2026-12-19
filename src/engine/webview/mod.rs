//! WebView2 host: one shared environment (profile) and one controller per browser tab.
//!
//! - Every tab gets its own `ICoreWebView2Controller` so switching tabs keeps page state.
//! - Background tabs are hidden and set to a low memory target; the active tab runs normally.
//! - Every network request (including service/shared workers where supported) passes through
//!   `adblock-rust` in `WebResourceRequested`; cosmetic rules and scriptlets are injected per navigation.
//! - Windows a page opens (`target=_blank`, `window.open`, OAuth popups) are hosted as tabs so
//!   `window.opener` keeps working; unsolicited, `$popup`-listed or sandboxed popups never open,
//!   and page-initiated cross-site redirects that match a filter are cancelled (`guards.rs`).
//! - Browser shortcuts pressed inside a page are forwarded to the shell via `AcceleratorKeyPressed`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_BROWSING_DATA_KINDS, COREWEBVIEW2_BROWSING_DATA_KINDS_ALL_SITE,
    COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE, COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC,
    ICoreWebView2, ICoreWebView2_3, ICoreWebView2_8, ICoreWebView2_13, ICoreWebView2Profile2,
};
use webview2_com::{ClearBrowsingDataCompletedHandler, TrySuspendCompletedHandler};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};
use windows_core::{BOOL, Interface};

use crate::engine::adblock::AdblockShield;
use crate::model::blocklog::BlockKind;
use crate::model::downloads::DownloadState;
use crate::model::permissions::PermKind;
use crate::model::shortcuts::Shortcut;
use crate::platform::wake::Waker;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysicalRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone)]
pub enum WebEvent {
    Ready(u64),
    InitFailed(String),
    UrlChanged(u64, String),
    /// A navigation was abandoned without committing (it turned into a download), so the tab
    /// still shows this earlier document; `about:blank` means it never had a page.
    NavReverted(u64, String),
    TitleChanged(u64, String),
    NavState {
        tab: u64,
        /// `None` for same-document navigations (only history flags changed).
        loading: Option<bool>,
        can_go_back: bool,
        can_go_forward: bool,
    },
    /// First bytes of the new document are committed and parsing has begun.
    ContentLoading(u64),
    /// Initial HTML has been parsed and the DOM is ready.
    DomReady(u64),
    FaviconChanged(u64, String),
    /// PNG bytes of the favicon at the given URI, as rendered by WebView2 itself.
    FaviconData(String, Vec<u8>),
    AdBlocked(u64),
    /// What the shield just stopped, for the Ad blocking page (`resource` is an engine type).
    BlockLog {
        kind: BlockKind,
        url: String,
        resource: &'static str,
        page: String,
    },
    OpenInNewTab(String),
    /// User picked "Open link in Incognito window" from the page context menu.
    OpenInIncognito(String),
    /// User picked "Open link in Tor window" from the page context menu.
    OpenInTor(String),
    /// A redirect or popup was cancelled; `url` can still be opened on request.
    Blocked {
        tab: u64,
        popup: bool,
        url: String,
    },
    /// A page opened a window that is hosted as tab `tab` (its `window.opener` stays intact).
    PopupOpened {
        tab: u64,
        opener: u64,
        url: String,
    },
    Fullscreen(bool),
    AudioState {
        tab: u64,
        playing: bool,
        muted: bool,
    },
    ZoomChanged(u64, f64),
    CloseRequested(u64),
    Shortcut(Shortcut),
    /// The page took keyboard focus (e.g. the user clicked into it).
    PageFocused,
    /// The shared Start Page web view finished being created.
    StartPageReady,
    /// `terse.search(query)` from the Start Page.
    StartSearch(String),
    /// `terse.navigate(url)` or a link/popup from the Start Page.
    StartNavigate { url: String, new_tab: bool },
    /// The Start Page's edit button (or `terse.openCustomize()`).
    StartCustomize,
    /// `terse.setChrome(overrides)`: JSON of top-bar colour overrides.
    StartChrome(String),
    DownloadStarted {
        id: u64,
        url: String,
        path: String,
        mime: String,
        total_bytes: Option<u64>,
    },
    DownloadProgress {
        id: u64,
        received: u64,
        total: Option<u64>,
    },
    DownloadState {
        id: u64,
        state: DownloadState,
        received: u64,
        total: Option<u64>,
        can_resume: bool,
        reason: Option<String>,
        path: Option<String>,
    },
    /// `clear_browsing_data` finished: `Err` carries a message for the user.
    BrowsingDataCleared(Result<(), String>),
    /// The page's main video has played up to `secs` (0 = nothing to resume) on `url`.
    MediaTime { tab: u64, url: String, secs: f64 },
    /// A page asked for a permission nobody has decided on yet (answer with
    /// `WebViewHost::answer_permission`). `quiet` requests came without a click.
    Permission {
        tab: u64,
        id: u64,
        url: String,
        kind: PermKind,
        quiet: bool,
    },
    /// An allowed site posted a notification; show it, then call
    /// `WebViewHost::report_notification`.
    Notification {
        tab: u64,
        id: u64,
        origin: String,
        title: String,
        body: String,
        tag: String,
    },
    /// The page withdrew notification `id`.
    NotificationClosed(u64),
}

mod cdp;
mod controller;
mod downloads;
mod environment;
mod guards;
mod handlers;
mod neterror;
pub use neterror::set_search_template;
mod permissions;
mod startpage;
pub use startpage::StartView;

use controller::*;
use environment::ControllerCtx;
use crate::model::settings::{EngineFlags, ParsedProxy};

/// Network and privacy hardening configuration for a `WebViewHost`.
#[derive(Debug, Clone, Default)]
pub struct IncognitoNetConfig {
    pub incognito: bool,
    pub tor: bool,
    pub doh_mode: Option<&'static str>,
    pub doh_templates: Option<String>,
    pub https_first: bool,
    pub strict_tracking: bool,
    pub webrtc_block: bool,
    pub gpc_and_referer: bool,
    pub anti_fingerprint: bool,
    pub proxy: Option<ParsedProxy>,
}

/// Event channel that also wakes the UI thread, so page events are handled without input.
#[derive(Clone)]
struct EventTx {
    tx: Sender<WebEvent>,
    waker: Waker,
}

impl EventTx {
    fn send(&self, ev: WebEvent) -> Result<(), mpsc::SendError<WebEvent>> {
        let res = self.tx.send(ev);
        self.waker.wake();
        res
    }
}

pub struct WebViewHost {
    parent: isize,
    shield: Rc<AdblockShield>,
    shared: Rc<RefCell<Shared>>,
    tx: EventTx,
    rx: Receiver<WebEvent>,
    /// Launch-time engine switches (feature flags on the browser command line).
    engine: EngineFlags,
    /// Incognito network and privacy hardening config (DoH, ECH, HTTPS-First, proxy/Tor).
    net: IncognitoNetConfig,
    /// Temp WebView2 user-data folder for incognito sessions, deleted on shutdown.
    ephemeral_udd: Option<PathBuf>,
}

impl WebViewHost {
    /// Starts booting the WebView2 environment immediately (unless `net.tor` defers boot until
    /// Tor reaches 100% bootstrap and exposes its dynamic local SOCKS5 port).
    pub fn new(
        parent: isize,
        shield: Rc<AdblockShield>,
        waker: Waker,
        engine: EngineFlags,
        download_dir: Option<String>,
        next_download_id: u64,
        net: IncognitoNetConfig,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let tx = EventTx { tx, waker };
        let ephemeral_udd = net.incognito.then(environment::make_incognito_udd);
        let defer_boot = net.tor && net.proxy.is_none();
        let mut host = Self {
            parent,
            shield,
            shared: Rc::new(RefCell::new(Shared {
                env: EnvState::Idle,
                spare: Spare::None,
                slots: HashMap::new(),
                queued: Vec::new(),
                next_popup: 0,
                scroll: HashMap::new(),
                media: HashMap::new(),
                parked: HashMap::new(),
                start: Default::default(),
                downloads: downloads::DownloadStore::new(next_download_id, download_dir),
                browser_exited: Cell::new(false),
                browser_pid: Cell::new(0),
                http_allowlist: HashSet::new(),
            })),
            tx,
            rx,
            engine,
            net,
            ephemeral_udd,
        };
        if parent != 0 && !defer_boot {
            host.shared.borrow_mut().env = EnvState::Creating;
            host.create_environment();
        }
        host
    }

    /// Returns the window's ephemeral incognito temp folder (also hosts `tor-data` in Tor mode).
    pub fn ephemeral_udd(&self) -> Option<&PathBuf> {
        self.ephemeral_udd.as_ref()
    }

    /// Binds a Tor-deferred `WebViewHost` to the ready local SOCKS5 port and starts WebView2.
    pub fn activate_tor_proxy(&mut self, socks_port: u16) {
        self.net.proxy = Some(ParsedProxy {
            scheme: "socks5".into(),
            host: "127.0.0.1".into(),
            port: socks_port,
            auth: None,
        });
        if self.parent != 0 && matches!(self.shared.borrow().env, EnvState::Idle) {
            self.shared.borrow_mut().env = EnvState::Creating;
            self.create_environment();
        }
    }

    pub fn pause_download(&self, id: u64) {
        downloads::pause_op(&self.shared, &self.tx, id);
    }

    pub fn resume_download(&self, id: u64) {
        downloads::resume_op(&self.shared, &self.tx, id);
    }

    pub fn cancel_download(&self, id: u64) {
        downloads::cancel_op(&self.shared, &self.tx, id);
    }

    pub fn has_live_downloads(&self) -> bool {
        self.shared.borrow().downloads.has_live()
    }

    pub fn set_download_dir(&self, dir: Option<String>) {
        let live_wv = {
            let mut sh = self.shared.borrow_mut();
            sh.downloads.default_dir = dir.clone();
            sh.slots
                .values()
                .find_map(|s| s.live.as_ref().map(|l| l.webview.clone()))
        };
        if let Some(wv) = live_wv {
            downloads::apply_profile_download_dir(&wv, dir.as_deref());
        }
    }

    pub fn poll_events(&mut self) -> Vec<WebEvent> {
        downloads::sync_ops(&self.shared, &self.tx);
        self.rx.try_iter().collect()
    }
    pub fn has(&self, tab: u64) -> bool {
        self.shared.borrow().slots.contains_key(&tab)
    }

    /// The tab's native web view exists and is on screen (not hidden, not held back while a
    /// new tab's page starts), so it covers whatever the shell paints under it.
    pub fn is_live(&self, tab: u64) -> bool {
        self.shared
            .borrow()
            .slots
            .get(&tab)
            .is_some_and(|s| s.live.is_some() && s.visible && s.hold.is_none())
    }

    /// Resume the main video at `secs` when `tab`'s view is next created on `url` (a restored or
    /// discarded tab coming back). Ignored if the tab already has a view.
    pub fn resume_media(&mut self, tab: u64, url: &str, secs: f64) {
        if !secs.is_finite() || secs <= 0.0 {
            return;
        }
        let mut sh = self.shared.borrow_mut();
        if !sh.slots.contains_key(&tab) {
            sh.media.insert(tab, (url.to_string(), secs));
        }
    }

    /// Create (lazily) the webview for `tab` and load `url` in it.
    pub fn navigate(&mut self, tab: u64, url: &str) {
        crate::engine::telemetry::nav_started(tab, url);
        {
            let mut sh = self.shared.borrow_mut();
            if let Some(slot) = sh.slots.get_mut(&tab) {
                match &slot.live {
                    Some(live) => {
                        slot.nav.host_nav.set(true);
                        navigate_live(live, url);
                    }
                    None => slot.pending_url = Some(url.to_string()),
                }
                return;
            }
            let nav = Rc::new(TabNav::default());
            // Reopening a discarded tab on the page it showed: scroll back to where it was.
            if let Some((saved, y)) = sh.scroll.remove(&tab)
                && page_key(&saved) == page_key(url)
            {
                *nav.restore_scroll.borrow_mut() = Some((saved, y));
            }
            if let Some((saved, secs)) = sh.media.remove(&tab)
                && page_key(&saved) == page_key(url)
            {
                *nav.restore_media.borrow_mut() = Some((saved, secs));
            }
            sh.slots.insert(
                tab,
                Slot {
                    live: None,
                    pending_url: Some(url.to_string()),
                    bounds: None,
                    visible: false,
                    hold: None,
                    hidden_since: Some(Instant::now()),
                    demoted: false,
                    suspended: false,
                    source: Rc::new(RefCell::new(url.to_string())),
                    nav,
                },
            );
        }
        self.spawn(tab);
    }

    fn spawn(&mut self, tab: u64) {
        if self.parent == 0 {
            let _ = self.tx.send(WebEvent::InitFailed(
                "No native window handle available".into(),
            ));
            return;
        }
        let env = {
            let mut sh = self.shared.borrow_mut();
            match &sh.env {
                EnvState::Ready(env) => Some(env.clone()),
                EnvState::Creating => {
                    sh.queued.push(tab);
                    return;
                }
                EnvState::Idle => {
                    sh.queued.push(tab);
                    sh.env = EnvState::Creating;
                    None
                }
            }
        };
        match env {
            Some(env) => self.ctx().claim_or_create(&env, tab),
            None => self.create_environment(),
        }
    }

    fn ctx(&self) -> ControllerCtx {
        ControllerCtx {
            parent: self.parent,
            shared: Rc::clone(&self.shared),
            shield: Rc::clone(&self.shield),
            tx: self.tx.clone(),
            net: self.net.clone(),
        }
    }

    fn with_live(&self, tab: u64, f: impl FnOnce(&Live)) {
        if let Some(live) = self
            .shared
            .borrow()
            .slots
            .get(&tab)
            .and_then(|s| s.live.as_ref())
        {
            f(live);
        }
    }

    /// The next navigation in `tab` is the browser's own, never a page redirect.
    fn mark_host_nav(&self, tab: u64) {
        if let Some(slot) = self.shared.borrow().slots.get(&tab) {
            slot.nav.host_nav.set(true);
        }
    }

    pub fn go_back(&self, tab: u64) {
        self.mark_host_nav(tab);
        self.with_live(tab, |l| unsafe {
            let _ = l.webview.GoBack();
        });
    }

    pub fn go_forward(&self, tab: u64) {
        self.mark_host_nav(tab);
        self.with_live(tab, |l| unsafe {
            let _ = l.webview.GoForward();
        });
    }

    pub fn open_history_entry_in_new_tab(&self, tab: u64, delta: isize) {
        let tx = self.tx.clone();
        self.with_live(tab, |l| {
            cdp::open_history_entry_in_new_tab(&l.webview, delta, tx);
        });
    }

    /// The user answered a permission prompt.
    pub fn answer_permission(&self, id: u64, allow: bool) {
        permissions::answer(id, allow);
    }

    /// The user changed what `url`'s site may do (`None` = ask again): the engine's own copy
    /// follows, and anything the page is waiting on is answered.
    pub fn set_permission(&self, url: &str, kind: PermKind, allow: Option<bool>) {
        if let Some(wv) = self.any_webview() {
            permissions::sync_profile(&wv, url, kind, allow);
        }
        if let Some(allow) = allow {
            permissions::answer_matching(url, kind, allow);
        }
    }

    /// The user clicked a notification's toast (`clicked`) or it went away.
    pub fn report_notification(&self, id: u64, clicked: bool) {
        permissions::report_notification(id, clicked);
    }

    /// Requests of `tab` can no longer be answered (it navigated away or closed).
    pub fn forget_permissions(&self, tab: u64) {
        permissions::forget_tab(tab);
    }

    /// Permissions the site at `url` is waiting on an answer for.
    pub fn waiting_permissions(&self, url: &str) -> Vec<PermKind> {
        permissions::waiting_for(url)
    }

    pub fn reload(&self, tab: u64) {
        crate::engine::telemetry::nav_started(tab, "reload");
        self.mark_host_nav(tab);
        self.with_live(tab, |l| unsafe {
            let _ = l.webview.Reload();
        });
    }

    pub fn hard_reload(&self, tab: u64) {
        self.mark_host_nav(tab);
        self.with_live(tab, |l| {
            cdp::hard_reload(&l.webview);
        });
    }

    pub fn stop(&self, tab: u64) {
        crate::engine::telemetry::nav_finished(tab);
        self.with_live(tab, |l| unsafe {
            let _ = l.webview.Stop();
        });
    }

    pub fn set_muted(&self, tab: u64, muted: bool) {
        self.with_live(tab, |l| {
            if let Ok(wv8) = l.webview.cast::<ICoreWebView2_8>() {
                unsafe {
                    let _ = wv8.SetIsMuted(muted);
                }
            }
        });
    }

    pub fn set_zoom(&self, tab: u64, factor: f64) {
        self.with_live(tab, |l| unsafe {
            let _ = l.controller.SetZoomFactor(factor);
        });
    }

    /// Give keyboard focus to the page.
    pub fn focus(&self, tab: u64) {
        self.with_live(tab, |l| unsafe {
            let _ = l
                .controller
                .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
        });
    }

    pub fn set_bounds(&mut self, tab: u64, rect: PhysicalRect) {
        let mut sh = self.shared.borrow_mut();
        let Some(slot) = sh.slots.get_mut(&tab) else {
            return;
        };
        if slot.bounds == Some(rect) {
            return;
        }
        slot.bounds = Some(rect);
        if let Some(live) = &slot.live {
            apply_bounds(live, rect);
        }
    }

    /// Show exactly one tab (or none). Hidden tabs drop to a low memory target.
    pub fn show_only(&mut self, tab: Option<u64>) {
        let shared = Rc::clone(&self.shared);
        let mut sh = self.shared.borrow_mut();
        let mut shown = None;
        // Two passes: reveal the incoming view before hiding the outgoing one, so the window
        // never shows a frame with neither (HashMap order is arbitrary).
        let order = sh
            .slots
            .keys()
            .copied()
            .filter(|&id| Some(id) == tab)
            .chain(sh.slots.keys().copied().filter(|&id| Some(id) != tab))
            .collect::<Vec<_>>();
        for id in order {
            let Some(slot) = sh.slots.get_mut(&id) else {
                continue;
            };
            let visible = Some(id) == tab;
            if slot.visible == visible {
                continue;
            }
            slot.visible = visible;
            if visible {
                // WebView2 resumes a suspended view automatically when it becomes visible.
                slot.hidden_since = None;
                slot.demoted = false;
                slot.suspended = false;
                shown = Some(id);
            } else {
                slot.hidden_since = Some(Instant::now());
                // Remember where the page was scrolled, in case the tab gets discarded.
                if let Some(live) = &slot.live
                    && slot.nav.committed_web.get()
                {
                    let shared = Rc::clone(&shared);
                    run_script(&live.webview, SCROLL_PROBE, move |json| {
                        let mut sh = shared.borrow_mut();
                        match parse_scroll(&json) {
                            Some((url, y)) if y > 0.0 => {
                                sh.scroll.insert(id, (url, y));
                            }
                            _ => {
                                sh.scroll.remove(&id);
                            }
                        }
                    });
                }
            }
            if let Some(live) = &slot.live {
                apply_visibility(live, visible && slot.hold.is_none());
            }
        }
        // A tab that is on screen again has a live page; any saved offset is stale.
        if let Some(id) = shown {
            sh.scroll.remove(&id);
        }
    }

    /// Close the tab's web view for good (the tab itself was closed).
    pub fn close(&mut self, tab: u64) {
        self.close_view(tab);
        let mut sh = self.shared.borrow_mut();
        sh.scroll.remove(&tab);
        sh.parked.remove(&tab);
        sh.media.remove(&tab);
    }

    /// Close the web view but keep what is needed to put the page back (discarded tab).
    /// If the tab owns active downloads, park its controller invisibly until they finish so
    /// WebView2 keeps delivering progress/state events and honours Pause/Resume/Cancel.
    fn close_view(&mut self, tab: u64) {
        crate::engine::telemetry::nav_finished(tab);
        let (slot, keep_alive) = {
            let mut sh = self.shared.borrow_mut();
            let slot = sh.slots.remove(&tab);
            let now = Instant::now();
            let keep_alive = sh.downloads.has_live_or_pending_for_tab(tab, now);
            if !keep_alive {
                sh.downloads.clear_pending_start(tab);
            }
            (slot, keep_alive)
        };
        if let Some(slot) = &slot {
            slot.nav.webview.borrow_mut().take();
        }
        if let Some(Slot {
            live: Some(live), ..
        }) = slot
        {
            unsafe {
                let _ = live.controller.SetIsVisible(false);
            }
            if keep_alive {
                let replaced = self.shared.borrow_mut().downloads.park_detached(tab, live);
                if let Some(old) = replaced {
                    downloads::close_live_views(vec![old]);
                }
            } else {
                unsafe {
                    let _ = live.controller.Close();
                }
            }
        }
    }
    /// Colour of blank / still-loading tabs (the chrome's page colour). Call before the first
    /// host is created so even the initial controllers start on it.
    pub fn set_blank_canvas(rgb: [u8; 3]) {
        controller::set_blank_canvas(rgb);
    }

    /// Tell pages whether the browser prefers a dark colour scheme and whether to darken
    /// light pages; applies to open tabs now and to new ones as they are created.
    pub fn set_appearance(&self, prefer_dark: bool, force_dark: bool) {
        controller::set_appearance(prefer_dark, force_dark);
        for (&tab, slot) in self.shared.borrow().slots.iter() {
            if let Some(live) = &slot.live {
                controller::apply_appearance(&live.webview, tab);
            }
        }
    }

    /// Turn password saving and form autofill on or off for open tabs and new ones.
    pub fn set_autofill(&self, passwords: bool, forms: bool) {
        controller::set_autofill(passwords, forms);
        for slot in self.shared.borrow().slots.values() {
            if let Some(live) = &slot.live
                && let Ok(settings) = unsafe { live.webview.Settings() }
            {
                controller::apply_autofill(&settings);
            }
        }
    }

    /// Clear cookies and site storage and/or the HTTP disk cache from the shared profile,
    /// optionally only what was stored since `since` (Unix seconds). Finishes asynchronously
    /// with [`WebEvent::BrowsingDataCleared`]; an `Err` here means it never started.
    pub fn clear_browsing_data(&self, cookies: bool, cache: bool, since: Option<u64>) -> Result<(), String> {
        let mut kinds = COREWEBVIEW2_BROWSING_DATA_KINDS(0);
        if cookies {
            kinds.0 |= COREWEBVIEW2_BROWSING_DATA_KINDS_ALL_SITE.0;
        }
        if cache {
            kinds.0 |= COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE.0;
        }
        if kinds.0 == 0 {
            return Err("Nothing selected to clear.".into());
        }
        let profile = self
            .any_webview()
            .and_then(|wv| wv.cast::<ICoreWebView2_13>().ok())
            .and_then(|wv13| unsafe { wv13.Profile() }.ok())
            .ok_or_else(|| "The browser engine isn\u{2019}t ready yet; try again in a moment.".to_string())?;
        let profile2 = profile
            .cast::<ICoreWebView2Profile2>()
            .map_err(|_| "Update the WebView2 Runtime to clear browsing data.".to_string())?;
        let tx = self.tx.clone();
        let done = ClearBrowsingDataCompletedHandler::create(Box::new(move |res| {
            let _ = tx.send(WebEvent::BrowsingDataCleared(
                res.map_err(|e| format!("Couldn\u{2019}t clear browsing data: {}", e.message())),
            ));
            Ok(())
        }));
        let started = unsafe {
            match since {
                Some(start) => {
                    let end = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(f64::MAX, |d| d.as_secs_f64() + 60.0);
                    profile2.ClearBrowsingDataInTimeRange(kinds, start as f64, end, &done)
                }
                None => profile2.ClearBrowsingData(kinds, &done),
            }
        };
        started.map_err(|e| format!("Couldn\u{2019}t clear browsing data: {}", e.message()))
    }

    /// Any web view of the shared profile: an open tab, the spare, or the Start Page.
    fn any_webview(&self) -> Option<ICoreWebView2> {
        let sh = self.shared.borrow();
        if let Some(live) = sh.slots.values().find_map(|s| s.live.as_ref()) {
            return Some(live.webview.clone());
        }
        if let Spare::Ready(c) = &sh.spare
            && let Ok(wv) = unsafe { c.CoreWebView2() }
        {
            return Some(wv);
        }
        sh.start.webview()
    }

    /// Add or remove the ad filter on every open tab (new tabs follow the shield state).
    pub fn set_adblock_filters(&self, enabled: bool) {
        let keep_filters = enabled || (self.net.incognito && self.net.gpc_and_referer);
        for slot in self.shared.borrow().slots.values() {
            if let Some(live) = &slot.live {
                set_request_filters(&live.webview, keep_filters);
                guards::set_guard_script(&live.webview, &slot.nav, enabled);
            }
        }
    }

    /// Apply the telemetry switch to every open tab: the page guard script is re-registered
    /// (its logging half is only present while on; it takes effect on the next page load) and
    /// the DevTools tap's extra domains are switched on or off. New tabs follow the switch.
    pub fn set_telemetry(&self, on: bool) {
        for (&tab, slot) in self.shared.borrow().slots.iter() {
            if let Some(live) = &slot.live {
                if slot.nav.guard_on.get() {
                    guards::set_guard_script(&live.webview, &slot.nav, true);
                }
                cdp::set_tap(&live.webview, tab, on);
            }
        }
    }

    /// Lower the memory target of every hidden tab right away (the window was minimized).
    pub fn trim_hidden(&mut self) {
        let mut sh = self.shared.borrow_mut();
        for slot in sh.slots.values_mut() {
            if slot.visible || slot.demoted {
                continue;
            }
            if let Some(live) = &slot.live
                && !playing_audio(live)
            {
                set_memory_level(live, false);
                slot.demoted = true;
            }
        }
    }

    /// Demote, suspend and discard tabs that have been hidden for a while (never `keep`, popups
    /// whose opener may still reference them, or ones playing audio). Discarded tabs lose their
    /// web view and are returned so the shell can mark them unloaded; selecting one reloads it.
    /// At most one tab is discarded per call (more waiting: the second value is short).
    /// The second value is when `maintain` next has work to do.
    pub fn maintain(&mut self, keep: u64) -> (Vec<u64>, Option<Duration>) {
        let now = Instant::now();
        let mut discard = Vec::new();
        let mut parked = Vec::new();
        let mut next: Option<Duration> = None;
        {
            let mut sh = self.shared.borrow_mut();
            // A held view that never reports a page (slow DNS, stalled load) is shown anyway.
            for slot in sh.slots.values_mut() {
                let Some(since) = slot.hold else { continue };
                let age = now.duration_since(since);
                if age >= HOLD_MAX {
                    slot.hold = None;
                    if slot.visible
                        && let Some(live) = &slot.live
                    {
                        apply_visibility(live, true);
                    }
                } else {
                    let left = HOLD_MAX - age;
                    next = Some(next.map_or(left, |n| n.min(left)));
                }
            }
            let mut live_count = sh.slots.values().filter(|s| s.live.is_some()).count();
            // Oldest-hidden first, so the cap evicts the least recently used tabs.
            let mut order: Vec<u64> = sh
                .slots
                .iter()
                .filter(|&(&id, s)| id != keep && !s.visible && s.live.is_some())
                .map(|(&id, _)| id)
                .collect();
            order.sort_by_key(|id| sh.slots[id].hidden_since);
            for tab in order {
                let has_download = sh.downloads.has_live_or_pending_for_tab(tab, now);
                let slot = sh.slots.get_mut(&tab).expect("slot listed above");
                let Some(since) = slot.hidden_since else { continue };
                let hidden_for = now.duration_since(since);
                let Some(live) = &slot.live else { continue };
                let over_cap = live_count > MAX_LIVE_TABS;
                if (over_cap || hidden_for >= DISCARD_AFTER) && !slot.nav.popup_child.get() {
                    if playing_audio(live) || has_download {
                        slot.hidden_since = Some(now);
                    } else if !discard.is_empty() {
                        // One `controller.Close()` per tick: stacked COM teardowns froze the
                        // UI thread for over a second. The rest wait for the next tick.
                        next = soonest(next, MAINTAIN_MORE);
                    } else {
                        live_count -= 1;
                        discard.push(tab);
                        if let Some(view) = view_state(live) {
                            parked.push((tab, view));
                        }
                        continue;
                    }
                }
                if !slot.demoted {
                    if hidden_for >= DEMOTE_AFTER {
                        if !has_download {
                            set_memory_level(live, false);
                            slot.demoted = true;
                        }
                    } else {
                        next = soonest(next, DEMOTE_AFTER - hidden_for);
                    }
                }
                if !slot.suspended {
                    if hidden_for < SUSPEND_AFTER {
                        next = soonest(next, SUSPEND_AFTER - hidden_for);
                    } else if playing_audio(live) || has_download {
                        slot.hidden_since = Some(now);
                    } else if let Ok(wv3) = live.webview.cast::<ICoreWebView2_3>() {
                        slot.suspended = true;
                        let shared = Rc::clone(&self.shared);
                        let handler = TrySuspendCompletedHandler::create(Box::new(move |_, ok| {
                            if !ok
                                && let Ok(mut sh) = shared.try_borrow_mut()
                                && let Some(s) = sh.slots.get_mut(&tab)
                            {
                                s.suspended = false;
                                s.hidden_since = Some(Instant::now());
                            }
                            Ok(())
                        }));
                        unsafe {
                            let _ = wv3.TrySuspend(&handler);
                        }
                    }
                }
                if !slot.nav.popup_child.get() && hidden_for < DISCARD_AFTER {
                    next = soonest(next, DISCARD_AFTER - hidden_for);
                }
            }
        }
        for &tab in &discard {
            self.close_view(tab);
        }
        self.shared.borrow_mut().parked.extend(parked);
        let (idle_detached, pending_next) = {
            let mut sh = self.shared.borrow_mut();
            let idle = sh.downloads.take_idle_detached(now);
            (idle, sh.downloads.next_pending_expiry(now))
        };
        downloads::close_live_views(idle_detached);
        if let Some(wait) = pending_next {
            next = soonest(next, wait);
        }
        (discard, next)
    }

    /// When the earliest pending-download lease expires, so the shell can wake to reap it.
    pub fn next_pending_download_reap(&self) -> Option<Duration> {
        self.shared
            .borrow()
            .downloads
            .next_pending_expiry(Instant::now())
    }
    /// Close every controller and, for incognito windows, wait briefly for the WebView2 browser
    /// process to exit so locks inside the ephemeral user-data folder release. Call
    /// [`delete_ephemeral_udd`] right afterward (after stopping any window-scoped Tor daemon).
    pub fn shutdown_controllers(&mut self) {
        self.close_all_controllers();
        if self.ephemeral_udd.is_none() {
            return;
        }
        let pid = self.shared.borrow().browser_pid.get();
        let proc_handle = if pid != 0 {
            unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid).ok() }
        } else {
            None
        };
        let deadline = Instant::now() + Duration::from_millis(1800);
        while Instant::now() < deadline {
            if self.shared.borrow().browser_exited.get() {
                break;
            }
            if let Some(h) = proc_handle
                && unsafe { WaitForSingleObject(h, 0) } == WAIT_OBJECT_0
            {
                break;
            }
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        if let Some(h) = proc_handle {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }

    /// Removes the ephemeral incognito user-data directory (and any `tor-data` inside it).
    pub fn delete_ephemeral_udd(&mut self) {
        let Some(dir) = self.ephemeral_udd.take() else {
            return;
        };
        for _ in 0..4 {
            if !dir.exists() || std::fs::remove_dir_all(&dir).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }

    fn close_all_controllers(&mut self) {
        if let Spare::Ready(c) = std::mem::replace(&mut self.shared.borrow_mut().spare, Spare::None)
        {
            unsafe {
                let _ = c.Close();
            }
        }
        let ids: Vec<u64> = self.shared.borrow().slots.keys().copied().collect();
        for id in ids {
            self.close_view(id);
        }
        let detached = self.shared.borrow_mut().downloads.take_all_detached();
        downloads::close_live_views(detached);
        self.shared.borrow_mut().queued.clear();
        self.shared.borrow_mut().env = EnvState::Idle;
    }
}

/// Delay before `maintain` runs again when it left more tabs to discard.
const MAINTAIN_MORE: Duration = Duration::from_millis(150);

fn soonest(cur: Option<Duration>, d: Duration) -> Option<Duration> {
    Some(cur.map_or(d, |c| c.min(d)))
}

fn playing_audio(live: &Live) -> bool {
    let Ok(wv8) = live.webview.cast::<ICoreWebView2_8>() else {
        return false;
    };
    let mut playing = BOOL(0);
    unsafe { wv8.IsDocumentPlayingAudio(&mut playing).is_ok() && playing.as_bool() }
}

/// Zoom and mute of a view about to be discarded, if either differs from a fresh view's.
fn view_state(live: &Live) -> Option<(f64, bool)> {
    let mut zoom = 1.0;
    let _ = unsafe { live.controller.ZoomFactor(&mut zoom) };
    let mut muted = BOOL(0);
    if let Ok(wv8) = live.webview.cast::<ICoreWebView2_8>() {
        let _ = unsafe { wv8.IsMuted(&mut muted) };
    }
    let muted = muted.as_bool();
    ((zoom - 1.0).abs() > f64::EPSILON || muted).then_some((zoom, muted))
}

impl Drop for WebViewHost {
    fn drop(&mut self) {
        self.close_all_controllers();
        if let Some(dir) = self.ephemeral_udd.take() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
