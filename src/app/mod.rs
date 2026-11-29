//! Browser controller: owns tabs, routes UI actions and WebView2 events, and lays out the window.

pub mod actions;
mod tabs;

use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use tokio::runtime::Handle;

use crate::engine::adblock::AdblockShield;
use crate::engine::favicon::FaviconCache;
use crate::engine::webview::{PhysicalRect, WebEvent, WebViewHost};
use crate::model::omnibox::{self, host_of};
use crate::model::session::{SavedTab, Session};
use crate::model::settings::{AppSettings, MAX_SHORTCUTS};
use crate::model::shortcuts::Shortcut;
use crate::model::tab::{NEW_TAB_URL, Page, Tab};
use crate::platform::gfx::Rect;
use crate::platform::wake::Waker;
use crate::ui::chrome::tabstrip::{self, TabStripState};
use crate::ui::chrome::toolbar::{self, OmniboxState, ToolbarData};
use crate::ui::pages::settings::{self, FilterStatus, SettingsData, SettingsState};
use crate::ui::pages::newtab::Tile;
use crate::ui::pages::{error, newtab};
use crate::ui::{Ui, theme};

pub use actions::{AppAction, WinCmd};

/// Window-edge band (DIPs) left uncovered by the web view so the borderless window can be
/// resized from its left, right and bottom edges.
pub const RESIZE_MARGIN: f32 = 4.0;

pub struct TerseApp {
    rt: Handle,
    shield: Rc<AdblockShield>,
    pub webview: WebViewHost,
    favicons: FaviconCache,

    settings: AppSettings,
    session: Session,
    session_dirty: bool,
    last_session_save: Instant,
    /// Cached New Tab tiles; cleared whenever visit data changes.
    top_sites: Option<Vec<Tile>>,
    /// The next address-bar submit pins a site instead of navigating.
    adding_shortcut: bool,

    tabs: Vec<Tab>,
    active: u64,
    next_id: u64,
    closed: Vec<SavedTab>,

    strip: TabStripState,
    pub omni: OmniboxState,
    settings_ui: SettingsState,
    filter_status: FilterStatus,
    init_error: Option<String>,
    pub fullscreen: bool,
    pub minimized: bool,
    window_title: String,
    /// What the previous frame painted, to know when the page area can be left untouched.
    last_page: Option<Page>,
    last_size: (u32, u32),

    /// Drained by the shell after every frame / input event.
    pub win_cmds: Vec<WinCmd>,
    waker: Waker,

    filter_tx: Sender<Result<(), String>>,
    filter_rx: Receiver<Result<(), String>>,
}

impl TerseApp {
    pub fn new(hwnd: isize, rt: Handle) -> Self {
        let waker = Waker(hwnd);
        let settings = AppSettings::load();
        let shield = Rc::new(AdblockShield::new(settings.adblock_enabled, waker));
        let webview = WebViewHost::new(hwnd, Rc::clone(&shield), waker);
        let session = Session::load();
        let (filter_tx, filter_rx) = mpsc::channel();

        let mut app = Self {
            favicons: FaviconCache::new(rt.clone(), waker),
            rt,
            shield,
            webview,
            settings,
            session,
            session_dirty: false,
            top_sites: None,
            adding_shortcut: false,
            last_session_save: Instant::now(),
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            closed: Vec::new(),
            strip: TabStripState::default(),
            omni: OmniboxState::default(),
            settings_ui: SettingsState::default(),
            filter_status: FilterStatus::Idle,
            init_error: None,
            fullscreen: false,
            minimized: false,
            window_title: String::new(),
            last_page: None,
            last_size: (0, 0),
            win_cmds: Vec::new(),
            waker,
            filter_tx,
            filter_rx,
        };

        // Restore the previous session (tabs load lazily when first selected).
        let saved = std::mem::take(&mut app.session.tabs);
        let saved_active = app.session.active;
        if app.settings.restore_session && !saved.is_empty() {
            for s in &saved {
                let id = app.alloc_id();
                let mut tab = Tab::new(id, &s.url);
                if !s.title.is_empty() {
                    tab.title = s.title.clone();
                }
                tab.favicon_url = s.favicon_url.clone();
                app.tabs.push(tab);
            }
            let idx = saved_active.min(app.tabs.len() - 1);
            let id = app.tabs[idx].id;
            app.select(id);
            // Restoring isn't a change worth rewriting the session file for.
            app.session_dirty = false;
        } else {
            app.open_tab(NEW_TAB_URL, app.tabs.len());
        }
        app.session.tabs = saved;
        app
    }


