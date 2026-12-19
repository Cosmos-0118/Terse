//! Browser controller: owns tabs, routes UI actions and WebView2 events, and lays out the window.

pub mod actions;
mod autocomplete;
mod permissions;
mod startpage;
mod tabs;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use tokio::runtime::Handle;

use crate::engine::adblock::AdblockShield;
use crate::engine::favicon::FaviconCache;
use crate::engine::suggest::SuggestClient;
use crate::engine::tor::{TorSession, TorState};
use crate::engine::update::{UpdateEvent, UpdateStatus};
use crate::engine::webview::{IncognitoNetConfig, PhysicalRect, StartView, WebEvent, WebViewHost};
use crate::model::autocomplete::{AutocompleteIndex, QueryResult};
use crate::model::blocklog::{self, BlockEntry, BlockLog};
use crate::model::bookmarks::Bookmarks;
use crate::model::downloads::{DownloadState, Downloads, default_downloads_dir};
use crate::model::history::{History, now_secs};
use crate::model::omnibox::{self, host_of};
use crate::model::session::{SavedTab, Session};
use crate::model::settings::{
    AppSettings, EngineFlags, MAX_SHORTCUTS, ParsedProxy, parse_incognito_proxy,
};
use crate::model::shortcuts::Shortcut;
use crate::model::tab::{
    BOOKMARKS_URL, DOWNLOADS_URL, HISTORY_URL, INCOGNITO_URL, NEW_TAB_URL, Page, Tab,
};
use crate::platform::clock::local_offset_secs;
use crate::platform::gfx::{Pt, Rect};
use crate::platform::wake::Waker;
use crate::ui::chrome::bookmarks_bar;
use crate::ui::chrome::tabstrip::{self, TabStripState};
use crate::ui::chrome::toolbar::{self, OmniboxState, ToolbarData};
use crate::ui::pages::bookmarks::{self, BookmarksData, BookmarksState};
use crate::ui::pages::downloads::{self, DownloadsData, DownloadsState};
use crate::ui::pages::history::{self, HistoryData, HistoryState};
use crate::ui::pages::incognito::{self, IncognitoData, IncognitoState};
use crate::ui::pages::newtab::Tile;
use crate::ui::pages::settings::{self, FilterStatus, SettingsData, SettingsState};
use crate::ui::pages::{error, newtab};
use crate::ui::{Ui, theme};

pub use actions::{AppAction, ContextMenuEntry, LaunchConfig, WinCmd};
pub use autocomplete::OmniEditUpdate;
use crate::engine::file_icon::FileIcons;

/// Window-edge band (DIPs) left uncovered by the web view so the borderless window can be
/// resized from its left, right and bottom edges.
pub const RESIZE_MARGIN: f32 = 4.0;

/// How long the "Blocked ... Allow once" chip stays in the toolbar.
const NOTICE_TTL: std::time::Duration = std::time::Duration::from_secs(12);
/// How long transient toolbar toasts (e.g. "Copied URL") stay visible.
const TOAST_TTL: std::time::Duration = std::time::Duration::from_secs(2);

/// The most recent popup or redirect the shield cancelled, so it can be allowed.
struct Notice {
    tab: u64,
    popup: bool,
    url: String,
    at: Instant,
}

