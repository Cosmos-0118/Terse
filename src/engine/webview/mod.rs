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

use std::rc::Rc;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Instant;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC, ICoreWebView2_3, ICoreWebView2_8,
};
use webview2_com::TrySuspendCompletedHandler;
use windows_core::{BOOL, Interface};

use crate::engine::adblock::AdblockShield;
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
    AdBlocked(u64),
    OpenInNewTab(String),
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
    CloseRequested(u64),
    Shortcut(Shortcut),
    /// The page took keyboard focus (e.g. the user clicked into it).
    PageFocused,
}

mod cdp;
mod controller;
mod environment;
mod guards;
mod handlers;

use controller::*;
use environment::ControllerCtx;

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
}

impl WebViewHost {
    /// Starts booting the WebView2 environment immediately, so the browser/GPU processes
    /// are warm by the time the first page is requested (even from the New Tab page).
    pub fn new(parent: isize, shield: Rc<AdblockShield>, waker: Waker) -> Self {
        let (tx, rx) = mpsc::channel();
        let tx = EventTx { tx, waker };
        let mut host = Self {
            parent,
            shield,
            shared: Rc::new(RefCell::new(Shared {
                env: EnvState::Idle,
                spare: Spare::None,
                slots: HashMap::new(),
                queued: Vec::new(),
                next_popup: 0,
            })),
            tx,
            rx,
        };
        if parent != 0 {
            host.shared.borrow_mut().env = EnvState::Creating;
            host.create_environment();
        }
        host
    }

    pub fn poll_events(&mut self) -> Vec<WebEvent> {
        self.rx.try_iter().collect()
    }

    pub fn has(&self, tab: u64) -> bool {
        self.shared.borrow().slots.contains_key(&tab)
    }

    /// The tab's native web view exists, so it covers whatever the shell paints under it.
    pub fn is_live(&self, tab: u64) -> bool {
        self.shared
            .borrow()
            .slots
            .get(&tab)
            .is_some_and(|s| s.live.is_some())
    }

    /// Create (lazily) the webview for `tab` and load `url` in it.
    pub fn navigate(&mut self, tab: u64, url: &str) {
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
            sh.slots.insert(
                tab,
                Slot {
                    live: None,
                    pending_url: Some(url.to_string()),
                    bounds: None,
                    visible: false,
                    hidden_since: Some(Instant::now()),
                    demoted: false,
                    suspended: false,
                    source: Rc::new(RefCell::new(url.to_string())),
                    nav: Rc::new(TabNav::default()),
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

    pub fn reload(&self, tab: u64) {
        self.mark_host_nav(tab);
        self.with_live(tab, |l| unsafe {
            let _ = l.webview.Reload();
        });
    }

    pub fn stop(&self, tab: u64) {
        self.with_live(tab, |l| unsafe {
            let _ = l.webview.Stop();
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
        let mut sh = self.shared.borrow_mut();
        for (&id, slot) in sh.slots.iter_mut() {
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
            } else {
                slot.hidden_since = Some(Instant::now());
            }
            if let Some(live) = &slot.live {
                apply_visibility(live, visible);
            }
        }
    }

    pub fn close(&mut self, tab: u64) {
        let slot = self.shared.borrow_mut().slots.remove(&tab);
        if let Some(slot) = &slot {
            slot.nav.webview.borrow_mut().take();
        }
        if let Some(Slot {
            live: Some(live), ..
        }) = slot
        {
            unsafe {
                let _ = live.controller.SetIsVisible(false);
                let _ = live.controller.Close();
            }
        }
    }

    /// Add or remove the ad filter on every open tab (new tabs follow the shield state).
    pub fn set_adblock_filters(&self, enabled: bool) {
        for slot in self.shared.borrow().slots.values() {
            if let Some(live) = &slot.live {
                set_request_filters(&live.webview, enabled);
                guards::set_guard_script(&live.webview, &slot.nav, enabled);
            }
        }
    }

    /// Suspend tabs that have been hidden for a while (never ones playing audio).
    pub fn maintain(&mut self) {
        let now = Instant::now();
        let mut sh = self.shared.borrow_mut();
        for (&tab, slot) in sh.slots.iter_mut() {
            if slot.visible || slot.suspended {
                continue;
            }
            let Some(since) = slot.hidden_since else { continue };
            let hidden_for = now.duration_since(since);
            if !slot.demoted
                && hidden_for >= DEMOTE_AFTER
                && let Some(live) = &slot.live
            {
                set_memory_level(live, false);
                slot.demoted = true;
            }
            if hidden_for < SUSPEND_AFTER {
                continue;
            }
            let Some(live) = &slot.live else { continue };
            unsafe {
                if let Ok(wv8) = live.webview.cast::<ICoreWebView2_8>() {
                    let mut playing = BOOL(0);
                    if wv8.IsDocumentPlayingAudio(&mut playing).is_ok() && playing.as_bool() {
                        slot.hidden_since = Some(now);
                        continue;
                    }
                }
                let Ok(wv3) = live.webview.cast::<ICoreWebView2_3>() else {
                    continue;
                };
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
                let _ = wv3.TrySuspend(&handler);
            }
        }
    }
}

impl Drop for WebViewHost {
    fn drop(&mut self) {
        if let Spare::Ready(c) = std::mem::replace(&mut self.shared.borrow_mut().spare, Spare::None) {
            unsafe {
                let _ = c.Close();
            }
        }
        let ids: Vec<u64> = self.shared.borrow().slots.keys().copied().collect();
        for id in ids {
            self.close(id);
        }
    }
}