    fn set_fullscreen(&mut self, on: bool) {
        if self.fullscreen != on {
            self.fullscreen = on;
            self.win_cmds.push(WinCmd::Fullscreen(on));
        }
    }

    /// The window was minimized / restored: hide the page while minimized.
    pub fn set_minimized(&mut self, minimized: bool) {
        self.minimized = minimized;
        if minimized {
            self.webview.show_only(None);
        }
    }

    // ------------------------------------------------------------ events

    fn poll_webview(&mut self) {
        for ev in self.webview.poll_events() {
            match ev {
                WebEvent::Ready(id) => {
                    if id == self.active && !self.omni.editing {
                        self.webview.focus(id);
                    }
                }
                WebEvent::PageFocused => {}
                WebEvent::InitFailed(msg) => {
                    tracing::warn!("{msg}");
                    self.init_error = Some(msg);
                    for t in &mut self.tabs {
                        t.loading = false;
                    }
                }
                WebEvent::UrlChanged(id, url) => {
                    if let Some(tab) = self.tab_mut(id) {
                        let new_site =
                            host_of(&tab.url) != host_of(&url) || tab.title == tab.fallback_title();
                        tab.url = url.clone();
                        if url.starts_with("http") && new_site {
                            self.session.record_visit(&url);
                            self.top_sites = None;
                        }
                        self.session_dirty = true;
                    }
                }
                WebEvent::TitleChanged(id, title) => {
                    if let Some(tab) = self.tab_mut(id) {
                        tab.title = title.clone();
                        let url = tab.url.clone();
                        self.session.update_site(&url, Some(&title), None);
                        self.top_sites = None;
                        self.session_dirty = true;
                    }
                }
                WebEvent::NavState {
                    tab,
                    loading,
                    can_go_back,
                    can_go_forward,
                } => {
                    if let Some(t) = self.tab_mut(tab) {
                        if let Some(loading) = loading {
                            if loading && !t.loading {
                                t.blocked = 0;
                            }
                            t.loading = loading;
                        }
                        t.can_go_back = can_go_back;
                        t.can_go_forward = can_go_forward;
                    }
                }
                WebEvent::FaviconChanged(id, uri) => {
                    if let Some(tab) = self.tab_mut(id) {
                        tab.favicon_url = Some(uri.clone());
                        let url = tab.url.clone();
                        self.session.update_site(&url, None, Some(&uri));
                        self.top_sites = None;
                        self.session_dirty = true;
                    }
                }
                WebEvent::AdBlocked(id) => {
                    if let Some(tab) = self.tab_mut(id) {
                        tab.blocked += 1;
                    }
                }
                WebEvent::OpenInNewTab(url) => {
                    let at = self.active_index() + 1;
                    self.open_tab(&url, at);
                }
                WebEvent::Fullscreen(on) => self.set_fullscreen(on),
                WebEvent::CloseRequested(id) => self.close_tab(id),
                WebEvent::Shortcut(s) => self.handle_shortcut(s),
            }
        }

        while let Ok(res) = self.filter_rx.try_recv() {
            self.filter_status = match res {
                Ok(()) => {
                    self.shield.reload_from_disk();
                    FilterStatus::Updated
                }
                Err(e) => FilterStatus::Failed(e),
            };
        }
    }