/// The chrome's page colour as 8-bit RGB.
fn page_rgb() -> [u8; 3] {
    let c = theme::page();
    [c.r, c.g, c.b].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// Layout the native web views must match once the current frame is on screen.
struct PendingSync {
    web_rect: Option<Rect>,
    start_rect: Option<Rect>,
    active_id: u64,
    page: Page,
}

/// What `sync_webviews` last applied to the native web views. An animation frame that finds
/// everything unchanged skips the COM calls (`SetBounds`, `SetIsVisible`, ...) altogether.
#[derive(Clone, Copy, PartialEq)]
struct SyncKey {
    web: Option<PhysicalRect>,
    start: Option<PhysicalRect>,
    active_id: u64,
    page: Page,
    minimized: bool,
    bg: [u8; 3],
}

/// Web view upkeep (hidden-tab demotion, suspension, discarding) runs at most this often while
/// something is animating, so its COM work never lands inside an animation frame.
const MAINTAIN_BUSY_DELAY: Duration = Duration::from_millis(250);

pub struct TerseApp {
    rt: Handle,
    incognito: bool,
    tor_mode: bool,
    tor: Option<TorSession>,
    pending_tor_url: Option<String>,
    incognito_net: IncognitoNetConfig,
    notice: Option<Notice>,
    /// A site's permission question showing in the toolbar.
    permission: Option<permissions::PermPrompt>,
    /// Notification cards on screen: notification id -> the tab that posted it.
    notifications: std::collections::HashMap<u64, u64>,
    toast: Option<(String, Instant)>,
    shield: Rc<AdblockShield>,
    pub webview: WebViewHost,
    favicons: FaviconCache,
    file_icons: FileIcons,

    settings: AppSettings,
    session: Session,
    session_dirty: bool,
    last_session_save: Instant,
    /// This window restores and saves `session.json` (see `platform::session_owner`).
    owns_session: bool,
    history: History,
    /// Bumped on every change to `history`, so the History page knows when to regroup.
    history_rev: u64,
    history_dirty: bool,
    last_history_save: Instant,
    downloads: Downloads,
    downloads_rev: u64,
    downloads_dirty: bool,
    last_downloads_save: Instant,
    bookmarks: Bookmarks,
    /// A background write of the settings / bookmarks was queued; shutdown flushes them.
    settings_dirty: bool,
    bookmarks_dirty: bool,
    /// Timestamp of the last completed download, for the brief toolbar completion ring.
    download_done_at: Option<Instant>,
    /// Engine switches the WebView2 environment booted with (changes need a restart).
    engine_at_boot: EngineFlags,
    /// What the shield stopped this run (memory only).
    blocklog: BlockLog,
    /// Cached New Tab tiles; cleared whenever visit data changes.
    top_sites: Option<Vec<Tile>>,
    adding_shortcut: bool,
    editing_proxy: bool,

    tabs: Vec<Tab>,
    active: u64,
    next_id: u64,
    closed: Vec<SavedTab>,

    strip: TabStripState,
    pub omni: OmniboxState,
    ac_index: AutocompleteIndex,
    ac_fingerprint: (u64, usize, usize, usize),
    ac_result: QueryResult,
    ac_selected: Option<usize>,
    ac_open: bool,
    omni_typed: String,
    suggest: SuggestClient,
    settings_ui: SettingsState,
    history_ui: HistoryState,
    incognito_ui: IncognitoState,
    downloads_ui: DownloadsState,
    bookmarks_ui: BookmarksState,
    filter_status: FilterStatus,
    init_error: Option<String>,
    pub fullscreen: bool,
    pub minimized: bool,
    window_title: String,
    /// What the previous frame painted, to know when the page area can be left untouched.
    last_page: Option<Page>,
    last_size: (u32, u32),
    last_windowed: bool,
    last_bookmarks_bar: bool,
    pub win_cmds: Vec<WinCmd>,
    waker: Waker,

    /// `Ok(n)`: the check finished and `n` lists changed.
    filter_tx: Sender<Result<usize, String>>,
    filter_rx: Receiver<Result<usize, String>>,
    /// When a background filter check last started; paces the automatic re-checks.
    last_filter_check: Instant,
    /// Result of a background Tor bundle update.
    tor_update_tx: Sender<Result<(), String>>,
    tor_update_rx: Receiver<Result<(), String>>,
    tor_updating: bool,
    /// Terse's own updates (Settings > About).
    update: UpdateStatus,
    update_tx: Sender<UpdateEvent>,
    update_rx: Receiver<UpdateEvent>,

    /// Installed Start Page themes, and the active one (if it still exists).
    themes: Vec<String>,
    start_theme: Option<String>,
    /// The Start Page needs its data (shortcuts, colours) pushed again.
    start_dirty: bool,
    /// Web view layout computed by `frame`, applied by `sync_webviews` after presenting.
    pending_sync: Option<PendingSync>,
    last_sync: Option<SyncKey>,
    last_sync_theme: Option<String>,
    /// Earliest time the web views' upkeep (`maintain`) needs to run again.
    next_maintain_at: Instant,
    /// The active theme has a snapshot to go back to.
    can_undo: bool,
    /// The active theme's wallpaper, and the progress of choosing a new one.
    start_wallpaper: Option<crate::model::themes::Wallpaper>,
    media_status: settings::MediaStatus,
    media_tx: Sender<Result<(String, crate::model::themes::Wallpaper), String>>,
    media_rx: Receiver<Result<(String, crate::model::themes::Wallpaper), String>>,
    /// Fingerprint of the theme's files and when it was last checked (live reload).
    start_fp: u64,
    start_fp_at: Instant,
}

impl TerseApp {
    pub fn new(hwnd: isize, rt: Handle, launch: LaunchConfig) -> Self {
        let tor_mode = launch.tor;
        let incognito = launch.incognito || tor_mode;
        crate::model::storage::set_incognito(incognito);
        let waker = Waker(hwnd);
        let settings = AppSettings::load();
        crate::engine::telemetry::set_enabled(!incognito && settings.telemetry);
        crate::perf::set_enabled(!incognito && settings.perf_log);
        crate::ui::theme::set(settings.theme);
        crate::ui::theme::set_incognito(incognito);
        crate::engine::webview::set_search_template(settings.search_engine.template());
        let shield = Rc::new(AdblockShield::new(settings.adblock_enabled, waker));
        WebViewHost::set_blank_canvas(page_rgb());
        let downloads = if incognito {
            Downloads::default()
        } else {
            Downloads::load()
        };
        let mut engine_at_boot = EngineFlags::from_settings(&settings);
        if incognito {
            engine_at_boot.preload_pages = false;
            engine_at_boot.casting = false;
        }
        let custom_proxy = if incognito && !tor_mode {
            settings
                .incognito
                .proxy_url
                .as_deref()
                .and_then(|raw| parse_incognito_proxy(raw).ok())
        } else {
            None
        };
        let incognito_net = IncognitoNetConfig {
            incognito,
            tor: tor_mode,
            doh_mode: settings.incognito.doh_provider.template().map(|_| {
                if settings.incognito.doh_strict {
                    "secure"
                } else {
                    "automatic"
                }
            }),
            doh_templates: settings
                .incognito
                .doh_provider
                .template()
                .map(str::to_string),
            https_first: settings.incognito.https_first,
            strict_tracking: settings.incognito.strict_tracking,
            webrtc_block: settings.incognito.webrtc_block,
            gpc_and_referer: settings.incognito.gpc_and_referer,
            anti_fingerprint: settings.incognito.anti_fingerprint,
            proxy: custom_proxy,
        };
        let webview = WebViewHost::new(
            hwnd,
            Rc::clone(&shield),
            waker,
            engine_at_boot,
            settings.download_dir.clone(),
            downloads.next_id(),
            incognito_net.clone(),
        );
        let tor = if tor_mode {
            let work_dir = webview
                .ephemeral_udd()
                .cloned()
                .unwrap_or_else(std::env::temp_dir);
            Some(TorSession::start(rt.clone(), waker, work_dir))
        } else {
            None
        };
        webview.set_appearance(crate::ui::theme::is_dark(), settings.force_dark_pages);
        webview.set_autofill(
            !incognito && settings.save_passwords,
            !incognito && settings.autofill_forms,
        );
        let session = if incognito {
            Session::default()
        } else {
            Session::load()
        };
        let history = if incognito {
            History::default()
        } else {
            History::load()
        };
        let favicons = if incognito {
            FaviconCache::new_ephemeral(rt.clone(), waker)
        } else {
            FaviconCache::new(rt.clone(), waker)
        };
        let (filter_tx, filter_rx) = mpsc::channel();
        let (tor_update_tx, tor_update_rx) = mpsc::channel();
        let (update_tx, update_rx) = mpsc::channel();
        let (media_tx, media_rx) = mpsc::channel();

        shield.set_disabled_sites(settings.shield_off_sites.clone());
        let mut app = Self {
            incognito,
            tor_mode,
            tor,
            pending_tor_url: None,
            incognito_net,
            notice: None,
            permission: None,
            notifications: std::collections::HashMap::new(),
            toast: None,
            favicons,
            file_icons: FileIcons::new(waker),
            suggest: SuggestClient::new(rt.clone(), waker),
            rt,
            shield,
            webview,
            settings,
            session,
            session_dirty: false,
            owns_session: !incognito && crate::platform::session_owner::try_claim(),
            top_sites: None,
            adding_shortcut: false,
            editing_proxy: false,
            last_session_save: Instant::now(),
            history,
            history_rev: 0,
            history_dirty: false,
            last_history_save: Instant::now(),
            downloads,
            downloads_rev: 0,
            downloads_dirty: false,
            last_downloads_save: Instant::now(),
            bookmarks: Bookmarks::load(),
            settings_dirty: false,
            bookmarks_dirty: false,
            download_done_at: None,
            engine_at_boot,
            blocklog: BlockLog::default(),
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            closed: Vec::new(),
            strip: TabStripState::default(),
            omni: OmniboxState::default(),
            ac_index: AutocompleteIndex::new(),
            ac_fingerprint: (u64::MAX, 0, 0, 0),
            ac_result: QueryResult::default(),
            ac_selected: None,
            ac_open: false,
            omni_typed: String::new(),
            settings_ui: SettingsState::default(),
            history_ui: HistoryState::default(),
            incognito_ui: IncognitoState::default(),
            downloads_ui: DownloadsState::default(),
            bookmarks_ui: BookmarksState::default(),
            filter_status: FilterStatus::Idle,
            init_error: None,
            fullscreen: false,
            minimized: false,
            window_title: String::new(),
            last_page: None,
            last_size: (0, 0),
            last_windowed: false,
            last_bookmarks_bar: false,
            win_cmds: Vec::new(),
            waker,
            filter_tx,
            filter_rx,
            last_filter_check: Instant::now(),
            tor_update_tx,
            tor_update_rx,
            tor_updating: false,
            update: UpdateStatus::Idle,
            update_tx,
            update_rx,
            themes: Vec::new(),
            start_theme: None,
            start_dirty: true,
            pending_sync: None,
            last_sync: None,
            last_sync_theme: None,
            next_maintain_at: Instant::now(),
            can_undo: false,
            start_wallpaper: None,
            media_status: settings::MediaStatus::Idle,
            media_tx,
            media_rx,
            start_fp: 0,
            start_fp_at: Instant::now(),
        };
        if !incognito {
            let _ = crate::model::themes::install_sdk();
            app.refresh_start();

            // The full lists carry the `$popup` / redirect rules; fetch them on first run and
            // refresh them daily (see `maybe_refresh_filters`) instead of waiting for a manual update.
            if app.settings.adblock_enabled && AdblockShield::lists_stale() {
                app.start_filter_update();
            }
        }

        let initial_url = launch
            .initial_url
            .as_deref()
            .and_then(|u| omnibox::resolve_input(u, app.settings.search_engine));

        if incognito {
            if tor_mode {
                app.pending_tor_url = initial_url;
                app.open_tab(NEW_TAB_URL, 0);
            } else {
                let target = initial_url.as_deref().unwrap_or(NEW_TAB_URL);
                app.open_tab(target, 0);
            }
            app.session_dirty = false;
            return app;
        }

        // Restore the previous session (tabs load lazily when first selected). Another open
        // window owns it, so a second window starts fresh instead of duplicating those tabs.
        let saved = std::mem::take(&mut app.session.tabs);
        let saved_active = app.session.active;
        if app.owns_session && app.settings.restore_session && !saved.is_empty() {
            for s in &saved {
                let id = app.alloc_id();
                let mut tab = Tab::new(id, &s.url);
                if !s.title.is_empty() {
                    tab.title = s.title.clone();
                }
                tab.favicon_url = s.favicon_url.clone();
                tab.pinned = s.pinned;
                tab.media_time = s.media_time;
                app.tabs.push(tab);
            }
            // Keep pinned tabs contiguous on the left even if session.json was edited manually.
            let active_id_before = app
                .tabs
                .get(saved_active.min(app.tabs.len() - 1))
                .map(|t| t.id);
            app.tabs.sort_by_key(|t| !t.pinned);
            let id = active_id_before
                .filter(|id| app.tabs.iter().any(|t| t.id == *id))
                .unwrap_or_else(|| app.tabs[0].id);
            app.select(id);
            // Launching onto a New Tab starts in the address bar, like opening one.
            if app.tabs.iter().any(|t| t.id == id && t.page() == Page::NewTab) {
                app.begin_edit();
            }
            // Restoring isn't a change worth rewriting the session file for.
            app.session_dirty = false;
            if let Some(url) = initial_url {
                app.open_tab(&url, app.tabs.len());
            }
        } else {
            let target = initial_url.as_deref().unwrap_or(NEW_TAB_URL);
            app.open_tab(target, app.tabs.len());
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
            self.webview.trim_hidden();
        }
    }

    // ------------------------------------------------------------ events

    pub fn poll_events(&mut self) {
        if let Some(socks_port) = self.tor.as_mut().and_then(TorSession::poll) {
            self.incognito_net.proxy = Some(ParsedProxy {
                scheme: "socks5".into(),
                host: "127.0.0.1".into(),
                port: socks_port,
                auth: None,
            });
            self.webview.activate_tor_proxy(socks_port);
            self.show_toast("Connected to Tor");
            if let Some(url) = self.pending_tor_url.take() {
                self.navigate_active(url);
            }
        }
        for ev in self.webview.poll_events() {
            match ev {
                WebEvent::Ready(id) => {
                    if id == self.active && !self.omni.editing && self.omni.begin.is_none() {
                        self.webview.focus(id);
                    }
                }
                WebEvent::PageFocused => {}
                WebEvent::BrowsingDataCleared(res) => {
                    self.history_ui.clear_data_finished(res.is_ok());
                    match res {
                        Ok(()) => self.show_toast("Browsing data cleared"),
                        Err(msg) => {
                            tracing::warn!("{msg}");
                            self.show_toast(msg);
                        }
                    }
                }
                WebEvent::InitFailed(msg) => {
                    tracing::warn!("{msg}");
                    self.init_error = Some(msg);
                    for t in &mut self.tabs {
                        t.loading = false;
                        t.load.reset();
                    }
                }
                WebEvent::Permission { tab, id, url, kind, quiet } => {
                    // A request nobody clicked for waits: the padlock menu offers it.
                    if !quiet && self.index_of(tab).is_some() {
                        self.permission = Some(permissions::PermPrompt::new(tab, id, url, kind));
                    }
                }
                WebEvent::Notification { tab, id, origin, title, body, tag } => {
                    self.show_notification(tab, id, &origin, title, body, tag);
                }
                WebEvent::NotificationClosed(id) => {
                    self.notifications.remove(&id);
                    self.webview.report_notification(id, false);
                    self.win_cmds.push(WinCmd::ToastClose(id));
                }
                WebEvent::UrlChanged(id, url) => {
                    let left_site = self
                        .tabs
                        .iter()
                        .find(|t| t.id == id)
                        .is_some_and(|t| omnibox::origin_of(&t.url) != omnibox::origin_of(&url));
                    if left_site {
                        self.drop_permission_requests(id);
                    }
                    // Icon the previous visit to the destination site recorded, shown at once.
                    let known_icon = if self.incognito {
                        None
                    } else {
                        host_of(&url)
                            .and_then(|h| self.session.sites.get(&h))
                            .and_then(|s| s.favicon_url.clone())
                    };
                    if let Some(tab) = self.tab_mut(id) {
                        let host_changed = host_of(&tab.url) != host_of(&url);
                        if host_changed {
                            // Never keep the previous site's icon on a new site; the real one
                            // follows from the web view's favicon events.
                            tab.favicon_url = known_icon;
                        }
                        let new_site = host_changed || tab.title == tab.fallback_title();
                        if !same_page(&tab.url, &url) {
                            tab.media_time = 0.0;
                            tab.draft = None;
                        }
                        tab.url = url.clone();
                        if !self.incognito {
                            if url.starts_with("http") && new_site {
                                self.session.record_visit(&url);
                                self.top_sites = None;
                            }
                            if self.history.record(&url, now_secs()) {
                                self.history_rev += 1;
                                self.history_dirty = true;
                            }
                            self.session_dirty = true;
                        }
                    }
                }
                WebEvent::NavReverted(id, url) => {
                    if let Some(tab) = self.tab_mut(id) {
                        // The tab's first navigation became a download: there is no page behind
                        // it, so show the New Tab page (as Chrome does) instead of a blank view.
                        tab.url = if url == "about:blank" && !tab.popup {
                            NEW_TAB_URL.to_string()
                        } else {
                            url
                        };
                        if tab.page() != Page::Web {
                            tab.title = tab.fallback_title();
                        }
                        tab.loading = false;
                        tab.load.reset();
                        if !self.incognito {
                            self.session_dirty = true;
                        }
                    }
                }
                WebEvent::TitleChanged(id, title) => {
                    if let Some(tab) = self.tab_mut(id) {
                        tab.title = title.clone();
                        let url = tab.url.clone();
                        if !self.incognito {
                            self.session.update_site(&url, Some(&title), None);
                            if self.history.set_title(&url, &title) {
                                self.history_rev += 1;
                                self.history_dirty = true;
                            }
                            self.top_sites = None;
                            self.session_dirty = true;
                        }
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
                            if loading {
                                if !t.loading {
                                    t.blocked = 0;
                                }
                                t.load.start();
                            } else {
                                t.load.finish();
                            }
                            t.loading = loading;
                        }
                        t.web_can_go_back = can_go_back;
                        t.web_can_go_forward = can_go_forward;
                        if loading == Some(true) && !can_go_forward {
                            t.fwd_stack.clear();
                        }
                        t.sync_nav_flags();
                    }
                }
                WebEvent::ContentLoading(id) => {
                    if let Some(t) = self.tab_mut(id) {
                        t.load.content_loading();
                    }
                }
                WebEvent::DomReady(id) => {
                    if let Some(t) = self.tab_mut(id) {
                        t.load.dom_ready();
                    }
                }
                WebEvent::FaviconChanged(id, uri) => {
                    if let Some(tab) = self.tab_mut(id) {
                        if uri.is_empty() {
                            // The page declares no icon (PDFs, bare sites): like Chrome, try the
                            // origin's /favicon.ico. Not recorded as the site's icon.
                            tab.favicon_url = default_favicon_url(&tab.url);
                        } else {
                            let changed = tab.favicon_url.as_deref() != Some(uri.as_str());
                            tab.favicon_url = Some(uri.clone());
                            let url = tab.url.clone();
                            if changed && !self.incognito {
                                self.session.update_site(&url, None, Some(&uri));
                                self.top_sites = None;
                                self.session_dirty = true;
                            }
                        }
                    }
                }
                WebEvent::FaviconData(uri, bytes) => self.favicons.provide(uri, bytes),
                WebEvent::AdBlocked(id) => {
                    if let Some(tab) = self.tab_mut(id) {
                        tab.blocked += 1;
                    }
                }
                WebEvent::BlockLog { kind, url, resource, page } => {
                    self.blocklog.push(BlockEntry {
                        time: now_secs(),
                        host: host_of(&url).unwrap_or_default(),
                        page_host: host_of(&page).unwrap_or_default(),
                        resource: blocklog::resource_label(resource).to_string(),
                        kind,
                        url,
                    });
                }
                WebEvent::OpenInNewTab(url) => {
                    let at = self.active_index() + 1;
                    self.open_tab(&url, at);
                }
                WebEvent::OpenInIncognito(url) => {
                    crate::platform::window::spawn_window(true, false, Some(&url));
                }
                WebEvent::OpenInTor(url) => {
                    crate::platform::window::spawn_window(true, true, Some(&url));
                }
                WebEvent::Blocked { tab, popup, url } => {
                    self.notice = Some(Notice {
                        tab,
                        popup,
                        url,
                        at: Instant::now(),
                    });
                }
                WebEvent::PopupOpened { tab, opener, url } => {
                    self.open_popup_tab(tab, opener, &url);
                }
                WebEvent::Fullscreen(on) => self.set_fullscreen(on),
                WebEvent::AudioState { tab, playing, muted } => {
                    if let Some(t) = self.tab_mut(tab) {
                        t.playing_audio = playing;
                        t.muted = muted;
                    }
                }
                WebEvent::MediaTime { tab, url, secs } => {
                    let incognito = self.incognito;
                    if let Some(t) = self.tab_mut(tab)
                        && same_page(&t.url, &url)
                        && t.media_time != secs
                    {
                        t.media_time = secs;
                        if !incognito {
                            self.session_dirty = true;
                        }
                    }
                }
                WebEvent::ZoomChanged(id, factor) => {
                    if let Some(t) = self.tab_mut(id) {
                        t.zoom = factor;
                    }
                }
                WebEvent::CloseRequested(id) => self.close_tab_from_web(id),
                WebEvent::Shortcut(s) => self.handle_shortcut(s),
                ev @ (WebEvent::StartPageReady
                | WebEvent::StartSearch(_)
                | WebEvent::StartNavigate { .. }
                | WebEvent::StartCustomize
                | WebEvent::StartChrome(_)) => {
                    self.handle_start_event(ev);
                }
                WebEvent::DownloadStarted {
                    id,
                    url,
                    path,
                    mime,
                    total_bytes,
                } => {
                    self.downloads
                        .start(id, url, path, mime, total_bytes, now_secs());
                    self.downloads_rev += 1;
                    if !self.incognito {
                        self.downloads_dirty = true;
                    }
                }
                WebEvent::DownloadProgress {
                    id,
                    received,
                    total,
                } => {
                    if self
                        .downloads
                        .update_progress(id, received, total, Instant::now())
                    {
                        self.downloads_rev += 1;
                    }
                }
                WebEvent::DownloadState {
                    id,
                    state,
                    received,
                    total,
                    can_resume,
                    reason,
                    path,
                } => {
                    if self.downloads.update_state(
                        id,
                        state,
                        received,
                        total,
                        can_resume,
                        reason,
                        path,
                        now_secs(),
                    ) {
                        self.downloads_rev += 1;
                        if !self.incognito {
                            self.downloads_dirty = true;
                        }
                        if state == DownloadState::Completed
                            && self.tabs[self.active_index()].page() != Page::Downloads
                        {
                            self.download_done_at = Some(Instant::now());
                        }
                    }
                }
            }
        }

        while let Ok(res) = self.filter_rx.try_recv() {
            self.filter_status = match res {
                Ok(changed) => {
                    // Nothing changed upstream: keep the compiled engine as is.
                    if changed > 0 {
                        self.shield.reload_from_disk();
                    }
                    FilterStatus::Updated
                }
                Err(e) => FilterStatus::Failed(e),
            };
        }

        while let Ok(res) = self.tor_update_rx.try_recv() {
            self.tor_updating = false;
            match res {
                Ok(()) => self.show_toast(format!(
                    "Tor updated to {}",
                    crate::engine::tor::TOR_VERSION
                )),
                Err(e) => self.show_toast(format!("Tor update failed: {e}")),
            }
        }

        while let Ok(ev) = self.update_rx.try_recv() {
            self.on_update_event(ev);
        }
    }

    /// Shields off (or back on) for the active tab's site, then reload it.
    fn toggle_site_trust(&mut self) {
        let Some(url) = self.tabs.iter().find(|t| t.id == self.active).map(|t| t.url.clone())
        else {
            return;
        };
        let Some(host) = host_of(&url) else { return };
        let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
        if self.shield.site_disabled(&url) {
            // Also drops a parent-domain entry that was covering this host.
            self.settings
                .shield_off_sites
                .retain(|h| host != *h && !host.ends_with(&format!(".{h}")));
        } else {
            self.settings.shield_off_sites.push(host);
        }
        self.shield
            .set_disabled_sites(self.settings.shield_off_sites.clone());
        // In incognito mode, site trust overrides stay strictly in-memory so visited hosts never
        // leak into settings.json.
        if !self.incognito {
            self.save_settings();
        }
        self.notice = None;
        self.webview.reload(self.active);
    }

    fn on_update_event(&mut self, ev: UpdateEvent) {
        match ev {
            UpdateEvent::Checked(Ok(release)) if release.is_newer() => {
                self.update = UpdateStatus::Available(release);
            }
            UpdateEvent::Checked(Ok(_)) => self.update = UpdateStatus::UpToDate,
            UpdateEvent::Checked(Err(error)) => {
                self.update = UpdateStatus::Failed { release: None, error };
            }
            UpdateEvent::Progress { received: r, total: t } => {
                if let UpdateStatus::Downloading { received, total, .. } = &mut self.update {
                    (*received, *total) = (r, t);
                }
            }
            UpdateEvent::Launched(Ok(())) => {
                // Setup waits for Terse to close, replaces the files and starts it again.
                self.update = UpdateStatus::Installing;
                self.win_cmds.push(WinCmd::Close);
            }
            UpdateEvent::Launched(Err(error)) => {
                let release = match std::mem::take(&mut self.update) {
                    UpdateStatus::Downloading { release, .. } => Some(release),
                    _ => None,
                };
                self.update = UpdateStatus::Failed { release, error };
            }
        }
    }

    /// Ask GitHub for the latest release in the background (no-op while busy).
    fn check_for_updates(&mut self) {
        if matches!(
            self.update,
            UpdateStatus::Checking | UpdateStatus::Downloading { .. } | UpdateStatus::Installing
        ) {
            return;
        }
        self.update = UpdateStatus::Checking;
        let (tx, waker) = (self.update_tx.clone(), self.waker);
        self.rt.spawn(async move {
            let _ = tx.send(UpdateEvent::Checked(crate::engine::update::check().await));
            waker.wake();
        });
    }

    /// Download and run the release the last check found; a copy that can't update itself
    /// (the portable ZIP) opens the release page instead.
    fn install_update(&mut self) {
        let release = match &self.update {
            UpdateStatus::Available(r) | UpdateStatus::Failed { release: Some(r), .. } => r.clone(),
            _ => return,
        };
        if !release.can_install() {
            self.open_release_page();
            return;
        }
        self.update = UpdateStatus::Downloading { release: release.clone(), received: 0, total: None };
        let (tx, waker) = (self.update_tx.clone(), self.waker);
        self.rt.spawn(async move {
            let res = crate::engine::update::install(release, tx.clone(), waker).await;
            let _ = tx.send(UpdateEvent::Launched(res));
            waker.wake();
        });
    }

    fn open_release_page(&mut self) {
        let url = match &self.update {
            UpdateStatus::Available(r)
            | UpdateStatus::Downloading { release: r, .. }
            | UpdateStatus::Failed { release: Some(r), .. } => r.page_url.clone(),
            _ => crate::engine::update::RELEASES_URL.to_string(),
        };
        let at = self.active_index() + 1;
        self.open_tab(&url, at);
    }

    /// Download the community filter lists in the background (no-op while one is running).
    fn start_filter_update(&mut self) {
        if self.incognito || matches!(self.filter_status, FilterStatus::Updating) {
            return;
        }
        self.filter_status = FilterStatus::Updating;
        self.last_filter_check = Instant::now();
        let tx = self.filter_tx.clone();
        let waker = self.waker;
        self.rt.spawn(async move {
            let res = AdblockShield::download_community_lists().await;
            let _ = tx.send(res);
            waker.wake();
        });
    }

    /// Keep the lists current in a long-running session: re-check once a day while shields are
    /// on. A failed check is retried after an hour.
    fn maybe_refresh_filters(&mut self, ui: &mut Ui) {
        const POLL: Duration = Duration::from_secs(3600);
        if self.incognito
            || !self.settings.adblock_enabled
            || matches!(self.filter_status, FilterStatus::Updating)
        {
            return;
        }
        if self.last_filter_check.elapsed() >= POLL {
            if AdblockShield::lists_stale() {
                self.start_filter_update();
                return;
            }
            self.last_filter_check = Instant::now();
        }
        ui.request_frame_after(POLL.saturating_sub(self.last_filter_check.elapsed()));
    }

    pub fn handle_shortcut(&mut self, s: Shortcut) {
        match s {
            Shortcut::NewTab => {
                self.open_tab(NEW_TAB_URL, self.tabs.len());
            }
            Shortcut::NewWindow => crate::platform::window::spawn_window(false, false, None),
            Shortcut::NewIncognitoWindow => {
                crate::platform::window::spawn_window(true, false, None);
            }
            Shortcut::NewTorWindow => {
                crate::platform::window::spawn_window(true, true, None);
            }
            Shortcut::CloseTab => self.close_tab_guarded(self.active),
            Shortcut::ReopenClosedTab => self.reopen_closed_tab(),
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
            Shortcut::Reload => {
                if let Some(t) = self.tab_mut(self.active)
                    && t.page() == Page::Web
                {
                    t.loading = true;
                    t.load.start();
                }
                self.webview.reload(self.active);
            }
            Shortcut::HardReload => {
                if let Some(t) = self.tab_mut(self.active) {
                    match t.page() {
                        Page::Web => {
                            t.loading = true;
                            t.load.start();
                            self.webview.hard_reload(self.active);
                        }
                        Page::NewTab | Page::Editor if self.start_theme.is_some() => {
                            self.webview.start_page_reload();
                        }
                        _ => {}
                    }
                }
            }
            Shortcut::CopyUrl => {
                let url = self
                    .tabs
                    .iter()
                    .find(|t| t.id == self.active)
                    .filter(|t| t.page() != Page::NewTab && !t.url.is_empty())
                    .map(|t| t.url.clone());
                if let Some(url) = url {
                    crate::platform::clipboard::set_text(self.waker.0, &url);
                    self.toast = Some(("Copied URL".into(), Instant::now()));
                }
            }
            Shortcut::Back => self.go_back(),
            Shortcut::Forward => self.go_forward(),
            Shortcut::ToggleFullscreen => self.set_fullscreen(!self.fullscreen),
            Shortcut::ToggleMute => self.toggle_mute_tab(self.active),
            Shortcut::ResetZoom => self.reset_zoom(),
            Shortcut::OpenSettings => self.open_settings(),
            Shortcut::ResetCustomization => {
                if !self.incognito {
                    self.reset_customization();
                }
            }
            Shortcut::OpenHistory => self.open_internal(HISTORY_URL),
            Shortcut::OpenDownloads => {
                self.download_done_at = None;
                self.open_internal(DOWNLOADS_URL);
            }
            Shortcut::OpenBookmarks => self.open_internal(BOOKMARKS_URL),
            Shortcut::ToggleBookmark => self.toggle_active_bookmark(),
            Shortcut::ToggleBookmarksBar => {
                self.settings.show_bookmarks_bar = !self.settings.show_bookmarks_bar;
                self.save_settings();
            }
        }
    }

    fn toggle_active_bookmark(&mut self) {
        let info = self
            .tabs
            .iter()
            .find(|t| t.id == self.active)
            .filter(|t| t.page() == Page::Web && !t.url.is_empty())
            .map(|t| (t.url.clone(), t.title.clone(), t.favicon_url.clone()));
        let Some((url, title, favicon_url)) = info else {
            return;
        };
        // Reload before modifying from incognito so we never clobber bookmarks added in a normal window.
        if self.incognito {
            self.bookmarks = Bookmarks::load();
        }
        let added = self
            .bookmarks
            .toggle(&url, &title, favicon_url, now_secs());
        self.save_bookmarks();
        self.invalidate_autocomplete();
        let msg = if added {
            "Bookmarked"
        } else {
            "Bookmark removed"
        };
        self.show_toast(msg);
    }

    pub(super) fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn show_tab_context_menu(&mut self, id: u64, pos: Pt) {
        let Some(idx) = self.index_of(id) else { return };
        let tab = &self.tabs[idx];
        let is_web = tab.page() == Page::Web;
        let url = tab.url.clone();
        let pinned = tab.pinned;
        let muted = tab.muted;
        let has_other_unpinned = self.tabs.iter().any(|t| t.id != id && !t.pinned);
        let has_right_unpinned = self.tabs[idx + 1..].iter().any(|t| !t.pinned);
        let can_reopen = !self.incognito && !self.closed.is_empty();

        let item = |label: &str, enabled: bool, action: AppAction| ContextMenuEntry::Item {
            label: label.to_string(),
            enabled,
            checked: false,
            action,
        };
        let entries = vec![
            item("Reload", is_web, AppAction::ReloadTab(id)),
            item("Duplicate", true, AppAction::DuplicateTabById(id)),
            item(
                "Open in Incognito window",
                is_web,
                AppAction::OpenInIncognito(url.clone()),
            ),
            item("Open in Tor window", is_web, AppAction::OpenInTor(url)),
            item(
                if pinned { "Unpin tab" } else { "Pin tab" },
                true,
                AppAction::TogglePinTab(id),
            ),
            item(
                if muted { "Unmute tab" } else { "Mute tab" },
                is_web,
                AppAction::ToggleMuteTab(id),
            ),
            ContextMenuEntry::Separator,
            item("Close tab", true, AppAction::CloseTabForce(id)),
            item(
                "Close other tabs",
                has_other_unpinned,
                AppAction::CloseOtherTabs(id),
            ),
            item(
                "Close tabs to the right",
                has_right_unpinned,
                AppAction::CloseTabsToRight(id),
            ),
            ContextMenuEntry::Separator,
            item("Reopen closed tab", can_reopen, AppAction::ReopenClosedTab),
        ];
        self.win_cmds.push(WinCmd::PopupMenu { pos, entries });
    }

    fn show_bookmark_folder_menu(&mut self, folder: String, pos: Pt) {
        let items: Vec<(String, String)> = self
            .bookmarks
            .folder_items(&folder)
            .map(|b| (b.title.clone(), b.url.clone()))
            .collect();
        let mut entries = Vec::new();
        if items.is_empty() {
            entries.push(ContextMenuEntry::Item {
                label: "(Empty folder)".into(),
                enabled: false,
                checked: false,
                action: AppAction::OpenBookmarks,
            });
            entries.push(ContextMenuEntry::Separator);
            entries.push(ContextMenuEntry::Item {
                label: "Manage bookmarks".into(),
                enabled: true,
                checked: false,
                action: AppAction::OpenBookmarks,
            });
        } else {
            for (title, url) in items {
                entries.push(ContextMenuEntry::Item {
                    label: title,
                    enabled: true,
                    checked: false,
                    action: AppAction::Open(url),
                });
            }
            entries.push(ContextMenuEntry::Separator);
            entries.push(ContextMenuEntry::Item {
                label: "Open all in tabs".into(),
                enabled: true,
                checked: false,
                action: AppAction::OpenAllInFolder(folder),
            });
        }
        self.win_cmds.push(WinCmd::PopupMenu { pos, entries });
    }

    fn show_bookmark_overflow_menu(&mut self, skip_folders: usize, skip_items: usize, pos: Pt) {
        let mut entries = Vec::new();
        for folder in self.bookmarks.folders.iter().skip(skip_folders) {
            let count = self.bookmarks.folder_items(folder).count();
            entries.push(ContextMenuEntry::Item {
                label: format!("{folder} ({count})"),
                enabled: true,
                checked: false,
                action: AppAction::OpenBookmarkFolderMenu {
                    folder: folder.clone(),
                    pos,
                },
            });
        }
        let root_rem: Vec<_> = self.bookmarks.root_items().skip(skip_items).collect();
        if !entries.is_empty() && !root_rem.is_empty() {
            entries.push(ContextMenuEntry::Separator);
        }
        for bm in root_rem {
            entries.push(ContextMenuEntry::Item {
                label: bm.title.clone(),
                enabled: true,
                checked: false,
                action: AppAction::Open(bm.url.clone()),
            });
        }
        if !entries.is_empty() {
            self.win_cmds.push(WinCmd::PopupMenu { pos, entries });
        }
    }

    fn show_bookmark_context_menu(&mut self, id: u64, pos: Pt) {
        let Some(bm) = self.bookmarks.get(id).cloned() else {
            return;
        };
        let mut entries = vec![
            ContextMenuEntry::Item {
                label: "Open in new tab".into(),
                enabled: true,
                checked: false,
                action: AppAction::OpenNewTab(bm.url.clone()),
            },
            ContextMenuEntry::Item {
                label: "Open in Incognito window".into(),
                enabled: true,
                checked: false,
                action: AppAction::OpenInIncognito(bm.url.clone()),
            },
            ContextMenuEntry::Item {
                label: "Open in Tor window".into(),
                enabled: true,
                checked: false,
                action: AppAction::OpenInTor(bm.url.clone()),
            },
            ContextMenuEntry::Item {
                label: "Copy URL".into(),
                enabled: true,
                checked: false,
                action: AppAction::CopyBookmarkUrl(id),
            },
            ContextMenuEntry::Item {
                label: "Rename".into(),
                enabled: true,
                checked: false,
                action: AppAction::BeginRenameBookmark(id),
            },
        ];
        if !self.bookmarks.folders.is_empty() || bm.folder.is_some() {
            entries.push(ContextMenuEntry::Separator);
            entries.push(ContextMenuEntry::Item {
                label: "Bookmarks bar".into(),
                enabled: true,
                checked: bm.folder.is_none(),
                action: AppAction::MoveBookmarkToFolder { id, folder: None },
            });
            for folder in &self.bookmarks.folders {
                let checked = bm
                    .folder
                    .as_deref()
                    .is_some_and(|f| f.eq_ignore_ascii_case(folder));
                entries.push(ContextMenuEntry::Item {
                    label: format!("Folder: {folder}"),
                    enabled: true,
                    checked,
                    action: AppAction::MoveBookmarkToFolder {
                        id,
                        folder: Some(folder.clone()),
                    },
                });
            }
        }
        entries.push(ContextMenuEntry::Separator);
        entries.push(ContextMenuEntry::Item {
            label: "Remove bookmark".into(),
            enabled: true,
            checked: false,
            action: AppAction::RemoveBookmark(id),
        });
        entries.push(ContextMenuEntry::Separator);
        entries.push(ContextMenuEntry::Item {
            label: "Manage bookmarks".into(),
            enabled: true,
            checked: false,
            action: AppAction::OpenBookmarks,
        });
        self.win_cmds.push(WinCmd::PopupMenu { pos, entries });
    }

    fn show_bookmarks_bar_context_menu(&mut self, pos: Pt) {
        let is_web = self
            .tabs
            .iter()
            .find(|t| t.id == self.active)
            .is_some_and(|t| t.page() == Page::Web);
        let entries = vec![
            ContextMenuEntry::Item {
                label: "Bookmark this tab".into(),
                enabled: is_web,
                checked: false,
                action: AppAction::ToggleBookmark,
            },
            ContextMenuEntry::Item {
                label: "Manage bookmarks".into(),
                enabled: true,
                checked: false,
                action: AppAction::OpenBookmarks,
            },
            ContextMenuEntry::Separator,
            ContextMenuEntry::Item {
                label: "Hide bookmarks bar".into(),
                enabled: true,
                checked: false,
                action: AppAction::SetShowBookmarksBar(false),
            },
        ];
        self.win_cmds.push(WinCmd::PopupMenu { pos, entries });
    }

    fn show_incognito_menu(&mut self, pos: Pt) {
        let item = |label: &str, enabled: bool, action: AppAction| ContextMenuEntry::Item {
            label: label.to_string(),
            enabled,
            checked: false,
            action,
        };
        let mut entries = Vec::new();
        if self.tor_mode {
            let can_cycle = self.tor.as_ref().is_some_and(TorSession::can_new_circuit);
            entries.push(item("New Tor circuit", can_cycle, AppAction::NewTorCircuit));
            entries.push(ContextMenuEntry::Separator);
            entries.push(item(
                "New Incognito with Tor",
                true,
                AppAction::NewTorWindow,
            ));
            entries.push(item(
                "New Incognito window",
                true,
                AppAction::NewIncognitoWindow,
            ));
        } else {
            entries.push(item(
                "New Incognito window",
                true,
                AppAction::NewIncognitoWindow,
            ));
            entries.push(item(
                "New Incognito with Tor",
                true,
                AppAction::NewTorWindow,
            ));
        }
        entries.push(item("New normal window", true, AppAction::NewWindow));
        entries.push(item(
            "Incognito details",
            true,
            AppAction::Open(INCOGNITO_URL.to_string()),
        ));
        entries.push(ContextMenuEntry::Separator);
        entries.push(item(
            if self.tor_mode {
                "Close Tor window"
            } else {
                "Close Incognito window"
            },
            true,
            AppAction::CloseWindow,
        ));
        self.win_cmds.push(WinCmd::PopupMenu { pos, entries });
    }

    fn show_incognito_launcher_menu(&mut self, pos: Pt) {
        let item = |label: &str, action: AppAction| ContextMenuEntry::Item {
            label: label.to_string(),
            enabled: true,
            checked: false,
            action,
        };
        let entries = vec![
            item("New Incognito window (Ctrl+Shift+N)", AppAction::NewIncognitoWindow),
            item("New Incognito with Tor (Alt+Shift+N)", AppAction::NewTorWindow),
            ContextMenuEntry::Separator,
            item(
                "Incognito privacy settings",
                AppAction::Open(crate::model::tab::PRIVACY_URL.to_string()),
            ),
        ];
        self.win_cmds.push(WinCmd::PopupMenu { pos, entries });
    }

    fn toggle_mute_tab(&mut self, id: u64) {
        let Some(tab) = self.tab_mut(id) else { return };
        if tab.page() != Page::Web {
            return;
        }
        let muted = !tab.muted;
        tab.muted = muted;
        self.webview.set_muted(id, muted);
    }

    fn reset_zoom(&mut self) {
        let Some(tab) = self.tab_mut(self.active) else {
            return;
        };
        if tab.page() != Page::Web {
            return;
        }
        tab.zoom = 1.0;
        self.webview.set_zoom(self.active, 1.0);
    }
    /// Activates the chosen theme in the chrome and tells pages which colour scheme to prefer.
    fn apply_theme(&mut self) {
        crate::ui::theme::set(self.settings.theme);
        WebViewHost::set_blank_canvas(page_rgb());
        self.webview
            .set_appearance(crate::ui::theme::is_dark(), self.settings.force_dark_pages);
    }

    pub fn handle_action(&mut self, action: AppAction) {
        match action {
            AppAction::NewTab => self.handle_shortcut(Shortcut::NewTab),
            AppAction::NewWindow => crate::platform::window::spawn_window(false, false, None),
            AppAction::NewIncognitoWindow => crate::platform::window::spawn_window(true, false, None),
            AppAction::NewTorWindow => crate::platform::window::spawn_window(true, true, None),
            AppAction::OpenInIncognito(url) => {
                crate::platform::window::spawn_window(true, false, Some(&url));
            }
            AppAction::OpenInTor(url) => {
                crate::platform::window::spawn_window(true, true, Some(&url));
            }
            AppAction::IncognitoMenu { pos } => self.show_incognito_menu(pos),
            AppAction::IncognitoLauncherMenu { pos } => self.show_incognito_launcher_menu(pos),
            AppAction::NewTorCircuit => {
                if let Some(tor) = &mut self.tor {
                    match tor.new_circuit() {
                        Ok(()) => {
                            self.show_toast("Switched to a new Tor circuit");
                            if self
                                .tabs
                                .iter()
                                .any(|t| t.id == self.active && t.page() == Page::Web)
                            {
                                self.webview.reload(self.active);
                            }
                        }
                        Err(msg) => self.show_toast(msg),
                    }
                }
            }
            AppAction::RetryTor => {
                if self.tor_mode {
                    if let Some(old) = &mut self.tor {
                        old.stop();
                    }
                    let work_dir = self
                        .webview
                        .ephemeral_udd()
                        .cloned()
                        .unwrap_or_else(std::env::temp_dir);
                    self.tor = Some(TorSession::start(self.rt.clone(), self.waker, work_dir));
                }
            }
            AppAction::RemoveTorBundle => {
                if !self.incognito {
                    match crate::engine::tor::remove_bundle() {
                        Ok(()) => self.show_toast("Tor bundle removed"),
                        Err(e) => self.show_toast(e),
                    }
                }
            }
            AppAction::UpdateTorBundle => {
                if !self.incognito && !self.tor_updating && crate::engine::tor::update_available() {
                    self.tor_updating = true;
                    self.show_toast("Updating Tor…");
                    let (tx, waker) = (self.tor_update_tx.clone(), self.waker);
                    self.rt.spawn(async move {
                        let res = crate::engine::tor::update_bundle(waker).await;
                        let _ = tx.send(res);
                        waker.wake();
                    });
                }
            }
            AppAction::CheckForUpdates => self.check_for_updates(),
            AppAction::InstallUpdate => self.install_update(),
            AppAction::OpenReleasePage => self.open_release_page(),
            AppAction::SetIncognitoDoh(p) => {
                self.settings.incognito.doh_provider = p;
                self.save_settings();
            }
            AppAction::SetIncognitoDohStrict(on) => {
                self.settings.incognito.doh_strict = on;
                self.save_settings();
            }
            AppAction::SetIncognitoHttpsFirst(on) => {
                self.settings.incognito.https_first = on;
                self.save_settings();
            }
            AppAction::SetIncognitoStrictTracking(on) => {
                self.settings.incognito.strict_tracking = on;
                self.save_settings();
            }
            AppAction::SetIncognitoWebRtcBlock(on) => {
                self.settings.incognito.webrtc_block = on;
                self.save_settings();
            }
            AppAction::SetIncognitoGpcReferer(on) => {
                self.settings.incognito.gpc_and_referer = on;
                self.save_settings();
            }
            AppAction::SetIncognitoAntiFingerprint(on) => {
                self.settings.incognito.anti_fingerprint = on;
                self.save_settings();
            }
            AppAction::SetIncognitoProxyPrompt => {
                if !self.incognito {
                    self.adding_shortcut = false;
                    self.editing_proxy = true;
                    self.omni.begin = Some(
                        self.settings
                            .incognito
                            .proxy_url
                            .clone()
                            .unwrap_or_else(|| "socks5://127.0.0.1:1080".into()),
                    );
                }
            }
            AppAction::ClearIncognitoProxy => {
                if !self.incognito {
                    self.settings.incognito.proxy_url = None;
                    self.save_settings();
                    self.show_toast("Incognito proxy cleared");
                }
            }
            AppAction::CloseTab(id) => self.close_tab(id),
            AppAction::CloseTabForce(id) => self.close_tab(id),
            AppAction::CloseOtherTabs(id) => self.close_other_tabs(id),
            AppAction::CloseTabsToRight(id) => self.close_tabs_to_right(id),
            AppAction::ReopenClosedTab => self.reopen_closed_tab(),
            AppAction::SelectTab(id) => self.select(id),
            AppAction::TogglePinTab(id) => self.toggle_pin_tab(id),
            AppAction::ToggleMuteTab(id) => self.toggle_mute_tab(id),
            AppAction::DuplicateTabById(id) => self.duplicate_tab(id),
            AppAction::ReloadTab(id) => self.reload_tab(id),
            AppAction::TabContextMenu { id, pos } => self.show_tab_context_menu(id, pos),
            AppAction::MoveTab { id, to } => self.move_tab(id, to),
            AppAction::Submit(text) => {
                if std::mem::take(&mut self.editing_proxy) {
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        self.settings.incognito.proxy_url = None;
                        self.save_settings();
                        self.show_toast("Incognito proxy cleared");
                    } else {
                        match parse_incognito_proxy(trimmed) {
                            Ok(parsed) => {
                                self.settings.incognito.proxy_url = Some(trimmed.to_string());
                                self.save_settings();
                                self.show_toast(format!("Proxy set: {}", parsed.display()));
                            }
                            Err(msg) => self.show_toast(msg),
                        }
                    }
                } else if std::mem::take(&mut self.adding_shortcut) {
                    if self.settings.add_shortcut(&text) {
                        self.save_settings();
                        self.top_sites = None;
                    }
                } else if let Some(url) = omnibox::resolve_input(&text, self.settings.search_engine) {
                    if self.tor_mode
                        && !matches!(
                            self.tor.as_ref().map(|t| &t.state),
                            Some(TorState::Ready { .. })
                        )
                    {
                        self.pending_tor_url = Some(url);
                        self.show_toast("Waiting for Tor to connect...");
                    } else {
                        self.navigate_active(url);
                    }
                }
            }
            AppAction::Open(url) => self.navigate_active(url),
            AppAction::Back => self.go_back(),
            AppAction::Forward => self.go_forward(),
            AppAction::BackInNewTab => self.back_in_new_tab(),
            AppAction::ForwardInNewTab => self.forward_in_new_tab(),
            AppAction::DuplicateTab => self.duplicate_active_tab(),
            AppAction::Reload => {
                if let Some(t) = self.tab_mut(self.active)
                    && t.page() == Page::Web
                {
                    t.loading = true;
                    t.load.start();
                }
                self.webview.reload(self.active);
            }
            AppAction::Stop => {
                if let Some(t) = self.tab_mut(self.active) {
                    t.loading = false;
                    t.load.stop();
                }
                self.webview.stop(self.active);
            }
            AppAction::ResetZoom => self.reset_zoom(),
            AppAction::OpenSettings => self.open_settings(),
            AppAction::OpenHistory => self.open_internal(HISTORY_URL),
            AppAction::OpenDownloads => {
                self.download_done_at = None;
                self.open_internal(DOWNLOADS_URL);
            }
            AppAction::OpenBookmarks => self.open_internal(BOOKMARKS_URL),
            AppAction::ToggleBookmark => self.toggle_active_bookmark(),
            AppAction::SetShowBookmarksBar(on) => {
                self.settings.show_bookmarks_bar = on;
                self.save_settings();
            }
            AppAction::RemoveBookmark(id) => {
                if self.bookmarks.remove(id) {
                    self.save_bookmarks();
                }
            }
            AppAction::BeginRenameBookmark(id) => {
                if let Some(title) = self.bookmarks.get(id).map(|b| b.title.clone()) {
                    self.bookmarks_ui.begin_rename(id, title);
                    self.open_internal(BOOKMARKS_URL);
                }
            }
            AppAction::RenameBookmark { id, title } => {
                if self.bookmarks.rename(id, &title) {
                    self.save_bookmarks();
                    self.invalidate_autocomplete();
                    self.show_toast("Bookmark renamed");
                }
            }
            AppAction::CopyBookmarkUrl(id) => {
                if let Some(url) = self.bookmarks.get(id).map(|b| b.url.clone()) {
                    crate::platform::clipboard::set_text(self.waker.0, &url);
                    self.bookmarks_ui.mark_copied(id);
                    self.toast = Some(("Copied URL".into(), Instant::now()));
                }
            }
            AppAction::AddBookmarkFolder(name) => {
                if self.bookmarks.add_folder(&name) {
                    self.save_bookmarks();
                }
            }
            AppAction::RemoveBookmarkFolder(name) => {
                if self.bookmarks.remove_folder(&name) {
                    self.save_bookmarks();
                }
            }
            AppAction::MoveBookmarkToFolder { id, folder } => {
                if self.bookmarks.set_folder(id, folder) {
                    self.save_bookmarks();
                }
            }
            AppAction::OpenBookmarkFolderMenu { folder, pos } => {
                self.show_bookmark_folder_menu(folder, pos);
            }
            AppAction::OpenBookmarkOverflowMenu {
                skip_folders,
                skip_items,
                pos,
            } => {
                self.show_bookmark_overflow_menu(skip_folders, skip_items, pos);
            }
            AppAction::BookmarkContextMenu { id, pos } => {
                self.show_bookmark_context_menu(id, pos);
            }
            AppAction::BookmarksBarContextMenu { pos } => {
                self.show_bookmarks_bar_context_menu(pos);
            }
            AppAction::OpenAllInFolder(folder) => {
                let urls: Vec<String> = self
                    .bookmarks
                    .folder_items(&folder)
                    .map(|b| b.url.clone())
                    .collect();
                for url in urls {
                    let at = self.tabs.len();
                    self.open_tab(&url, at);
                }
            }
            AppAction::OpenNewTab(url) => {
                let at = self.active_index() + 1;
                self.open_tab(&url, at);
            }
            AppAction::RemoveHistory { url, time } => {
                if self.history.remove(&url, time) {
                    self.history_rev += 1;
                    self.history_dirty = true;
                }
            }
            AppAction::ClearHistory => {
                if !self.incognito {
                    self.history.clear();
                    self.history_rev += 1;
                    self.history_dirty = true;
                }
            }
            AppAction::ClearBrowsingData { cookies, cache, since } => {
                if self.incognito {
                    self.history_ui.clear_data_finished(false);
                } else if let Err(msg) = self.webview.clear_browsing_data(cookies, cache, since) {
                    self.history_ui.clear_data_finished(false);
                    self.show_toast(msg);
                }
            }
            AppAction::ClearBlockLog => self.blocklog.clear(),
            AppAction::FocusPage => {
                self.adding_shortcut = false;
                self.editing_proxy = false;
                if self.tabs[self.active_index()].page() == Page::Web {
                    self.webview.focus(self.active);
                }
            }
            AppAction::BeginEdit => self.begin_edit(),
            AppAction::Minimize => self.win_cmds.push(WinCmd::Minimize),
            AppAction::ToggleMaximize => self.win_cmds.push(WinCmd::ToggleMaximize),
            AppAction::CloseWindow => self.win_cmds.push(WinCmd::Close),
            AppAction::OpenCustomize if !self.incognito => self.open_customize(),
            AppAction::SetStartPage(id) if !self.incognito => self.set_start_page(id),
            AppAction::NewTheme if !self.incognito => self.new_theme(),
            AppAction::ResetTheme if !self.incognito => self.reset_theme(),
            AppAction::UndoTheme if !self.incognito => self.undo_theme(),
            AppAction::ReloadStartPage if !self.incognito => self.reload_start_page(),
            AppAction::OpenThemeFolder if !self.incognito => self.open_theme_folder(),
            AppAction::OpenEffectsFolder if !self.incognito => {
                self.open_folder(crate::model::themes::effects_dir());
            }
            AppAction::OpenLogsFolder if !self.incognito => {
                self.open_folder(crate::model::storage::logs_dir());
            }
            AppAction::ResetCustomization if !self.incognito => self.reset_customization(),
            AppAction::DeleteTheme(id) if !self.incognito => self.delete_theme(&id),
            AppAction::CopyAgentPrompt if !self.incognito => self.copy_agent_prompt(),
            AppAction::ChooseWallpaper if !self.incognito => self.choose_wallpaper(),
            AppAction::RemoveWallpaper if !self.incognito => self.remove_wallpaper(),
            AppAction::MatchTopBar if !self.incognito => self.match_top_bar(),
            AppAction::OpenEditor if !self.incognito => {
                self.open_internal(crate::model::tab::EDITOR_URL);
            }
            AppAction::OpenCustomize
            | AppAction::SetStartPage(_)
            | AppAction::NewTheme
            | AppAction::ResetTheme
            | AppAction::UndoTheme
            | AppAction::ReloadStartPage
            | AppAction::OpenThemeFolder
            | AppAction::OpenEffectsFolder
            | AppAction::OpenLogsFolder
            | AppAction::ResetCustomization
            | AppAction::DeleteTheme(_)
            | AppAction::CopyAgentPrompt
            | AppAction::ChooseWallpaper
            | AppAction::RemoveWallpaper
            | AppAction::MatchTopBar
            | AppAction::OpenEditor => {}
            AppAction::ToggleAdblock => {
                let on = !self.shield.is_enabled();
                self.shield.set_enabled(on);
                self.webview.set_adblock_filters(on);
                self.settings.adblock_enabled = on;
                self.save_settings();
                // Reload so the change applies to the current page.
                if self
                    .tabs
                    .iter()
                    .any(|t| t.id == self.active && t.page() == Page::Web)
                {
                    self.webview.reload(self.active);
                }
            }
            AppAction::UpdateFilterLists => self.start_filter_update(),
            AppAction::AllowBlocked => {
                if let Some(n) = self.notice.take() {
                    if !n.popup && self.index_of(n.tab).is_some() {
                        // The browser's own navigation is never guarded.
                        self.webview.navigate(n.tab, &n.url);
                    } else {
                        let at = self.active_index() + 1;
                        self.open_tab(&n.url, at);
                    }
                }
            }
            AppAction::ToggleSiteTrust => self.toggle_site_trust(),
            AppAction::SiteMenu { pos } => self.show_site_menu(pos),
            AppAction::AnswerPermission(allow) => self.answer_permission(allow),
            AppAction::SetSitePermission { kind, allow } => self.set_site_permission(kind, allow),
            AppAction::ResetSitePermissions => self.reset_site_permissions(),
            AppAction::SetSearchEngine(e) => {
                self.settings.search_engine = e;
                self.save_settings();
                crate::engine::webview::set_search_template(e.template());
            }
            AppAction::SetTheme(id) => {
                self.settings.theme = id;
                // A Start Page theme's top-bar colours would hide the pick: the user just chose
                // this one, so hand the bar back to it.
                let reclaim = self.settings.start_page_chrome && theme::has_overrides();
                if reclaim {
                    self.settings.start_page_chrome = false;
                }
                self.save_settings();
                self.apply_theme();
                if reclaim {
                    self.refresh_start();
                }
            }
            AppAction::SetStartPageChrome(on) => {
                self.settings.start_page_chrome = on;
                self.save_settings();
                self.refresh_start();
            }
            AppAction::SystemThemeChanged => {
                if self.settings.theme == crate::model::settings::ThemeId::System {
                    self.apply_theme();
                }
            }
            AppAction::SetForceDarkPages(on) => {
                self.settings.force_dark_pages = on;
                self.save_settings();
                self.apply_theme();
                // Reload so the current page picks the change up.
                if self
                    .tabs
                    .iter()
                    .any(|t| t.id == self.active && t.page() == Page::Web)
                {
                    self.webview.reload(self.active);
                }
            }
            AppAction::SetRestoreSession(on) => {
                self.settings.restore_session = on;
                self.save_settings();
            }
            AppAction::SetTelemetry(on) => {
                if self.incognito {
                    return;
                }
                self.settings.telemetry = on;
                self.save_settings();
                crate::engine::telemetry::set_enabled(on);
                self.webview.set_telemetry(on);
            }
            AppAction::SetPerfLog(on) => {
                if self.incognito {
                    return;
                }
                self.settings.perf_log = on;
                self.save_settings();
                crate::perf::set_enabled(on);
            }
            AppAction::SetShowRecentSites(on) => {
                self.settings.show_recent_sites = on;
                self.save_settings();
                self.top_sites = None;
            }
            AppAction::AddShortcutPrompt => {
                self.adding_shortcut = true;
                self.omni.begin = Some(String::new());
            }
            AppAction::RemoveShortcut(url) => {
                self.settings.shortcuts.retain(|s| s.url != url);
                self.save_settings();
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
            AppAction::OpenDownload(id) => {
                if let Some(e) = self.downloads.get(id) {
                    crate::platform::filedialog::open_file(&e.path);
                }
            }
            AppAction::ShowDownloadInFolder(id) => {
                if let Some(e) = self.downloads.get(id) {
                    crate::platform::filedialog::show_in_folder(&e.path);
                }
            }
            AppAction::PauseDownload(id) => self.webview.pause_download(id),
            AppAction::ResumeDownload(id) => self.webview.resume_download(id),
            AppAction::CancelDownload(id) => self.webview.cancel_download(id),
            AppAction::RetryDownload(id) => {
                if let Some(url) = self.downloads.get(id).map(|e| e.url.clone())
                    && (url.starts_with("http://") || url.starts_with("https://"))
                {
                    let at = self.active_index() + 1;
                    self.open_tab(&url, at);
                }
            }
            AppAction::CopyDownloadUrl(id) => {
                if let Some(url) = self.downloads.get(id).map(|e| e.url.clone()) {
                    crate::platform::clipboard::set_text(self.waker.0, &url);
                    self.downloads_ui.mark_copied(id);
                }
            }
            AppAction::RemoveDownload(id) => {
                if self.downloads.get(id).is_some_and(|e| e.state.is_live()) {
                    self.webview.cancel_download(id);
                }
                if self.downloads.remove(id) {
                    self.downloads_rev += 1;
                    self.downloads_dirty = true;
                }
            }
            AppAction::ClearFinishedDownloads => {
                if self.downloads.clear_finished() {
                    self.downloads_rev += 1;
                    self.downloads_dirty = true;
                }
            }
            AppAction::ChooseDownloadFolder => {
                if let Some(dir) =
                    crate::platform::filedialog::pick_folder(self.waker.0, "Choose download folder")
                {
                    let s = dir.to_string_lossy().into_owned();
                    self.settings.download_dir = Some(s.clone());
                    self.save_settings();
                    self.webview.set_download_dir(Some(s));
                }
            }
            AppAction::ResetDownloadFolder => {
                self.settings.download_dir = None;
                self.save_settings();
                self.webview.set_download_dir(None);
            }
            AppAction::OpenDownloadFolder => {
                let dir = self
                    .settings
                    .download_dir
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(default_downloads_dir);
                crate::platform::filedialog::open_folder(&dir);
            }
            AppAction::SetParallelDownloads(on) => {
                self.settings.parallel_downloads = on;
                self.save_settings();
            }
            AppAction::SetSavePasswords(on) => {
                if self.incognito {
                    return;
                }
                self.settings.save_passwords = on;
                self.save_settings();
                self.webview.set_autofill(on, self.settings.autofill_forms);
            }
            AppAction::SetAutofillForms(on) => {
                if self.incognito {
                    return;
                }
                self.settings.autofill_forms = on;
                self.save_settings();
                self.webview.set_autofill(self.settings.save_passwords, on);
            }
            AppAction::SetCasting(on) => {
                self.settings.casting = on;
                self.save_settings();
            }
            AppAction::SetPreloadPages(on) => {
                self.settings.preload_pages = on;
                self.save_settings();
            }
            AppAction::SetGpuRasterization(on) => {
                self.settings.gpu_rasterization = on;
                self.save_settings();
            }
            AppAction::SetAcSearchSuggestions(on) => {
                self.settings.autocomplete.search_suggestions = on;
                if !on {
                    self.suggest.clear();
                }
                self.save_settings();
            }
            AppAction::SetAcInlineAutofill(on) => {
                self.settings.autocomplete.inline_autofill = on;
                self.save_settings();
            }
            AppAction::SetAcHistory(on) => {
                self.settings.autocomplete.history = on;
                self.save_settings();
            }
            AppAction::SetAcBookmarks(on) => {
                self.settings.autocomplete.bookmarks = on;
                self.save_settings();
            }
            AppAction::SetAcOpenTabs(on) => {
                self.settings.autocomplete.open_tabs = on;
                self.save_settings();
            }
            AppAction::SetAcQuickTools(on) => {
                self.settings.autocomplete.quick_tools = on;
                self.save_settings();
            }
        }
    }
    // ----------------------------------------------------------- session

    /// Finish background work that must run on the UI thread but outside request callbacks.
    pub fn apply_background_work(&mut self) {
        self.shield.apply_pending();
        self.apply_media_results();
        self.poll_autocomplete_remote();
    }
    fn snapshot_session(&mut self) {
        self.session.tabs = self
            .tabs
            .iter()
            .map(|t| SavedTab {
                url: t.url.clone(),
                title: t.title.clone(),
                favicon_url: t.favicon_url.clone(),
                pinned: t.pinned,
                media_time: t.media_time,
            })
            .collect();
        self.session.active = self.active_index();
        self.session_dirty = false;
        self.last_session_save = Instant::now();
    }

    /// Whether this window may write `session.json`. A second window becomes the owner once the
    /// one that owned it has closed, folding in the top sites that window saved.
    fn claim_session(&mut self) -> bool {
        if self.incognito {
            return false;
        }
        if !self.owns_session && crate::platform::session_owner::try_claim() {
            self.owns_session = true;
            self.session.adopt_sites(Session::load());
            self.top_sites = None;
        }
        self.owns_session
    }

    /// Write the session on a blocking worker so disk/antivirus latency never stalls painting.
    fn save_session_in_background(&mut self) {
        if !self.claim_session() {
            self.session_dirty = false;
            return;
        }
        // Stamped now, on the UI thread: if workers finish out of order (or the shutdown save
        // overtakes this one), an older snapshot never overwrites a newer one.
        let generation = Session::next_generation();
        self.snapshot_session();
        let session = self.session.clone();
        self.rt.spawn_blocking(move || session.save_generation(generation));
    }

    /// Full graceful shutdown called on `WM_CLOSE`: saves normal session, shuts down WebView2,
    /// stops any window-scoped Tor daemon, and deletes the ephemeral incognito temp folder.
    pub fn shutdown(&mut self) {
        self.save_session();
        self.webview.shutdown_controllers();
        if let Some(tor) = &mut self.tor {
            tor.stop();
        }
        self.webview.delete_ephemeral_udd();
    }

    /// Synchronous save, for shutdown, Windows log-off/restart and sleep.
    pub fn save_session(&mut self) {
        // Bookmarks are the one thing an Incognito window may save. The synchronous write here
        // supersedes any background save still pending.
        if std::mem::take(&mut self.bookmarks_dirty) {
            self.bookmarks.save();
        }
        if self.incognito {
            return;
        }
        if std::mem::take(&mut self.settings_dirty) {
            self.settings.save();
        }
        if self.claim_session() {
            self.snapshot_session();
            self.session.save();
        }
        if std::mem::take(&mut self.history_dirty) {
            self.history.save();
        }
        if std::mem::take(&mut self.downloads_dirty) {
            self.downloads.save();
        }
    }

    /// Persist the settings without blocking the UI thread on disk I/O.
    pub(super) fn save_settings(&mut self) {
        if self.incognito {
            return;
        }
        self.settings_dirty = true;
        self.settings.save_in_background(&self.rt);
    }

    /// Persist the bookmarks without blocking the UI thread on disk I/O.
    pub(super) fn save_bookmarks(&mut self) {
        self.bookmarks_dirty = true;
        self.bookmarks.save_in_background(&self.rt);
    }

    fn save_history_in_background(&mut self) {
        if self.incognito {
            self.history_dirty = false;
            return;
        }
        self.history_dirty = false;
        self.last_history_save = Instant::now();
        self.history.save_in_background(&self.rt);
    }

    fn save_downloads_in_background(&mut self) {
        if self.incognito {
            self.downloads_dirty = false;
            return;
        }
        self.downloads_dirty = false;
        self.last_downloads_save = Instant::now();
        self.downloads.save_in_background(&self.rt);
    }
    // -------------------------------------------------------------- frame

    /// Apply the layout `frame` computed to the native web views. Call after the frame has
    /// been presented: showing the incoming view and hiding the outgoing one then happens on top
    /// of an already-repainted window instead of exposing stale pixels for a frame.
    pub fn sync_webviews(&mut self, ui: &mut Ui) {
        let Some(PendingSync { web_rect, start_rect, active_id, page }) = self.pending_sync.take()
        else {
            return;
        };
        let _p = crate::perf::scope("webview-sync", 0);
        let now = Instant::now();
        let bg = theme::page();
        let bg = [bg.r, bg.g, bg.b].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
        let web_phys = web_rect
            .filter(|_| !self.minimized)
            .map(|r| to_physical_rect(r, ui.g.scale));
        let start_phys = start_rect
            .filter(|_| !self.minimized)
            .map(|r| to_physical_rect(r, ui.g.scale));
        let key = SyncKey {
            web: web_phys,
            start: start_phys,
            active_id,
            page,
            minimized: self.minimized,
            bg,
        };
        let same_theme = self.last_sync_theme.as_deref() == self.start_theme.as_deref();
        let unchanged = same_theme && self.last_sync == Some(key);
        // A steady animation frame (a spinner, a hover fade) has nothing to tell the web views.
        // The Start Page is only skipped once it has settled (created, loaded, shown).
        let steady = unchanged
            && ui.animating
            && !self.start_dirty
            && self.webview.start_page_settled(start_phys.is_some());
        if !unchanged {
            self.last_sync = Some(key);
            self.last_sync_theme = self.start_theme.clone();
            // The set of shown / hidden views changed: re-check upkeep soon.
            self.next_maintain_at = now;
        }
        if !steady {
            match web_phys {
                Some(r) => {
                    self.webview.set_bounds(active_id, r);
                    self.webview.show_only(Some(active_id));
                }
                None => self.webview.show_only(None),
            }
            if self.start_dirty {
                self.start_dirty = false;
                let json = self.start_init_json();
                self.webview.start_page_set_init(json);
            }
            let had_start = self.webview.start_page_live();
            let view = self.start_theme.as_deref().map(|id| {
                if page == Page::Editor { StartView::Editor(id) } else { StartView::Theme(id) }
            });
            self.webview.start_page_sync(view, start_phys, bg);
            self.watch_theme_files(ui, page, had_start);
            if start_phys.is_some() && !had_start {
                // The web view is created asynchronously; check again shortly.
                ui.request_frame_after(Duration::from_millis(50));
            }
        }

        // Upkeep (demote / suspend / discard hidden tabs) is not per-frame work: it runs when
        // due, and never inside an animation frame.
        if now >= self.next_maintain_at {
            if ui.animating {
                self.next_maintain_at = now + MAINTAIN_BUSY_DELAY;
            } else {
                let start_next = self.webview.start_page_maintain();
                let (discarded, next) = self.webview.maintain(self.active);
                let next = match (next, start_next) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                for id in discarded {
                    if let Some(t) = self.tab_mut(id) {
                        t.loading = false;
                        t.load.reset();
                        // Zoom and mute are kept: the web view re-applies them when the tab reloads.
                        t.playing_audio = false;
                    }
                }
                self.next_maintain_at = now
                    + next.map_or(Duration::from_secs(60), |d| d.max(Duration::from_millis(100)));
            }
        }
        ui.request_frame_after(self.next_maintain_at.saturating_duration_since(Instant::now()));
    }
    /// Poll events, lay out and paint the whole window, and sync the native web view.
    /// Returns the actions to run once painting is finished.
    pub fn frame(&mut self, ui: &mut Ui) {
        {
            let _p = crate::perf::scope("apply_background_work", 0);
            self.apply_background_work();
        }
        {
            let _p = crate::perf::scope("favicons.poll", 0);
            for url in self.favicons.poll() {
                ui.g.forget_image(&url);
            }
            for key in self.file_icons.poll() {
                ui.g.forget_image(&key);
            }
        }
        {
            let _p = crate::perf::scope("poll_events", 0);
            self.poll_events();
        }
        if self.webview.has_live_downloads()
            || self.downloads.entries.iter().any(|e| e.state.is_live())
        {
            ui.request_frame_after(Duration::from_millis(250));
        } else if let Some(wait) = self.webview.next_pending_download_reap() {
            ui.request_frame_after(wait.max(Duration::from_millis(50)));
        }

        // Advance per-tab loading bar easing (frame-rate-independent).
        for tab in &mut self.tabs {
            tab.load.advance(ui.dt);
        }

        let mut actions = Vec::new();
        let (w, h) = ui.g.size;
        let idx = self.active_index();
        let active_id = self.tabs[idx].id;
        let page = self.tabs[idx].page();
        let windowed = !self.fullscreen && !ui.maximized;

        // While a live web view covers the page area and nothing about the layout changed, only
        // the chrome needs repainting (tab spinner, progress bar): clipping to the chrome strip
        // keeps loading animations minimal.
        let fresh = ui.g.take_fresh();
        let size_key = (w.to_bits(), h.to_bits());
        let show_bm_bar = self.settings.show_bookmarks_bar;
        let chrome_only = page == Page::Web
            && !fresh
            && !self.fullscreen
            && !self.minimized
            && self.init_error.is_none()
            && self.last_page == Some(Page::Web)
            && self.last_size == size_key
            && self.last_windowed == windowed
            && self.last_bookmarks_bar == show_bm_bar
            && self.webview.is_live(active_id);
        self.last_page = Some(page);
        self.last_size = size_key;
        self.last_windowed = windowed;
        self.last_bookmarks_bar = show_bm_bar;

        let chrome_h = tabstrip::HEIGHT
            + toolbar::HEIGHT
            + if show_bm_bar { bookmarks_bar::HEIGHT } else { 0.0 };
        if chrome_only {
            let chrome_rect = Rect::ltrb(0.0, 0.0, w, chrome_h);
            ui.g.push_clip(chrome_rect);
            ui.g.fill_rect(chrome_rect, 0.0, theme::frame());
        } else {
            ui.g.clear(theme::frame());
        }
        let mut content_top = 0.0;
        if !self.fullscreen {
            let strip = Rect::ltrb(0.0, 0.0, w, tabstrip::HEIGHT);
            let _p = crate::perf::scope("tabstrip", 0);
            tabstrip::render(
                ui,
                strip,
                &mut self.strip,
                &self.tabs,
                active_id,
                &mut self.favicons,
                &mut actions,
            );
            drop(_p);
            let bar = Rect::ltrb(0.0, tabstrip::HEIGHT, w, tabstrip::HEIGHT + toolbar::HEIGHT);
            let _p = crate::perf::scope("toolbar", 0);
            let dl_summary = self.downloads.summary();
            if page == Page::Downloads {
                self.download_done_at = None;
            }
            let download_done_badge = match self.download_done_at {
                Some(at) if at.elapsed() < Duration::from_secs(8) => {
                    ui.request_frame_after(Duration::from_secs(8).saturating_sub(at.elapsed()));
                    true
                }
                Some(_) => {
                    self.download_done_at = None;
                    false
                }
                None => false,
            };
            let toast = match &self.toast {
                Some((_, at)) if at.elapsed() < TOAST_TTL => {
                    ui.request_frame_after(TOAST_TTL.saturating_sub(at.elapsed()));
                    self.toast.as_ref().map(|(msg, _)| msg.as_str())
                }
                Some(_) => {
                    self.toast = None;
                    None
                }
                None => None,
            };
            toolbar::render(
                ui,
                bar,
                &mut self.omni,
                ToolbarData {
                    tab: &self.tabs[idx],
                    adblock_on: self.shield.is_enabled(),
                    site_trusted: self.shield.site_disabled(&self.tabs[idx].url),
                    permission: self
                        .permission
                        .as_ref()
                        .filter(|p| p.tab == active_id)
                        .map(|p| p.question.as_str()),
                    notice: self
                        .notice
                        .as_ref()
                        .filter(|n| n.tab == active_id && n.at.elapsed() < NOTICE_TTL)
                        .map(|n| n.popup),
                    toast,
                    search_engine: self.settings.search_engine,
                    downloads: dl_summary,
                    download_done_badge,
                    bookmarked: page == Page::Web && self.bookmarks.is_bookmarked(&self.tabs[idx].url),
                    incognito: self.incognito,
                    tor_mode: self.tor_mode,
                    tor_connecting: self.tor_mode
                        && !matches!(
                            self.tor.as_ref().map(|t| &t.state),
                            Some(TorState::Ready { .. })
                        ),
                    proxy_active: self.incognito && !self.tor_mode && self.incognito_net.proxy.is_some(),
                },
                &mut actions,
            );
            drop(_p);
            if show_bm_bar {
                let bm_rect = Rect::ltrb(
                    0.0,
                    tabstrip::HEIGHT + toolbar::HEIGHT,
                    w,
                    tabstrip::HEIGHT + toolbar::HEIGHT + bookmarks_bar::HEIGHT,
                );
                bookmarks_bar::render(
                    ui,
                    bm_rect,
                    &self.bookmarks,
                    &mut self.favicons,
                    &mut actions,
                );
            }
            content_top = chrome_h;
        }
        if chrome_only {
            ui.g.pop_clip();
        }
        let content = Rect::ltrb(0.0, content_top, w, h);
        let mut web_rect: Option<Rect> = None;
        let mut start_rect: Option<Rect> = None;
        match page {
            Page::NewTab | Page::Editor if self.start_theme.is_some() => {
                // A custom Start Page: the shared web view covers the content area.
                ui.g.fill_rect(content, 0.0, theme::page());
                start_rect = Some(if windowed {
                    let m = RESIZE_MARGIN;
                    Rect::ltrb(content.l + m, content.t, content.r - m, content.b - m)
                } else {
                    content
                });
            }
            Page::NewTab if self.incognito => {
                let proxy_label = if !self.tor_mode {
                    self.incognito_net.proxy.as_ref().map(ParsedProxy::display)
                } else {
                    None
                };
                newtab::render_incognito(
                    ui,
                    content,
                    self.tor.as_ref(),
                    proxy_label.as_deref(),
                    &mut actions,
                );
            }
            Page::NewTab => {
                let tiles = &*self
                    .top_sites
                    .get_or_insert_with(|| build_tiles(&self.settings, &self.session));
                newtab::render(
                    ui,
                    content,
                    tiles,
                    &mut self.favicons,
                    &mut actions,
                );
            }
            // The editor of a theme that no longer exists: nothing to show.
            Page::Editor => ui.g.fill_rect(content, 0.0, theme::page()),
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
                    log: &self.blocklog,
                    offset: local_offset_secs(),
                    telemetry: !self.incognito && self.settings.telemetry,
                    perf_log: !self.incognito && self.settings.perf_log,
                    engine_at_boot: self.engine_at_boot,
                    themes: &self.themes,
                    can_undo: self.can_undo,
                    media: &self.media_status,
                    wallpaper: self.start_wallpaper.as_ref(),
                    incognito: self.incognito,
                    editing_proxy: self.editing_proxy,
                    tor_installed: crate::engine::tor::is_bundle_installed(),
                    tor_installed_version: crate::engine::tor::installed_version(),
                    tor_updating: self.tor_updating,
                    update: &self.update,
                    top_bar_theme: self
                        .start_theme
                        .as_deref()
                        .filter(|_| !self.incognito && theme::has_overrides()),
                },
                &mut self.favicons,
                &mut actions,
            ),
            Page::History => history::render(
                ui,
                content,
                &mut self.history_ui,
                HistoryData {
                    entries: &self.history.entries,
                    sites: &self.session.sites,
                    revision: self.history_rev,
                    now: now_secs(),
                    offset: local_offset_secs(),
                    incognito: self.incognito,
                },
                &mut self.favicons,
                &mut actions,
            ),
            Page::Downloads => downloads::render(
                ui,
                content,
                &mut self.downloads_ui,
                DownloadsData {
                    entries: &self.downloads.entries,
                    summary: self.downloads.summary(),
                    revision: self.downloads_rev,
                    now: now_secs(),
                    offset: local_offset_secs(),
                    custom_dir: self.settings.download_dir.as_deref(),
                    parallel_downloads: self.settings.parallel_downloads,
                    parallel_restart_needed: self.settings.parallel_downloads
                        != self.engine_at_boot.parallel_downloads,
                    incognito: self.incognito,
                },
                &mut self.file_icons,
                &mut actions,
            ),
            Page::Bookmarks => bookmarks::render(
                ui,
                content,
                &mut self.bookmarks_ui,
                BookmarksData {
                    bookmarks: &self.bookmarks,
                    show_bar: self.settings.show_bookmarks_bar,
                },
                &mut self.favicons,
                &mut actions,
            ),
            Page::Incognito => incognito::render(
                ui,
                content,
                &mut self.incognito_ui,
                IncognitoData {
                    adblock_on: self.shield.is_enabled(),
                    net: &self.incognito_net,
                    tor_state: self.tor.as_ref().map(|t| &t.state),
                    can_new_circuit: self.tor.as_ref().is_some_and(TorSession::can_new_circuit),
                },
                &mut actions,
            ),
            Page::Web => {
                if !chrome_only {
                    ui.g.fill_rect(content, 0.0, theme::page());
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
            // frame colour so it reads as a uniform window border on every page type. It is
            // painted on chrome-only frames too: the swap chain keeps nothing from the last frame.
            let m = RESIZE_MARGIN;
            let t = content_top;
            ui.g.fill_rect(Rect::ltrb(0.0, t, m, h), 0.0, theme::frame());
            ui.g.fill_rect(Rect::ltrb(w - m, t, w, h), 0.0, theme::frame());
            ui.g.fill_rect(Rect::ltrb(0.0, h - m, w, h), 0.0, theme::frame());
        }
        // Native web views follow the layout only after this frame is presented (see
        // `sync_webviews`), so a view never hides or moves before Direct2D has repainted.
        self.pending_sync = Some(PendingSync { web_rect, start_rect, active_id, page });

        let _p = crate::perf::scope("actions", 0);
        for action in actions {
            self.handle_action(action);
        }
        drop(_p);

        // Window title follows the active tab (avoid per-frame formatting when unchanged).
        let t = &self.tabs[self.active_index()];
        let suffix = if self.tor_mode {
            " - Terse (Incognito with Tor)"
        } else if self.incognito {
            " - Terse (Incognito)"
        } else {
            " - Terse"
        };
        let home_title = if self.tor_mode {
            "Terse (Incognito with Tor)"
        } else if self.incognito {
            "Terse (Incognito)"
        } else {
            "Terse"
        };
        let title_matches = match t.page() {
            Page::NewTab => self.window_title == home_title,
            _ => {
                let d = t.display_title();
                self.window_title.len() == d.len() + suffix.len()
                    && self.window_title.starts_with(d)
                    && self.window_title.ends_with(suffix)
            }
        };
        if !title_matches {
            let title = match t.page() {
                Page::NewTab => home_title.to_string(),
                _ => format!("{}{suffix}", t.display_title()),
            };
            self.win_cmds.push(WinCmd::Title(title.clone()));
            self.window_title = title;
        }
        if self.session_dirty && self.last_session_save.elapsed() >= Duration::from_secs(2) {
            self.save_session_in_background();
        } else if self.session_dirty {
            ui.request_frame_after(Duration::from_secs(2));
        }
        self.maybe_refresh_filters(ui);
        if self.history_dirty {
            if self.last_history_save.elapsed() >= Duration::from_secs(3) {
                self.save_history_in_background();
            } else {
                ui.request_frame_after(Duration::from_secs(3));
            }
        }
        if self.downloads_dirty {
            if self.last_downloads_save.elapsed() >= Duration::from_secs(2) {
                self.save_downloads_in_background();
            } else {
                ui.request_frame_after(Duration::from_secs(2));
            }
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

/// `https://host/favicon.ico` for a web address; `None` for anything else.
fn default_favicon_url(page: &str) -> Option<String> {
    let rest = page.strip_prefix("https://").or_else(|| page.strip_prefix("http://"))?;
    let scheme = &page[..page.len() - rest.len()];
    let host = rest.split(['/', '?', '#']).next().filter(|h| !h.is_empty())?;
    Some(format!("{scheme}{host}/favicon.ico"))
}

/// Two addresses show the same page (fragments and a trailing slash aside).
fn same_page(a: &str, b: &str) -> bool {
    fn key(u: &str) -> &str {
        u.split('#').next().unwrap_or(u).trim_end_matches('/')
    }
    key(a) == key(b)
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