    pub fn handle_shortcut(&mut self, s: Shortcut) {
        match s {
            Shortcut::NewTab => {
                self.open_tab(NEW_TAB_URL, self.tabs.len());
            }
            Shortcut::CloseTab => self.close_tab(self.active),
            Shortcut::ReopenClosedTab => {
                if let Some(saved) = self.closed.pop() {
                    let at = self.active_index() + 1;
                    let id = self.open_tab(&saved.url, at);
                    if let Some(tab) = self.tab_mut(id) {
                        tab.title = saved.title;
                        tab.favicon_url = saved.favicon_url;
                    }
                }
            }
            Shortcut::FocusAddressBar => self.begin_edit(),
            Shortcut::NextTab => self.cycle_tab(1),
            Shortcut::PrevTab => self.cycle_tab(-1),
            Shortcut::SelectTab(n) => {
                if let Some(t) = self.tabs.get(n) {
                    self.select(t.id);
                }
            }
            Shortcut::LastTab => {
                if let Some(t) = self.tabs.last() {
                    self.select(t.id);
                }
            }
            Shortcut::Reload => self.webview.reload(self.active),
            Shortcut::Back => self.webview.go_back(self.active),
            Shortcut::Forward => self.webview.go_forward(self.active),
            Shortcut::ToggleFullscreen => self.set_fullscreen(!self.fullscreen),
            Shortcut::OpenSettings => self.open_settings(),
        }
    }

    pub fn handle_action(&mut self, action: AppAction) {
        match action {
            AppAction::NewTab => self.handle_shortcut(Shortcut::NewTab),
            AppAction::CloseTab(id) => self.close_tab(id),
            AppAction::SelectTab(id) => self.select(id),
            AppAction::MoveTab { id, to } => self.move_tab(id, to),
            AppAction::Submit(text) => {
                if std::mem::take(&mut self.adding_shortcut) {
                    if self.settings.add_shortcut(&text) {
                        self.settings.save();
                        self.top_sites = None;
                    }
                } else if let Some(url) = omnibox::resolve_input(&text, self.settings.search_engine) {
                    self.navigate_active(url);
                }
            }
            AppAction::Open(url) => self.navigate_active(url),
            AppAction::Back => self.webview.go_back(self.active),
            AppAction::Forward => self.webview.go_forward(self.active),
            AppAction::Reload => self.webview.reload(self.active),
            AppAction::Stop => self.webview.stop(self.active),
            AppAction::OpenSettings => self.open_settings(),
            AppAction::FocusPage => {
                self.adding_shortcut = false;
                if self.tabs[self.active_index()].page() == Page::Web {
                    self.webview.focus(self.active);
                }
            }
            AppAction::BeginEdit => self.begin_edit(),
            AppAction::Minimize => self.win_cmds.push(WinCmd::Minimize),
            AppAction::ToggleMaximize => self.win_cmds.push(WinCmd::ToggleMaximize),
            AppAction::CloseWindow => self.win_cmds.push(WinCmd::Close),
            AppAction::ToggleAdblock => {
                let on = !self.shield.is_enabled();
                self.shield.set_enabled(on);
                self.webview.set_adblock_filters(on);
                self.settings.adblock_enabled = on;
                self.settings.save();
                // Reload so the change applies to the current page.
                if self
                    .tabs
                    .iter()
                    .any(|t| t.id == self.active && t.page() == Page::Web)
                {
                    self.webview.reload(self.active);
                }
            }
            AppAction::UpdateFilterLists => {
                if !matches!(self.filter_status, FilterStatus::Updating) {
                    self.filter_status = FilterStatus::Updating;
                    let tx = self.filter_tx.clone();
                    let waker = self.waker;
                    self.rt.spawn(async move {
                        let res = AdblockShield::download_community_lists().await.map(|_| ());
                        let _ = tx.send(res);
                        waker.wake();
                    });
                }
            }
            AppAction::SetSearchEngine(e) => {
                self.settings.search_engine = e;
                self.settings.save();
            }
            AppAction::SetRestoreSession(on) => {
                self.settings.restore_session = on;
                self.settings.save();
            }
            AppAction::SetShowRecentSites(on) => {
                self.settings.show_recent_sites = on;
                self.settings.save();
                self.top_sites = None;
            }
            AppAction::AddShortcutPrompt => {
                self.adding_shortcut = true;
                self.omni.begin = Some(String::new());
            }
            AppAction::RemoveShortcut(url) => {
                self.settings.shortcuts.retain(|s| s.url != url);
                self.settings.save();
                self.top_sites = None;
            }
            AppAction::HideTopSite(host) => {
                self.session.hide_site(&host);
                self.top_sites = None;
                self.session_dirty = true;
            }
            AppAction::ClearTopSites => {
                self.session.sites.clear();
                self.session.hidden_sites.clear();
                self.top_sites = None;
                self.session_dirty = true;
            }
        }
    }

    // ----------------------------------------------------------- session

    /// Finish background work that must run on the UI thread but outside request callbacks.
    pub fn apply_background_work(&mut self) {
        self.shield.apply_pending();
    }

    fn snapshot_session(&mut self) {
        self.session.tabs = self
            .tabs
            .iter()
            .map(|t| SavedTab {
                url: t.url.clone(),
                title: t.title.clone(),
                favicon_url: t.favicon_url.clone(),
            })
            .collect();
        self.session.active = self.active_index();
        self.session_dirty = false;
        self.last_session_save = Instant::now();
    }

    /// Write the session on a blocking worker so disk/antivirus latency never stalls painting.
    fn save_session_in_background(&mut self) {
        self.snapshot_session();
        let session = self.session.clone();
        self.rt.spawn_blocking(move || session.save());
    }

    /// Synchronous save, for shutdown.
    pub fn save_session(&mut self) {
        self.snapshot_session();
        self.session.save();
    }

    // -------------------------------------------------------------- frame

    /// Poll events, lay out and paint the whole window, and sync the native web view.
    /// Returns the actions to run once painting is finished.
    pub fn frame(&mut self, ui: &mut Ui) {
        self.apply_background_work();
        for url in self.favicons.poll() {
            ui.g.forget_image(&url);
        }
        self.poll_webview();

        let mut actions = Vec::new();
        let (w, h) = ui.g.size;
        let idx = self.active_index();
        let active_id = self.tabs[idx].id;
        let page = self.tabs[idx].page();
        let windowed = !self.fullscreen && !ui.maximized;

        // While a live web view covers the page area and nothing about the layout changed, only
        // the chrome needs repainting (tab spinner, progress bar): skipping the page-sized fill
        // keeps loading animations off the CPU.
        let fresh = ui.g.take_fresh();
        let size_key = (w.to_bits(), h.to_bits());
        let chrome_only = page == Page::Web
            && !fresh
            && !self.fullscreen
            && !self.minimized
            && self.init_error.is_none()
            && self.last_page == Some(Page::Web)
            && self.last_size == size_key
            && self.webview.is_live(active_id);
        self.last_page = Some(page);
        self.last_size = size_key;

        if chrome_only {
            ui.g.fill_rect(
                Rect::ltrb(0.0, 0.0, w, tabstrip::HEIGHT + toolbar::HEIGHT),
                0.0,
                theme::FRAME,
            );
        } else {
            ui.g.clear(theme::FRAME);
        }
        let mut content_top = 0.0;
        if !self.fullscreen {
            let strip = Rect::ltrb(0.0, 0.0, w, tabstrip::HEIGHT);
            tabstrip::render(
                ui,
                strip,
                &mut self.strip,
                &self.tabs,
                active_id,
                &mut self.favicons,
                &mut actions,
            );
            let bar = Rect::ltrb(0.0, tabstrip::HEIGHT, w, tabstrip::HEIGHT + toolbar::HEIGHT);
            toolbar::render(
                ui,
                bar,
                &mut self.omni,
                ToolbarData {
                    tab: &self.tabs[idx],
                    adblock_on: self.shield.is_enabled(),
                    search_engine: self.settings.search_engine,
                },
                &mut actions,
            );
            content_top = tabstrip::HEIGHT + toolbar::HEIGHT;
        }
        let content = Rect::ltrb(0.0, content_top, w, h);

        let mut web_rect: Option<Rect> = None;
        match page {
            Page::NewTab => {
                let tiles = &*self
                    .top_sites
                    .get_or_insert_with(|| build_tiles(&self.settings, &self.session));
                newtab::render(
                    ui,
                    content,
                    self.settings.search_engine,
                    tiles,
                    &mut self.favicons,
                    &mut actions,
                );
            }
            Page::Settings => settings::render(
                ui,
                content,
                &mut self.settings_ui,
                SettingsData {
                    settings: &self.settings,
                    rule_count: self.shield.rule_count(),
                    blocked_total: self.shield.total_blocked(),
                    filter_status: &self.filter_status,
                    top_site_count: self.session.sites.len(),
                    adding_shortcut: self.adding_shortcut,
                },
                &mut self.favicons,
                &mut actions,
            ),
            Page::Web => {
                if !chrome_only {
                    ui.g.fill_rect(content, 0.0, theme::PAGE);
                }
                match self.init_error.clone() {
                    Some(err) if !self.webview.has(active_id) => {
                        if error::render(ui, content, &err) {
                            self.init_error = None;
                            let url = self.tabs[idx].url.clone();
                            self.webview.navigate(active_id, &url);
                        }
                    }
                    _ if windowed => {
                        let m = RESIZE_MARGIN;
                        web_rect = Some(Rect::ltrb(
                            content.l + m,
                            content.t,
                            content.r - m,
                            content.b - m,
                        ));
                    }
                    _ => web_rect = Some(content),
                }
            }
        }

        if windowed {
            // The web view is inset so the resize grips stay reachable; paint that inset in the
            // frame colour so it reads as a uniform window border on every page type.
            let m = RESIZE_MARGIN;
            let t = content_top;
            ui.g.fill_rect(Rect::ltrb(0.0, t, m, h), 0.0, theme::FRAME);
            ui.g.fill_rect(Rect::ltrb(w - m, t, w, h), 0.0, theme::FRAME);
            ui.g.fill_rect(Rect::ltrb(0.0, h - m, w, h), 0.0, theme::FRAME);
        }

        // Keep the native child windows in sync with the layout.
        match web_rect {
            Some(r) if !self.minimized => {
                self.webview
                    .set_bounds(active_id, to_physical_rect(r, ui.g.scale));
                self.webview.show_only(Some(active_id));
            }
            _ => self.webview.show_only(None),
        }
        self.webview.maintain();
        ui.request_frame_after(Duration::from_secs(60));

        for action in actions {
            self.handle_action(action);
        }

        // Window title follows the active tab.
        let title = {
            let t = &self.tabs[self.active_index()];
            match t.page() {
                Page::NewTab => "Terse".to_string(),
                _ => format!("{} - Terse", t.display_title()),
            }
        };
        if title != self.window_title {
            self.win_cmds.push(WinCmd::Title(title.clone()));
            self.window_title = title;
        }

        if self.session_dirty && self.last_session_save.elapsed() >= Duration::from_secs(2) {
            self.save_session_in_background();
        } else if self.session_dirty {
            ui.request_frame_after(Duration::from_secs(2));
        }
    }
}

/// New Tab tiles: the user's pinned shortcuts first, then (if enabled) recent sites.
fn build_tiles(settings: &AppSettings, session: &Session) -> Vec<Tile> {
    let mut tiles: Vec<Tile> = settings
        .shortcuts
        .iter()
        .map(|s| {
            let host = host_of(&s.url).unwrap_or_else(|| s.title.clone());
            let known = session.sites.get(&host);
            Tile {
                title: known.map_or_else(|| s.title.clone(), |k| k.title.clone()),
                favicon_url: known.and_then(|k| k.favicon_url.clone()).or_else(|| Some(s.icon_url())),
                url: s.url.clone(),
                host,
                pinned: true,
            }
        })
        .collect();
    if settings.show_recent_sites {
        for (host, site) in session.top_sites(MAX_SHORTCUTS) {
            if tiles.len() >= MAX_SHORTCUTS {
                break;
            }
            if tiles.iter().all(|t| t.host != host) {
                tiles.push(Tile {
                    host,
                    url: site.url,
                    title: site.title,
                    favicon_url: site.favicon_url,
                    pinned: false,
                });
            }
        }
    }
    tiles
}

fn to_physical_rect(r: Rect, scale: f32) -> PhysicalRect {
    let (l, t) = ((r.l * scale).round() as i32, (r.t * scale).round() as i32);
    let (rr, b) = ((r.r * scale).round() as i32, (r.b * scale).round() as i32);
    PhysicalRect {
        x: l,
        y: t,
        width: (rr - l).max(1),
        height: (b - t).max(1),
    }
}

