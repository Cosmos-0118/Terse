//! Settings page (terse://settings), drawn natively in the tab's content area.
//!
//! Modelled on the settings screens of Vercel, Linear and GitHub: a quiet sidebar of grouped
//! categories on the left (an icon rail when the window is narrow) and, on the right, a centred
//! column with a page header and titled groups. Each group is a bordered card of rows (label on
//! the left, control on the right), optionally closed by a tinted footer with a note and actions.

use super::kit;
use crate::platform::gfx::{Align, Color, Gfx, Pt, Rect, pt};
use crate::model::blocklog::{BlockEntry, BlockKind, BlockLog, MAX_ENTRIES};
use crate::model::datetime::clock24;
use crate::model::omnibox::host_of;
use crate::model::settings::{
    AppSettings, DohProvider, EngineFlags, MAX_SHORTCUTS, SearchEngine, ThemeId,
    parse_incognito_proxy,
};
use crate::model::storage;
use crate::model::themes::Wallpaper;
use std::time::Instant;
use crate::model::tab::{BLOCKED_URL, CUSTOMIZE_URL, DIAGNOSTICS_URL, PRIVACY_URL};
use crate::app::actions::AppAction;
use crate::engine::favicon::FaviconCache;
use crate::engine::update::{self, UpdateStatus};
use crate::model::downloads::format_bytes;
use crate::ui::widgets::{toggle, wash};
use crate::ui::{Resp, Ui, icons, id_of, theme};

#[derive(Debug, Clone, Default)]
pub enum FilterStatus {
    #[default]
    Idle,
    Updating,
    Updated,
    Failed(String),
}

/// Progress of picking and optimising a wallpaper.
#[derive(Debug, Clone, Default)]
pub enum MediaStatus {
    #[default]
    Idle,
    Working(String),
    Done(String),
    Failed(String),
}

pub struct SettingsData<'a> {
    pub settings: &'a AppSettings,
    pub rule_count: u64,
    pub blocked_total: u64,
    pub filter_status: &'a FilterStatus,
    pub top_site_count: usize,
    /// Waiting for the user to type a site to pin in the address bar.
    pub adding_shortcut: bool,
    /// What the shield stopped this session (Privacy and security > Blocked requests).
    pub log: &'a BlockLog,
    /// Local UTC offset in seconds.
    pub offset: i64,
    pub telemetry: bool,
    pub perf_log: bool,
    /// Engine switches the browser started with, to flag settings that need a restart.
    pub engine_at_boot: EngineFlags,
    /// Installed Start Page themes (Customize).
    pub themes: &'a [String],
    /// The active theme has a snapshot to go back to.
    pub can_undo: bool,
    pub media: &'a MediaStatus,
    /// The active theme's wallpaper.
    pub wallpaper: Option<&'a Wallpaper>,
    pub incognito: bool,
    /// Waiting for the user to type a custom Incognito proxy URL in the address bar.
    pub editing_proxy: bool,
    /// True when the official Tor Expert Bundle is already downloaded on disk.
    pub tor_installed: bool,
    /// Version of the downloaded Tor bundle, when there is one.
    pub tor_installed_version: Option<String>,
    /// A Tor bundle update is downloading.
    pub tor_updating: bool,
    /// Terse's own updates, shown under About.
    pub update: &'a UpdateStatus,
    /// The custom Start Page theme whose colours currently paint the top bar, if any.
    pub top_bar_theme: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Section {
    #[default]
    Search,
    Appearance,
    Privacy,
    /// What the shield stopped this session, on its own page so it can grow freely.
    Blocked,
    Startup,
    NewTab,
    /// Start Page themes, the user's effects and top-bar colours.
    Customize,
    /// Not a pane: opens the History page in its own tab.
    History,
    /// Not a pane: opens the Downloads page in its own tab.
    Downloads,
    /// Not a pane: opens the Bookmarks page in its own tab.
    Bookmarks,
    /// Opt-in engine features: casting and GPU rasterization.
    System,
    /// Opt-in logging switches and where log files go.
    Diagnostics,
    Shortcuts,
    About,
}

impl Section {
    /// Sidebar order; consecutive sections with the same [`Section::group`] share a heading.
    const ALL: [Section; 14] = [
        Section::Search,
        Section::Startup,
        Section::Appearance,
        Section::NewTab,
        Section::Customize,
        Section::Privacy,
        Section::Blocked,
        Section::Bookmarks,
        Section::History,
        Section::Downloads,
        Section::System,
        Section::Diagnostics,
        Section::Shortcuts,
        Section::About,
    ];
    fn title(self) -> &'static str {
        match self {
            Section::Search => "Search engine",
            Section::Appearance => "Appearance",
            Section::Privacy => "Privacy and security",
            Section::Blocked => "Blocked requests",
            Section::Startup => "On startup",
            Section::NewTab => "New tab page",
            Section::Customize => "Customize",
            Section::History => "History",
            Section::Downloads => "Downloads",
            Section::Bookmarks => "Bookmarks",
            Section::System => "System",
            Section::Diagnostics => "Diagnostics",
            Section::Shortcuts => "Keyboard shortcuts",
            Section::About => "About Terse",
        }
    }
    fn blurb(self) -> &'static str {
        match self {
            Section::Search => "Used for searches typed in the address bar and on the New Tab page.",
            Section::Appearance => "Choose how Terse looks and how websites are shown.",
            Section::Privacy => "Block ads and trackers and control autofill.",
            Section::Blocked => "What the shield stopped while you browsed this session.",
            Section::Startup => "Choose what Terse shows when it starts.",
            Section::NewTab => "Choose the sites shown on the New Tab page.",
            Section::Customize => "Make the New Tab page and the top bar your own.",
            Section::System => "Optional engine features. All are off by default.",
            Section::Diagnostics => "Off by default. While a switch is off, nothing is measured, collected or written.",
            Section::History => "",
            Section::Downloads => "",
            Section::Bookmarks => "",
            Section::Shortcuts => "Keys you can press anywhere in Terse.",
            Section::About => "A small browser built for speed and quiet.",
        }
    }
    /// Sidebar heading the section is listed under.
    fn group(self) -> &'static str {
        match self {
            Section::Search | Section::Startup => "General",
            Section::Appearance | Section::NewTab | Section::Customize => "Look and feel",
            Section::Privacy
            | Section::Blocked
            | Section::Bookmarks
            | Section::History
            | Section::Downloads => "Privacy and data",
            Section::System | Section::Diagnostics => "Advanced",
            Section::Shortcuts | Section::About => "Help",
        }
    }

    /// Sidebar entries that open their own tab instead of showing a pane here.
    fn opens_tab(self) -> Option<AppAction> {
        match self {
            Section::History => Some(AppAction::OpenHistory),
            Section::Downloads => Some(AppAction::OpenDownloads),
            Section::Bookmarks => Some(AppAction::OpenBookmarks),
            _ => None,
        }
    }
    fn icon(self, g: &mut Gfx, c: Pt, s: f32, col: Color) {
        match self {
            Section::Search => icons::search(g, c, s, col),
            Section::Appearance => icons::palette(g, c, s, col),
            Section::Privacy => icons::shield(g, c, s, col, false),
            Section::Blocked => icons::shield(g, c, s, col, true),
            Section::Startup => icons::power(g, c, s, col),
            Section::NewTab => icons::grid(g, c, s, col),
            Section::Customize => icons::pencil(g, c, s, col),
            Section::History => icons::clock(g, c, s, col),
            Section::Downloads => icons::download(g, c, s, col),
            Section::Bookmarks => icons::star(g, c, s, col, false),
            Section::System => icons::gear(g, c, s, col),
            Section::Diagnostics => icons::activity(g, c, s, col),
            Section::Shortcuts => icons::keyboard(g, c, s, col),
            Section::About => icons::info(g, c, s, col),
        }
    }
}

#[derive(Default)]
pub struct SettingsState {
    section: Section,
    scroll: f32,
    content_h: f32,
    /// Activity log: search text and kind filter (`None` shows every kind).
    log_query: String,
    log_filter: Option<BlockKind>,
    /// Resolved the first time Diagnostics is shown, not on every frame.
    logs_dir: Option<String>,
    /// Destructive button that asked to be confirmed (by key), and when.
    confirm: Option<(String, Instant)>,
    /// Customize: when the agent prompt was last copied ("Copied!" feedback).
    copied_at: Option<Instant>,
}

impl SettingsState {
    pub fn mark_copied(&mut self) {
        self.copied_at = Some(Instant::now());
    }

    /// Show the section a deep link names (terse://settings/privacy, .../blocked, .../diagnostics), from the top.
    pub fn deep_link(&mut self, url: &str) {
        self.section = match url {
            PRIVACY_URL => Section::Privacy,
            BLOCKED_URL => Section::Blocked,
            DIAGNOSTICS_URL => Section::Diagnostics,
            CUSTOMIZE_URL => Section::Customize,
            _ => return,
        };
        self.scroll = 0.0;
    }
}

/// A key combination: its keys, drawn as keycaps.
type Combo = &'static [&'static str];

/// An action and the key combinations that trigger it.
type Shortcut = (&'static str, &'static [Combo]);

/// Shortcut groups: (heading, shortcuts).
const SHORTCUTS: &[(&str, &[Shortcut])] = &[
    (
        "Tabs",
        &[
            ("New tab", &[&["Ctrl", "T"]]),
            ("Close tab", &[&["Ctrl", "W"]]),
            ("Reopen closed tab", &[&["Ctrl", "Shift", "T"]]),
            ("Next tab", &[&["Ctrl", "Tab"]]),
            ("Previous tab", &[&["Ctrl", "Shift", "Tab"]]),
            ("Go to tab 1–9", &[&["Ctrl", "1–9"]]),
            ("Mute / unmute tab", &[&["Ctrl", "M"]]),
        ],
    ),
    (
        "Navigation",
        &[
            ("Focus address bar", &[&["Ctrl", "L"], &["F6"]]),
            ("Back", &[&["Alt", "←"]]),
            ("Forward", &[&["Alt", "→"]]),
            ("Reload", &[&["Ctrl", "R"], &["F5"]]),
            ("Hard reload", &[&["Ctrl", "Shift", "R"]]),
            ("Copy current URL", &[&["Ctrl", "Shift", "C"]]),
        ],
    ),
    (
        "Page",
        &[
            ("Find in page", &[&["Ctrl", "F"]]),
            ("Zoom in / out", &[&["Ctrl", "+"], &["Ctrl", "−"]]),
            ("Reset zoom", &[&["Ctrl", "0"]]),
            ("Full screen", &[&["F11"]]),
        ],
    ),
    (
        "Browser",
        &[
            ("New window", &[&["Ctrl", "N"]]),
            ("New Incognito window", &[&["Ctrl", "Shift", "N"]]),
            ("New Incognito with Tor", &[&["Alt", "Shift", "N"]]),
            ("History", &[&["Ctrl", "H"]]),
            ("Downloads", &[&["Ctrl", "J"]]),
            ("Bookmark this tab", &[&["Ctrl", "D"]]),
            ("Toggle bookmarks bar", &[&["Ctrl", "Shift", "B"]]),
            ("Bookmarks manager", &[&["Ctrl", "Shift", "O"]]),
            ("Developer tools", &[&["F12"]]),
        ],
    ),
];

const SIDEBAR_W: f32 = 240.0;
const RAIL_W: f32 = 64.0;
/// Below this content width the sidebar collapses to an icon rail.
const COMPACT_BELOW: f32 = 800.0;
const NAV_H: f32 = 32.0;
const RAIL_ITEM: f32 = 36.0;
const CONTENT_MAX: f32 = 720.0;
const TOP_PAD: f32 = 40.0;
/// Row with a title and a description.
pub(super) const ROW_H: f32 = 64.0;
/// Row with a title only.
const ROW_H_SM: f32 = 48.0;
const FOOTER_H: f32 = 52.0;
pub(super) const PAD_X: f32 = 20.0;
pub(super) const RADIUS: f32 = 10.0;
/// Space between one group's card and the next group's heading.
const GROUP_GAP: f32 = 40.0;
pub(super) const BTN_H: f32 = 32.0;

// Activity log table.
const LOG_HEAD_H: f32 = 36.0;
const LOG_ROW_H: f32 = 40.0;
const TIME_W: f32 = 80.0;
const KIND_W: f32 = 108.0;
const PAGE_W: f32 = 168.0;
/// Below this column width the "Page" column is dropped.
const PAGE_MIN_W: f32 = 600.0;

const CONFIRM_FOR: std::time::Duration = std::time::Duration::from_secs(4);
const FEEDBACK_FOR: std::time::Duration = std::time::Duration::from_secs(3);

/// Left edge, width and running y of the content column.
struct Col {
    x: f32,
    w: f32,
    y: f32,
    /// Nothing has been placed below the page header yet (no gap above the first group).
    first: bool,
}

impl Col {
    fn right(&self) -> f32 {
        self.x + self.w
    }
}

pub fn render(
    ui: &mut Ui,
    full: Rect,
    state: &mut SettingsState,
    data: SettingsData<'_>,
    favicons: &mut FaviconCache,
    actions: &mut Vec<AppAction>,
) {
    ui.g.fill_rect(full, 0.0, theme::page());
    ui.g.push_clip(full);

    let compact = full.w() < COMPACT_BELOW;
    let side_w = if compact { RAIL_W } else { SIDEBAR_W };
    let pane = Rect::ltrb(full.l + side_w, full.t, full.r, full.b);
    sidebar(ui, Rect::ltrb(full.l, full.t, pane.l, full.b), state, compact, actions);

    // The pane only reacts to the pointer while it is over the pane, so rows scrolled up
    // under the toolbar can't be clicked through it.
    let real_input = ui.input;
    if !pane.contains(ui.input.mouse) {
        ui.input.mouse_in = false;
    }
    let max_scroll = (state.content_h - pane.h()).max(0.0);
    state.scroll = (state.scroll + ui.input.wheel).clamp(0.0, max_scroll);
    if state.confirm.as_ref().is_some_and(|(_, at)| at.elapsed() >= CONFIRM_FOR) {
        state.confirm = None;
    }

    let col_w = (pane.w() - 80.0).clamp(280.0, CONTENT_MAX);
    let mut c = Col {
        x: pane.l + ((pane.w() - col_w) / 2.0).max(16.0),
        w: col_w,
        y: pane.t + TOP_PAD - state.scroll,
        first: true,
    };
    let top = c.y;

    ui.g.push_clip(pane);
    let sec = state.section;
    page_header(ui, &mut c, sec.title(), sec.blurb());

    match sec {
        Section::Search => search_section(ui, &mut c, &data, favicons, actions),
        Section::Appearance => appearance_section(ui, &mut c, &data, actions),
        Section::Privacy => privacy_section(ui, &mut c, state, &data, actions),
        Section::Blocked => activity_log(ui, &mut c, pane, state, &data, actions),
        Section::Startup => startup_section(ui, &mut c, &data, actions),
        Section::NewTab => newtab_section(ui, &mut c, &data, favicons, actions),
        Section::Customize => customize_section(ui, &mut c, state, &data, actions),
        Section::Shortcuts => shortcuts_section(ui, &mut c),
        Section::About => about_section(ui, &mut c, &data, actions),
        Section::System => system_section(ui, &mut c, &data, actions),
        Section::Diagnostics => diagnostics_section(ui, &mut c, state, &data, actions),
        Section::History | Section::Downloads | Section::Bookmarks => {}
    }
    state.content_h = c.y - top + 2.0 * TOP_PAD;

    // Overlay scrollbar thumb.
    if max_scroll > 0.0 {
        let th = (pane.h() * pane.h() / state.content_h).max(32.0);
        let ty = pane.t + (pane.h() - th) * (state.scroll / max_scroll);
        ui.g.fill_rect(Rect::xywh(pane.r - 8.0, ty, 4.0, th), 2.0, theme::scroll_thumb());
    }
    ui.g.pop_clip();
    ui.input = real_input;
    ui.g.pop_clip();
}

// ------------------------------------------------------------------ sidebar

fn sidebar(ui: &mut Ui, side: Rect, state: &mut SettingsState, compact: bool, actions: &mut Vec<AppAction>) {
    if compact {
        icons::gear(&mut ui.g, pt(side.center().x, side.t + 38.0), 20.0, theme::text());
    } else {
        let head = Rect::xywh(side.l + 24.0, side.t + 24.0, side.w() - 48.0, 28.0);
        ui.g.text_ex(head, "Settings", 18.0, theme::text(), Align::Left, true, true);
    }

    let mut y = side.t + 72.0;
    let mut last_group = "";
    for sec in Section::ALL {
        let group = sec.group();
        if group != last_group {
            if compact {
                if !last_group.is_empty() {
                    let ly = (y + 5.0).round() + 0.5;
                    ui.g.line(pt(side.l + 18.0, ly), pt(side.r - 18.0, ly), theme::divider(), 1.0);
                    y += 11.0;
                }
            } else {
                if !last_group.is_empty() {
                    y += 14.0;
                }
                let label = Rect::xywh(side.l + 24.0, y, side.w() - 48.0, 22.0);
                ui.g.text_ex(label, group, 12.0, theme::text_faint(), Align::Left, true, true);
                y += 26.0;
            }
            last_group = group;
        }

        let r = if compact {
            Rect::xywh(side.l + (side.w() - RAIL_ITEM) / 2.0, y, RAIL_ITEM, RAIL_ITEM)
        } else {
            Rect::xywh(side.l + 12.0, y, side.w() - 24.0, NAV_H)
        };
        let id = id_of(("settings-nav", sec as u8));
        let resp = ui.interact(id, r);
        let (h, p) = ui.hover_press(id, &resp);
        let on = state.section == sec;
        if on {
            ui.g.fill_rect(r, 6.0, theme::text().mul_alpha(0.08));
            if !compact {
                ui.g.fill_rect(Rect::xywh(r.l, r.t + 8.0, 3.0, r.h() - 16.0), 1.5, theme::accent());
            }
        } else if h > 0.0 {
            ui.g.fill_rect(r, 6.0, wash(h, p));
        }
        let col = if on { theme::text() } else { theme::text_dim().lerp(theme::text(), h) };
        let icon_at = if compact { r.center() } else { pt(r.l + 22.0, r.center().y) };
        sec.icon(&mut ui.g, icon_at, 16.0, col);
        if !compact {
            let label = Rect::ltrb(r.l + 42.0, r.t, r.r - 28.0, r.b);
            ui.g.text_ex(label, sec.title(), 13.5, col, Align::Left, on, true);
            if sec.opens_tab().is_some() {
                external_arrow(&mut ui.g, pt(r.r - 16.0, r.center().y), theme::text_faint().lerp(theme::text_dim(), h));
            }
        }
        if resp.clicked && let Some(action) = sec.opens_tab() {
            actions.push(action);
        } else if resp.clicked && !on {
            state.section = sec;
            state.scroll = 0.0;
        }
        y += (if compact { RAIL_ITEM } else { NAV_H }) + 2.0;
    }

    let x = side.r.round() - 0.5;
    ui.g.line(pt(x, side.t), pt(x, side.b), theme::divider(), 1.0);
}

/// Small "opens elsewhere" arrow (↗).
fn external_arrow(g: &mut Gfx, c: Pt, col: Color) {
    let k = 3.5;
    g.line(pt(c.x - k, c.y + k), pt(c.x + k, c.y - k), col, 1.3);
    g.polyline(&[pt(c.x - k + 1.0, c.y - k), pt(c.x + k, c.y - k), pt(c.x + k, c.y + k - 1.0)], col, 1.3);
}

// ----------------------------------------------------------------- sections

fn search_section(
    ui: &mut Ui,
    c: &mut Col,
    data: &SettingsData<'_>,
    favicons: &mut FaviconCache,
    actions: &mut Vec<AppAction>,
) {
    let engines = SearchEngine::ALL;
    let card = list_card(ui, c, &vec![ROW_H; engines.len()], false);
    for (i, e) in engines.into_iter().enumerate() {
        let y = card.rows[i];
        let row = Rect::xywh(c.x, y, c.w, ROW_H);
        let on = e == data.settings.search_engine;
        if choice_row(ui, id_of(("engine", i)), row, on) && !on {
            actions.push(AppAction::SetSearchEngine(e));
        }
        let logo_c = pt(c.x + PAD_X + 14.0, row.center().y);
        match favicons.get(e.icon_url()) {
            Some(icon) => {
                ui.g.fill_circle(logo_c, 14.0, theme::field());
                ui.g.image(
                    e.icon_url(),
                    icon.w,
                    icon.h,
                    &icon.rgba,
                    Rect::center_size(logo_c, 20.0, 20.0),
                );
            }
            None => icons::letter_badge(&mut ui.g, logo_c, 28.0, e.name()),
        }
        let l = c.x + PAD_X + 44.0;
        row_text(ui, l, c.right() - PAD_X - 40.0, y, ROW_H, e.name(), e.domain(), theme::text_dim());
    }

    c.y += 12.0;
    group(
        ui,
        c,
        "Address bar & autocomplete",
        "Choose what appears as you type. Filters: * bookmarks, ^ history, % tabs, > commands, !yt / !gh / !w bangs.",
    );
    let ac = &data.settings.autocomplete;
    let ac_card = list_card(ui, c, &[ROW_H; 6], false);
    switch_row(
        ui,
        c,
        ac_card.rows[0],
        &Switch {
            title: "Live search suggestions",
            desc: "Fetch suggestions from your chosen search engine (URLs, bangs and filters are never sent)",
            id: "ac-search-toggle",
            on: ac.search_suggestions,
            action: AppAction::SetAcSearchSuggestions(!ac.search_suggestions),
            badge: None,
        },
        actions,
    );
    switch_row(
        ui,
        c,
        ac_card.rows[1],
        &Switch {
            title: "Inline URL autofill",
            desc: "Complete high-confidence visited domains inline as you type; turn off for strict literal input",
            id: "ac-inline-toggle",
            on: ac.inline_autofill,
            action: AppAction::SetAcInlineAutofill(!ac.inline_autofill),
            badge: None,
        },
        actions,
    );
    switch_row(
        ui,
        c,
        ac_card.rows[2],
        &Switch {
            title: "Browsing history",
            desc: "Suggest visited pages ranked by frequency and recency (Shift+Del removes any entry)",
            id: "ac-history-toggle",
            on: ac.history,
            action: AppAction::SetAcHistory(!ac.history),
            badge: None,
        },
        actions,
    );
    switch_row(
        ui,
        c,
        ac_card.rows[3],
        &Switch {
            title: "Bookmarks",
            desc: "Suggest saved bookmarks and pinned shortcuts",
            id: "ac-bookmarks-toggle",
            on: ac.bookmarks,
            action: AppAction::SetAcBookmarks(!ac.bookmarks),
            badge: None,
        },
        actions,
    );
    switch_row(
        ui,
        c,
        ac_card.rows[4],
        &Switch {
            title: "Open tabs",
            desc: "Offer \"Switch to tab\" when a matching page is already open",
            id: "ac-tabs-toggle",
            on: ac.open_tabs,
            action: AppAction::SetAcOpenTabs(!ac.open_tabs),
            badge: None,
        },
        actions,
    );
    switch_row(
        ui,
        c,
        ac_card.rows[5],
        &Switch {
            title: "Calculator, bangs & commands",
            desc: "Instant math and unit conversions, site search bangs (!yt, !gh, !w), Tab-to-Search, and > actions",
            id: "ac-tools-toggle",
            on: ac.quick_tools,
            action: AppAction::SetAcQuickTools(!ac.quick_tools),
            badge: None,
        },
        actions,
    );
}

fn appearance_section(ui: &mut Ui, c: &mut Col, data: &SettingsData<'_>, actions: &mut Vec<AppAction>) {
    group(ui, c, "Theme", "Colours for the tab strip, the toolbar and Terse's own pages.");
    // A custom Start Page theme that recolours the top bar wins over the tiles below; say so,
    // and let any pick (or this button) hand the colours back.
    if let Some(name) = data.top_bar_theme {
        let card = list_card(ui, c, &[ROW_H], false);
        let title = format!("Using colours from \u{201c}{name}\u{201d}");
        let label = format!("Use {}", data.settings.theme.name());
        action_row(
            ui,
            c,
            card.rows[0],
            "theme-override",
            &title,
            "Your custom Start Page theme is colouring the top bar. Pick a theme to use it instead.",
            &[(&label, Btn::Secondary, true, AppAction::SetTheme(data.settings.theme))],
            actions,
        );
        c.y += 12.0;
    }
    let themes = ThemeId::ALL;
    let cols = if c.w >= 560.0 { 3 } else { 2 };
    let gap = 12.0;
    let tile_w = ((c.w - gap * (cols as f32 - 1.0)) / cols as f32).floor();
    let preview_h = (tile_w * 0.56).round();
    let tile_h = preview_h + 44.0;
    for (i, t) in themes.into_iter().enumerate() {
        let (cx, cy) = ((i % cols) as f32, (i / cols) as f32);
        let r = Rect::xywh(c.x + cx * (tile_w + gap), c.y + cy * (tile_h + gap), tile_w, tile_h);
        let on = data.top_bar_theme.is_none() && t == data.settings.theme;
        if theme_tile(ui, id_of(("theme", i)), r, preview_h, t, on) && !on {
            actions.push(AppAction::SetTheme(t));
        }
    }
    c.y += themes.len().div_ceil(cols) as f32 * (tile_h + gap) - gap;

    group(ui, c, "Toolbar & websites", "");
    let s = data.settings;
    let card = list_card(ui, c, &[ROW_H, ROW_H], false);
    switch_row(
        ui,
        c,
        card.rows[0],
        &Switch {
            title: "Show bookmarks bar",
            desc: "Keep saved bookmarks and folders in a slim bar under the address bar (Ctrl+Shift+B)",
            id: "bookmarks-bar-toggle",
            on: s.show_bookmarks_bar,
            action: AppAction::SetShowBookmarksBar(!s.show_bookmarks_bar),
            badge: None,
        },
        actions,
    );
    switch_row(
        ui,
        c,
        card.rows[1],
        &Switch {
            title: "Darken websites",
            desc: "Show sites that have no dark theme of their own in dark colours",
            id: "force-dark-toggle",
            on: s.force_dark_pages,
            action: AppAction::SetForceDarkPages(!s.force_dark_pages),
            badge: None,
        },
        actions,
    );
}

/// A selectable theme card: a miniature browser window in the theme's colours over its name.
fn theme_tile(ui: &mut Ui, id: u64, r: Rect, preview_h: f32, t: ThemeId, on: bool) -> bool {
    let resp = ui.interact(id, r);
    let (h, p) = ui.hover_press(id, &resp);
    let sel = ui.anim(id ^ 0x3, on as u8 as f32, 0.12);

    ui.g.fill_rect(r, RADIUS, theme::card());
    let preview = Rect::ltrb(r.l + 1.0, r.t + 1.0, r.r - 1.0, r.t + preview_h);
    if t == ThemeId::System {
        // Half light, half dark.
        let mid = preview.center().x.round();
        ui.g.push_clip(Rect::ltrb(preview.l, preview.t, mid, preview.b));
        mini_window(&mut ui.g, preview, theme::preview(ThemeId::Light));
        ui.g.pop_clip();
        ui.g.push_clip(Rect::ltrb(mid, preview.t, preview.r, preview.b));
        mini_window(&mut ui.g, preview, theme::preview(ThemeId::Dark));
        ui.g.pop_clip();
    } else {
        mini_window(&mut ui.g, preview, theme::preview(t));
    }
    let ly = preview.b.round() + 0.5;
    ui.g.line(pt(r.l + 1.0, ly), pt(r.r - 1.0, ly), edge(), 1.0);

    let label = Rect::ltrb(r.l + 14.0, preview.b, r.r - 40.0, r.b);
    if h > 0.0 {
        ui.g.fill_rect(Rect::ltrb(r.l + 4.0, preview.b + 4.0, r.r - 4.0, r.b - 4.0), 6.0, wash(h, p));
    }
    ui.g.text_ex(label, t.name(), 13.5, theme::text(), Align::Left, on, true);
    radio(ui, pt(r.r - 24.0, label.center().y), sel);

    let border = edge().lerp(theme::border(), h).lerp(theme::accent_strong(), sel);
    ui.g.stroke_rect(r, RADIUS, border, 1.0 + sel);
    resp.clicked
}

/// A browser window in a palette's colours, cut off by the bottom of `a`.
fn mini_window(g: &mut Gfx, a: Rect, p: &theme::Palette) {
    g.fill_rect_top_rounded(a, RADIUS - 1.0, p.frame);
    let pad = (a.w() * 0.09).round();
    let win = Rect::ltrb(a.l + pad, a.t + pad, a.r - pad, a.b);
    g.fill_rect_top_rounded(win, 6.0, p.page);

    let bar_h = (win.h() * 0.22).clamp(12.0, 22.0);
    let bar = Rect::ltrb(win.l, win.t, win.r, win.t + bar_h);
    g.fill_rect_top_rounded(bar, 6.0, p.toolbar);
    let inset = bar_h * 0.3;
    let field = Rect::ltrb(bar.l + bar_h * 0.9, bar.t + inset, bar.r - bar_h * 0.9, bar.b - inset);
    g.fill_rect(field, field.h() / 2.0, p.field);

    let m = (pad * 0.6).max(6.0);
    let body = Rect::ltrb(win.l + m, bar.b + m, win.r - m, win.b);
    let card = Rect::ltrb(body.l, body.t, body.r, body.t + (body.h() * 0.62).max(16.0));
    g.fill_rect(card, 4.0, p.card);
    let lh = (card.h() * 0.13).clamp(3.0, 6.0);
    let tx = card.l + m;
    g.fill_rect(Rect::xywh(tx, card.t + card.h() * 0.3 - lh / 2.0, card.w() * 0.45, lh), lh / 2.0, p.text.mul_alpha(0.75));
    g.fill_rect(Rect::xywh(tx, card.t + card.h() * 0.6 - lh / 2.0, card.w() * 0.3, lh), lh / 2.0, p.text.mul_alpha(0.35));
    let pill = Rect::xywh(card.r - m - card.w() * 0.2, card.center().y - lh * 1.2, card.w() * 0.2, lh * 2.4);
    g.fill_rect(pill, pill.h() / 2.0, p.accent);
}

fn privacy_section(
    ui: &mut Ui,
    c: &mut Col,
    state: &mut SettingsState,
    data: &SettingsData<'_>,
    actions: &mut Vec<AppAction>,
) {
    let s = data.settings;

    // Protection: the switch and the lists behind it.
    group(ui, c, "Ad and tracker blocking", "");
    let card = list_card(ui, c, &[ROW_H, ROW_H], false);
    switch_row(
        ui,
        c,
        card.rows[0],
        &Switch {
            title: "Block ads and trackers",
            desc: "Applies to every site you visit",
            id: "adblock-toggle",
            on: s.adblock_enabled,
            action: AppAction::ToggleAdblock,
            badge: None,
        },
        actions,
    );
    let rules = thousands(data.rule_count);
    let (status, color) = match data.filter_status {
        FilterStatus::Idle => (format!("{rules} rules from EasyList, EasyPrivacy and uBlock"), theme::text_dim()),
        FilterStatus::Updating => ("Downloading the latest lists…".to_string(), theme::text_dim()),
        FilterStatus::Updated => (format!("Up to date · {rules} rules"), theme::success()),
        FilterStatus::Failed(e) => (format!("Update failed: {e}"), theme::danger()),
    };
    let busy = matches!(data.filter_status, FilterStatus::Updating);
    let y = card.rows[1];
    let left = button_group(
        ui,
        "update-lists",
        c.right() - PAD_X,
        y + ROW_H / 2.0,
        &[(if busy { "Updating…" } else { "Update now" }, Btn::Secondary, !busy, AppAction::UpdateFilterLists)],
        actions,
    );
    row_text(ui, c.x + PAD_X, left - 16.0, y, ROW_H, "Filter lists", &status, color);

    group(ui, c, "Autofill and passwords", "");
    let card = list_card(ui, c, &[ROW_H, ROW_H], false);
    let incog_badge = || ("Off in Incognito", theme::accent());
    switch_row(
        ui,
        c,
        card.rows[0],
        &Switch {
            title: "Offer to save passwords",
            desc: "Keep off if you use a password manager",
            id: "passwords-toggle",
            on: !data.incognito && s.save_passwords,
            action: AppAction::SetSavePasswords(!s.save_passwords),
            badge: data.incognito.then(incog_badge),
        },
        actions,
    );
    switch_row(
        ui,
        c,
        card.rows[1],
        &Switch {
            title: "Fill in forms automatically",
            desc: "Addresses and other details you've typed before",
            id: "autofill-toggle",
            on: !data.incognito && s.autofill_forms,
            action: AppAction::SetAutofillForms(!s.autofill_forms),
            badge: data.incognito.then(incog_badge),
        },
        actions,
    );

    group(ui, c, "Preloading", "");
    let card = list_card(ui, c, &[ROW_H], false);
    let pending = !data.incognito && s.preload_pages != data.engine_at_boot.preload_pages;
    switch_row(
        ui,
        c,
        card.rows[0],
        &Switch {
            title: "Preload pages",
            desc: "Load pages a site expects you to open next. Uses more memory and data",
            id: "preload-toggle",
            on: !data.incognito && s.preload_pages,
            action: AppAction::SetPreloadPages(!s.preload_pages),
            badge: if data.incognito {
                Some(incog_badge())
            } else {
                pending.then(restart_badge)
            },
        },
        actions,
    );

    let inc = &s.incognito;
    group(
        ui,
        c,
        "Incognito encrypted DNS (DoH)",
        "Encrypts DNS lookups and enables ECH in Incognito windows when browsing directly (disabled under Tor or custom proxy).",
    );
    let card = list_card(ui, c, &[ROW_H; 4], false);
    for (i, prov) in DohProvider::ALL.into_iter().enumerate() {
        let y = card.rows[i];
        let row = Rect::xywh(c.x, y, c.w, ROW_H);
        let on = inc.doh_provider == prov;
        if choice_row(ui, id_of(("incog-doh", i)), row, on) && !on {
            actions.push(AppAction::SetIncognitoDoh(prov));
        }
        row_text(
            ui,
            c.x + PAD_X,
            c.right() - PAD_X - 36.0,
            y,
            ROW_H,
            prov.name(),
            prov.desc(),
            theme::text_dim(),
        );
    }

    group(
        ui,
        c,
        "Incognito hardening",
        "Applies to new Incognito windows.",
    );
    let card = list_card(ui, c, &[ROW_H; 6], false);
    switch_row(
        ui,
        c,
        card.rows[0],
        &Switch {
            title: "Strict encrypted DNS (no fallback)",
            desc: "Never fall back to plaintext ISP DNS; turn off if hotel/airport Wi-Fi portals fail to load",
            id: "incog-doh-strict",
            on: inc.doh_strict,
            action: AppAction::SetIncognitoDohStrict(!inc.doh_strict),
            badge: None,
        },
        actions,
    );
    switch_row(
        ui,
        c,
        card.rows[1],
        &Switch {
            title: "HTTPS-First in Incognito",
            desc: "Automatically upgrade public http:// links to https:// with safe session fallback",
            id: "incog-https-first",
            on: inc.https_first,
            action: AppAction::SetIncognitoHttpsFirst(!inc.https_first),
            badge: None,
        },
        actions,
    );
    switch_row(
        ui,
        c,
        card.rows[2],
        &Switch {
            title: "Strict tracking prevention",
            desc: "Block known third-party trackers and restrict cross-site cookies and storage",
            id: "incog-strict-tracking",
            on: inc.strict_tracking,
            action: AppAction::SetIncognitoStrictTracking(!inc.strict_tracking),
            badge: None,
        },
        actions,
    );
    switch_row(
        ui,
        c,
        card.rows[3],
        &Switch {
            title: "Block WebRTC IP leaks",
            desc: "Disable non-proxied UDP so WebRTC STUN cannot expose local or real IP addresses",
            id: "incog-webrtc",
            on: inc.webrtc_block,
            action: AppAction::SetIncognitoWebRtcBlock(!inc.webrtc_block),
            badge: None,
        },
        actions,
    );
    switch_row(
        ui,
        c,
        card.rows[4],
        &Switch {
            title: "Global Privacy Control & Referer trimming",
            desc: "Send Sec-GPC: 1 and strip URL paths from cross-origin Referer headers",
            id: "incog-gpc",
            on: inc.gpc_and_referer,
            action: AppAction::SetIncognitoGpcReferer(!inc.gpc_and_referer),
            badge: None,
        },
        actions,
    );
    switch_row(
        ui,
        c,
        card.rows[5],
        &Switch {
            title: "Anti-fingerprinting hardening",
            desc: "Clamp hardware/memory precision and block Battery, WebUSB, WebBluetooth, and WebHID",
            id: "incog-antifp",
            on: inc.anti_fingerprint,
            action: AppAction::SetIncognitoAntiFingerprint(!inc.anti_fingerprint),
            badge: None,
        },
        actions,
    );

    group(
        ui,
        c,
        "Incognito ISP protection (Tor & custom proxy)",
        "Hide destination IPs from your ISP by routing Incognito windows through Tor or your own SOCKS5/HTTP proxy.",
    );
    let card = list_card(ui, c, &[ROW_H, ROW_H], false);
    // Row 0: Custom Incognito proxy
    {
        let y = card.rows[0];
        let mut rx = c.right() - PAD_X;
        let has_proxy = inc.proxy_url.as_deref().is_some_and(|p| !p.trim().is_empty());
        if has_proxy && !data.incognito {
            let (cb, hit) = btn(ui, id_of("incog-proxy-clear"), rx, y + ROW_H / 2.0, "Clear", Btn::Secondary, true);
            if hit {
                actions.push(AppAction::ClearIncognitoProxy);
            }
            rx = cb.l - 8.0;
        }
        let set_lbl = if data.editing_proxy {
            "Type in address bar"
        } else if has_proxy {
            "Change"
        } else {
            "Set proxy"
        };
        let (sb, hit) = btn(
            ui,
            id_of("incog-proxy-set"),
            rx,
            y + ROW_H / 2.0,
            set_lbl,
            Btn::Secondary,
            !data.incognito && !data.editing_proxy,
        );
        if hit {
            actions.push(AppAction::SetIncognitoProxyPrompt);
        }
        let proxy_desc = match inc.proxy_url.as_deref().filter(|p| !p.trim().is_empty()) {
            Some(raw) => match parse_incognito_proxy(raw) {
                Ok(parsed) => format!("Active for new Incognito windows: {} (DNS & WebRTC leak-locked)", parsed.display()),
                Err(e) => format!("Invalid proxy ({e})"),
            },
            None => "None — enter socks5://host:port or http://host:port for Incognito-only proxying".into(),
        };
        row_text(ui, c.x + PAD_X, sb.l - 16.0, y, ROW_H, "Custom Incognito proxy", &proxy_desc, theme::text_dim());
    }
    // Row 1: Tor mode
    {
        let y = card.rows[1];
        let mut rx = c.right() - PAD_X;
        let tor_outdated = data
            .tor_installed_version
            .as_deref()
            .is_some_and(|v| v != crate::engine::tor::TOR_VERSION);
        if tor_outdated && !data.incognito {
            let label = if data.tor_updating { "Updating…" } else { "Update" };
            let (ub, hit) = btn(ui, id_of("incog-tor-update"), rx, y + ROW_H / 2.0, label, Btn::Secondary, !data.tor_updating);
            if hit {
                actions.push(AppAction::UpdateTorBundle);
            }
            rx = ub.l - 8.0;
        }
        if data.tor_installed && !data.incognito {
            let (rb, hit) = btn(ui, id_of("incog-tor-remove"), rx, y + ROW_H / 2.0, "Remove", Btn::Secondary, true);
            if hit {
                actions.push(AppAction::RemoveTorBundle);
            }
            rx = rb.l - 8.0;
        }
        let (ob, hit) = btn(
            ui,
            id_of("incog-tor-open"),
            rx,
            y + ROW_H / 2.0,
            "Open Tor window",
            Btn::Primary,
            true,
        );
        if hit {
            actions.push(AppAction::NewTorWindow);
        }
        let tor_desc = if let Some(v) = data.tor_installed_version.as_deref().filter(|_| data.tor_installed) {
            if tor_outdated {
                format!("Tor Expert Bundle {v} installed · update to {} available", crate::engine::tor::TOR_VERSION)
            } else {
                format!("Tor Expert Bundle {v} installed · Alt+Shift+N to launch")
            }
        } else {
            format!(
                "Downloads SHA-256 verified Tor {} on first use (keeps Terse lightweight) · Alt+Shift+N",
                crate::engine::tor::TOR_VERSION
            )
        };
        row_text(ui, c.x + PAD_X, ob.l - 16.0, y, ROW_H, "Incognito with Tor", &tor_desc, theme::text_dim());
    }

    blocked_log_link(ui, c, state, data);
}

fn system_section(ui: &mut Ui, c: &mut Col, data: &SettingsData<'_>, actions: &mut Vec<AppAction>) {
    let s = data.settings;
    let boot = data.engine_at_boot;
    let cast_pending = s.casting != boot.casting;
    let gpu_pending = s.gpu_rasterization != boot.gpu_rasterization;

    group(ui, c, "Engine features", "");
    let card = list_card(ui, c, &[ROW_H, ROW_H], true);
    switch_row(
        ui,
        c,
        card.rows[0],
        &Switch {
            title: "Cast to devices",
            desc: "Lets sites find Chromecast and smart TVs on your network",
            id: "casting-toggle",
            on: s.casting,
            action: AppAction::SetCasting(!s.casting),
            badge: cast_pending.then(restart_badge),
        },
        actions,
    );
    switch_row(
        ui,
        c,
        card.rows[1],
        &Switch {
            title: "GPU rasterization",
            desc: "Draw pages on the graphics card. Uses more GPU memory",
            id: "gpu-raster-toggle",
            on: s.gpu_rasterization,
            action: AppAction::SetGpuRasterization(!s.gpu_rasterization),
            badge: gpu_pending.then(restart_badge),
        },
        actions,
    );
    let note = if cast_pending || gpu_pending {
        "Restart Terse to apply your changes."
    } else {
        "Changes take effect the next time Terse starts."
    };
    footer(ui, c, card.footer, "system-footer", note, &[], actions);
}

/// What the shield stopped this session: search, kind filters and a compact table.
fn activity_log(
    ui: &mut Ui,
    c: &mut Col,
    pane: Rect,
    state: &mut SettingsState,
    data: &SettingsData<'_>,
    actions: &mut Vec<AppAction>,
) {
    let log = data.log;
    if log.is_empty() {
        log_empty(ui, c, data, actions);
        return;
    }
    // Heading, with the session total on the right.
    let head = group(ui, c, "This session", "");
    let total = match data.blocked_total {
        0 => "Nothing stopped yet".to_string(),
        n => format!("{} stopped", thousands(n)),
    };
    ui.g.text_ex(head, &total, 13.0, theme::text_dim(), Align::Right, false, true);

    kit::search_field(
        ui,
        id_of("log-search"),
        Rect::xywh(c.x, c.y, c.w, 36.0),
        &mut state.log_query,
        "Filter by domain or page",
    );
    c.y += 36.0 + 12.0;

    // Kind filters with counts (kinds that never happened are left out), Clear on the right.
    let (clear, clear_hit) = btn(ui, id_of("log-clear"), c.right(), c.y + 16.0, "Clear log", Btn::Secondary, !log.is_empty());
    if clear_hit {
        actions.push(AppAction::ClearBlockLog);
    }
    let mut chips = vec![(format!("All  {}", log.len()), state.log_filter.is_none())];
    let mut targets = vec![None];
    for kind in BlockKind::ALL {
        let n = log.count(kind);
        if n > 0 || state.log_filter == Some(kind) {
            chips.push((format!("{}  {n}", kind.label()), state.log_filter == Some(kind)));
            targets.push(Some(kind));
        }
    }
    let (chips_b, hit) = kit::chip_row(ui, "log-filter", c.x, c.y, clear.l - 12.0 - c.x, &chips);
    if let Some(i) = hit {
        state.log_filter = targets[i];
    }
    c.y = chips_b + 12.0;

    let needle = state.log_query.trim().to_lowercase();
    let shown: Vec<&BlockEntry> = log
        .iter_newest()
        .filter(|e| state.log_filter.is_none_or(|k| e.kind == k))
        .filter(|e| {
            needle.is_empty()
                || e.host.contains(&needle)
                || e.page_host.contains(&needle)
                || e.url.to_lowercase().contains(&needle)
        })
        .collect();

    let show_page = c.w >= PAGE_MIN_W;
    let body_h = if shown.is_empty() { 112.0 } else { shown.len() as f32 * LOG_ROW_H };
    let table = Rect::xywh(c.x, c.y, c.w, LOG_HEAD_H + body_h + FOOTER_H);
    panel(ui, table, edge());
    let cols = LogCols::new(table, show_page);

    // Tinted header row.
    let (t, b) = (table.t, table.t + LOG_HEAD_H);
    ui.g.fill_rect_top_rounded(Rect::ltrb(table.l + 1.0, t + 1.0, table.r - 1.0, b), RADIUS - 1.0, footer_bg());
    let mut head = |l: f32, r: f32, s: &str| {
        ui.g.text_ex(Rect::ltrb(l, t, r, b), s, 12.0, theme::text_dim(), Align::Left, true, true);
    };
    head(cols.time, cols.kind, "Time");
    head(cols.kind, cols.request, "Status");
    head(cols.request, cols.request_r, "Request");
    if show_page {
        head(cols.page, cols.right, "Page");
    }
    let body = Rect::ltrb(table.l, b, table.r, table.b - FOOTER_H);
    let ly = b.round() + 0.5;
    ui.g.line(pt(table.l + 1.0, ly), pt(table.r - 1.0, ly), edge(), 1.0);

    if shown.is_empty() {
        let (title, note) = if !needle.is_empty() {
            ("No matches", "Nothing in the log matches your search.")
        } else {
            ("Nothing of this kind", "Choose another filter.")
        };
        let mid = body.center().y;
        ui.g.text_ex(Rect::ltrb(body.l, mid - 20.0, body.r, mid), title, 14.0, theme::text(), Align::Center, true, true);
        ui.g.text_ex(Rect::ltrb(body.l, mid, body.r, mid + 20.0), note, 13.0, theme::text_dim(), Align::Center, false, true);
    }
    for (i, e) in shown.iter().enumerate() {
        let row = Rect::xywh(body.l, body.t + i as f32 * LOG_ROW_H, body.w(), LOG_ROW_H);
        if row.b < pane.t || row.t > pane.b {
            continue;
        }
        if i > 0 {
            divider(ui, c, row.t);
        }
        log_row(ui, row, &cols, e, data.offset);
    }

    let foot = body.b;
    paint_footer(ui, Rect::ltrb(table.l, foot, table.r, table.b));
    let note = format!("Kept in memory for this session only, up to the latest {} entries.", thousands(MAX_ENTRIES as u64));
    ui.g.text_ex(Rect::ltrb(c.x + PAD_X, foot, c.right() - PAD_X, table.b), &note, 13.0, theme::text_dim(), Align::Left, false, true);
    c.y = table.b;
}

/// Left edges of the activity table's columns, and the right end of the request column.
struct LogCols {
    time: f32,
    kind: f32,
    request: f32,
    request_r: f32,
    page: f32,
    right: f32,
}

impl LogCols {
    fn new(table: Rect, show_page: bool) -> LogCols {
        let time = table.l + PAD_X;
        let kind = time + TIME_W;
        let request = kind + KIND_W;
        let right = table.r - PAD_X;
        let page = if show_page { right - PAGE_W } else { right };
        LogCols { time, kind, request, request_r: (page - 16.0).max(request + 60.0), page, right }
    }
}

fn log_row(ui: &mut Ui, row: Rect, cols: &LogCols, e: &BlockEntry, offset: i64) {
    let (t, b) = (row.t, row.b);
    ui.g.text_ex(Rect::ltrb(cols.time, t, cols.kind, b), &clock24(e.time, offset), 12.5, theme::text_dim(), Align::Left, false, true);

    // Status: a coloured dot and the kind.
    let color = if e.kind == BlockKind::Replaced { theme::warn() } else { theme::danger() };
    ui.g.fill_circle(pt(cols.kind + 3.5, row.center().y), 3.5, color);
    ui.g.text_ex(Rect::ltrb(cols.kind + 15.0, t, cols.request - 8.0, b), e.kind.label(), 13.0, theme::text(), Align::Left, false, true);

    // Request: the host, then its resource type in faint text when there is room.
    let name = if e.host.is_empty() { e.url.as_str() } else { e.host.as_str() };
    ui.g.text_ex(Rect::ltrb(cols.request, t, cols.request_r, b), name, 13.5, theme::text(), Align::Left, false, true);
    if !e.resource.is_empty() {
        let rx = cols.request + ui.g.measure(name, 13.5, false) + 8.0;
        if rx + 48.0 < cols.request_r {
            ui.g.text_ex(Rect::ltrb(rx, t, cols.request_r, b), &e.resource, 12.0, theme::text_faint(), Align::Left, false, true);
        }
    }

    if cols.page < cols.right {
        let page = if e.page_host.is_empty() { "–" } else { e.page_host.as_str() };
        ui.g.text_ex(Rect::ltrb(cols.page, t, cols.right, b), page, 13.0, theme::text_dim(), Align::Left, false, true);
    }
}

fn diagnostics_section(
    ui: &mut Ui,
    c: &mut Col,
    state: &mut SettingsState,
    data: &SettingsData<'_>,
    actions: &mut Vec<AppAction>,
) {
    group(ui, c, "Logging", "");
    let card = list_card(ui, c, &[ROW_H, ROW_H], true);
    switch_row(
        ui,
        c,
        card.rows[0],
        &Switch {
            title: "Write a diagnostics log",
            desc: "Compact log of navigations, failures and block totals (4 MB max)",
            id: "telemetry-toggle",
            on: data.telemetry,
            action: AppAction::SetTelemetry(!data.telemetry),
            badge: None,
        },
        actions,
    );
    switch_row(
        ui,
        c,
        card.rows[1],
        &Switch {
            title: "Record slow frames",
            desc: "Records interface stalls over 4 ms in perf.log",
            id: "perf-toggle",
            on: data.perf_log,
            action: AppAction::SetPerfLog(!data.perf_log),
            badge: None,
        },
        actions,
    );
    if data.incognito {
        footer(
            ui,
            c,
            card.footer,
            "logs-footer",
            "Diagnostic logs are always disabled in Incognito mode.",
            &[("Open folder", Btn::Secondary, false, AppAction::OpenLogsFolder)],
            actions,
        );
    } else {
        let dir = state
            .logs_dir
            .get_or_insert_with(|| storage::logs_dir().display().to_string());
        let note = format!("Saved to {dir}");
        footer(
            ui,
            c,
            card.footer,
            "logs-footer",
            &note,
            &[("Open folder", Btn::Secondary, true, AppAction::OpenLogsFolder)],
            actions,
        );
    }

    blocked_log_link(ui, c, state, data);
}

/// Placeholder for an empty log: a shield, one line on what shows up here, and a way to turn
/// blocking on when it is off. The table, filters and footer wait until there is something to show.
fn log_empty(ui: &mut Ui, c: &mut Col, data: &SettingsData<'_>, actions: &mut Vec<AppAction>) {
    let on = data.settings.adblock_enabled;
    let (title, note) = if !on {
        ("Blocking is off", "Turn it on to block ads, trackers and popups.")
    } else if data.blocked_total > 0 {
        ("Log cleared", "New blocked requests will show up here.")
    } else {
        ("Nothing blocked yet", "Ads, trackers and popups will show up here as pages load.")
    };

    let cx = c.x + c.w / 2.0;
    let mut y = c.y + 56.0;
    let badge = pt(cx, y + 28.0);
    ui.g.fill_circle(badge, 28.0, theme::text().mul_alpha(0.05));
    ui.g.stroke_circle(badge, 28.0, edge(), 1.0);
    icons::shield(&mut ui.g, badge, 26.0, theme::text_dim(), false);
    y += 56.0 + 20.0;
    ui.g.text_ex(Rect::xywh(c.x, y, c.w, 22.0), title, 15.0, theme::text(), Align::Center, true, true);
    y += 26.0;
    ui.g.text_ex(Rect::xywh(c.x, y, c.w, 20.0), note, 13.0, theme::text_dim(), Align::Center, false, true);
    y += 20.0;
    if !on {
        let label = "Turn on blocking";
        let w = (ui.g.measure(label, 13.0, true) + 28.0).max(72.0).round();
        let (b, hit) = btn(ui, id_of("log-enable"), cx + w / 2.0, y + 20.0 + BTN_H / 2.0, label, Btn::Primary, true);
        if hit {
            actions.push(AppAction::ToggleAdblock);
        }
        y = b.b;
    }
    c.y = y + 56.0;
}
/// A card that opens the Blocked requests section, with the size of this session's log.
fn blocked_log_link(ui: &mut Ui, c: &mut Col, state: &mut SettingsState, data: &SettingsData<'_>) {
    group(ui, c, "Blocked requests", "");
    let card = list_card(ui, c, &[ROW_H], false);
    let y = card.rows[0];
    let desc = match data.log.len() {
        0 => "Nothing stopped yet this session".to_string(),
        1 => "1 request in this session's log".to_string(),
        n => format!("{} requests in this session's log", thousands(n as u64)),
    };
    let (b, hit) = btn(ui, id_of("view-log"), c.right() - PAD_X, y + ROW_H / 2.0, "View log", Btn::Secondary, true);
    if hit {
        state.section = Section::Blocked;
        state.scroll = 0.0;
    }
    row_text(ui, c.x + PAD_X, b.l - 16.0, y, ROW_H, "Session log", &desc, theme::text_dim());
}

fn startup_section(ui: &mut Ui, c: &mut Col, data: &SettingsData<'_>, actions: &mut Vec<AppAction>) {
    let options = [
        (false, "Open the New Tab page", "Start with a single, fresh tab"),
        (true, "Continue where you left off", "Reopen the tabs you had open last time"),
    ];
    let card = list_card(ui, c, &[ROW_H, ROW_H], false);
    for (i, (restore, title, desc)) in options.into_iter().enumerate() {
        let y = card.rows[i];
        let on = data.settings.restore_session == restore;
        if choice_row(ui, id_of(("startup", i)), Rect::xywh(c.x, y, c.w, ROW_H), on) && !on {
            actions.push(AppAction::SetRestoreSession(restore));
        }
        row_text(ui, c.x + PAD_X, c.right() - PAD_X - 40.0, y, ROW_H, title, desc, theme::text_dim());
    }
}

fn newtab_section(
    ui: &mut Ui,
    c: &mut Col,
    data: &SettingsData<'_>,
    favicons: &mut FaviconCache,
    actions: &mut Vec<AppAction>,
) {
    let s = data.settings;
    let n = data.top_site_count;

    // Recently visited sites.
    group(ui, c, "Recently visited sites", "");
    let card = list_card(ui, c, &[ROW_H, ROW_H], false);
    switch_row(
        ui,
        c,
        card.rows[0],
        &Switch {
            title: "Show recently visited sites",
            desc: "Your most visited sites appear below the search box",
            id: "recent-toggle",
            on: s.show_recent_sites,
            action: AppAction::SetShowRecentSites(!s.show_recent_sites),
            badge: None,
        },
        actions,
    );
    let y = card.rows[1];
    let desc = match n {
        0 => "No sites remembered yet".to_string(),
        1 => "1 site remembered from your browsing".to_string(),
        n => format!("{n} sites remembered from your browsing"),
    };
    let left = button_group(
        ui,
        "clear-sites",
        c.right() - PAD_X,
        y + ROW_H / 2.0,
        &[("Clear", Btn::Danger, n > 0, AppAction::ClearTopSites)],
        actions,
    );
    row_text(ui, c.x + PAD_X, left - 16.0, y, ROW_H, "Remembered sites", &desc, theme::text_dim());

    // Pinned shortcuts.
    let count = s.shortcuts.len();
    let blurb = format!("Sites pinned to the New Tab page, up to {MAX_SHORTCUTS}.");
    group(ui, c, "Shortcuts", &blurb);
    let heights = if count == 0 { vec![ROW_H_SM + 16.0] } else { vec![ROW_H; count] };
    let card = list_card(ui, c, &heights, true);
    if count == 0 {
        let r = Rect::xywh(c.x, card.rows[0], c.w, heights[0]);
        ui.g.text_ex(r, "No pinned sites yet", 13.5, theme::text_dim(), Align::Center, false, true);
    }
    for (i, site) in s.shortcuts.iter().enumerate() {
        let y = card.rows[i];
        let host = host_of(&site.url).unwrap_or_else(|| site.title.clone());
        let logo_c = pt(c.x + PAD_X + 14.0, y + ROW_H / 2.0);
        let icon_url = site.icon_url();
        match favicons.get(&icon_url) {
            Some(icon) => {
                ui.g.fill_circle(logo_c, 14.0, theme::field());
                ui.g.image(&icon_url, icon.w, icon.h, &icon.rgba, Rect::center_size(logo_c, 20.0, 20.0));
            }
            None => icons::letter_badge(&mut ui.g, logo_c, 28.0, &host),
        }
        let (b, hit) = btn(ui, id_of(("remove-shortcut", i)), c.right() - PAD_X, y + ROW_H / 2.0, "Remove", Btn::Secondary, true);
        if hit {
            actions.push(AppAction::RemoveShortcut(site.url.clone()));
        }
        row_text(ui, c.x + PAD_X + 44.0, b.l - 16.0, y, ROW_H, &host, &site.url, theme::text_dim());
    }
    let full = count >= MAX_SHORTCUTS;
    let note = if full {
        "You've pinned as many sites as fit. Remove one to add another."
    } else if data.adding_shortcut {
        "Type the site's address in the address bar and press Enter."
    } else {
        "Pin a site so it's always one click away."
    };
    footer(
        ui,
        c,
        card.footer,
        "shortcuts-footer",
        note,
        &[("Add shortcut", Btn::Primary, !full, AppAction::AddShortcutPrompt)],
        actions,
    );
}

fn customize_section(
    ui: &mut Ui,
    c: &mut Col,
    state: &mut SettingsState,
    data: &SettingsData<'_>,
    actions: &mut Vec<AppAction>,
) {
    let active = data.settings.start_page.as_deref();
    let has = active.is_some();

    // Which page new tabs open with.
    group(ui, c, "Start page", "The page new tabs open with.");
    let rows = 1 + data.themes.len();
    let card = list_card(ui, c, &vec![ROW_H; rows], true);
    for (i, &y) in card.rows.iter().enumerate() {
        let row = Rect::xywh(c.x, y, c.w, ROW_H);
        let (id, title, desc) = match i {
            0 => (None, "Default", "The built-in New Tab page"),
            n => (Some(&data.themes[n - 1]), data.themes[n - 1].as_str(), "Custom page from your themes folder"),
        };
        // The delete button is hit-tested before the row so a click on it doesn't select the row.
        let mut right = c.right() - PAD_X - 40.0;
        if let Some(theme_id) = id {
            let (r, confirmed) = confirm_btn(ui, state, format!("delete:{theme_id}"), right, row.center().y, "Delete", true);
            if confirmed {
                actions.push(AppAction::DeleteTheme(theme_id.clone()));
            }
            right = r.l - 16.0;
        }
        let on = active == id.map(String::as_str);
        if choice_row(ui, id_of(("start-theme", i)), row, on) && !on {
            actions.push(AppAction::SetStartPage(id.cloned()));
        }
        row_text(ui, c.x + PAD_X, right, y, ROW_H, title, desc, theme::text_dim());
    }
    footer(
        ui,
        c,
        card.footer,
        "themes-footer",
        "Custom pages live in your themes folder.",
        &[
            ("Open folder", Btn::Secondary, true, AppAction::OpenThemeFolder),
            ("New theme", Btn::Primary, true, AppAction::NewTheme),
        ],
        actions,
    );

    // Tools for the selected custom page.
    let blurb = if has { "Edit and dress up the custom page selected above." } else { "Select a custom page above to edit it." };
    group(ui, c, "Selected page", blurb);
    let card = list_card(ui, c, &[ROW_H; 5], false);
    action_row(
        ui,
        c,
        card.rows[0],
        "code-editor",
        "Code",
        "index.html, style.css, script.js and your effects, with live reload",
        &[("Open editor", Btn::Secondary, has, AppAction::OpenEditor)],
        actions,
    );
    action_row(
        ui,
        c,
        card.rows[1],
        "reload-page",
        "Reload",
        "Pick up changes made outside the editor",
        &[("Reload", Btn::Secondary, has, AppAction::ReloadStartPage)],
        actions,
    );
    action_row(
        ui,
        c,
        card.rows[2],
        "undo-change",
        "Undo last change",
        "Go back to the page as it was before your last change",
        &[("Undo", Btn::Secondary, has && data.can_undo, AppAction::UndoTheme)],
        actions,
    );
    let desc = match data.media {
        MediaStatus::Working(name) => format!("Optimising {name}…"),
        MediaStatus::Failed(why) => why.clone(),
        MediaStatus::Done(msg) => msg.clone(),
        MediaStatus::Idle => match data.wallpaper {
            Some(w) => format!(
                "{} \u{201c}{}\u{201d}{}",
                if w.kind == "video" { "Video" } else { "Image" },
                w.file,
                w.note.as_deref().map(|n| format!(" · {n}")).unwrap_or_default()
            ),
            None if has => "An image, GIF or video, resized and converted for you".to_string(),
            None => "Select a custom page first".to_string(),
        },
    };
    let working = matches!(data.media, MediaStatus::Working(_));
    let has_wall = data.wallpaper.is_some();
    action_row(
        ui,
        c,
        card.rows[3],
        "wallpaper",
        "Wallpaper",
        &desc,
        &[
            ("Remove", Btn::Secondary, has_wall, AppAction::RemoveWallpaper),
            ("Match top bar", Btn::Secondary, has_wall, AppAction::MatchTopBar),
            ("Choose…", Btn::Secondary, has && !working, AppAction::ChooseWallpaper),
        ],
        actions,
    );
    if working {
        ui.request_animation();
    }
    switch_row(
        ui,
        c,
        card.rows[4],
        &Switch {
            title: "Colour the top bar",
            desc: "Use this page's colours for the tabs and toolbar instead of your Appearance theme",
            id: "start-chrome-toggle",
            on: data.settings.start_page_chrome,
            action: AppAction::SetStartPageChrome(!data.settings.start_page_chrome),
            badge: None,
        },
        actions,
    );

    group(ui, c, "Effects and tools", "");
    let card = list_card(ui, c, &[ROW_H; 2], false);
    action_row(
        ui,
        c,
        card.rows[0],
        "effects",
        "Effects folder",
        "Drop a .js file in to add your own effect (see README.md)",
        &[("Open folder", Btn::Secondary, true, AppAction::OpenEffectsFolder)],
        actions,
    );
    let copied = state.copied_at.is_some_and(|t| t.elapsed() < FEEDBACK_FOR);
    if copied {
        ui.request_frame_after(FEEDBACK_FOR);
    }
    action_row(
        ui,
        c,
        card.rows[1],
        "agent-prompt",
        "Prompt for coding agents",
        "Paste it into your coding agent, then describe what to change",
        &[(if copied { "Copied!" } else { "Copy prompt" }, Btn::Secondary, true, AppAction::CopyAgentPrompt)],
        actions,
    );

    // Destructive actions, each confirmed with a second click.
    group(ui, c, "Danger zone", "");
    let card = list_card(ui, c, &[ROW_H; 2], false);
    ui.g.stroke_rect(card.rect, RADIUS, theme::danger().mul_alpha(0.45), 1.0);
    let rows = [
        (
            "reset-theme",
            "Reset page to starter",
            "Replace the selected page's files with the starter template",
            "Reset page",
            has,
            AppAction::ResetTheme,
        ),
        (
            "reset-all",
            "Reset all customization",
            "Drop every Start Page and top-bar change. Also Ctrl+Shift+Alt+R",
            "Reset all",
            true,
            AppAction::ResetCustomization,
        ),
    ];
    for ((key, title, desc, label, enabled, action), &y) in rows.into_iter().zip(&card.rows) {
        let (r, confirmed) = confirm_btn(ui, state, key.to_string(), c.right() - PAD_X, y + ROW_H / 2.0, label, enabled);
        if confirmed {
            actions.push(action);
        }
        row_text(ui, c.x + PAD_X, r.l - 16.0, y, ROW_H, title, desc, theme::text_dim());
    }
}

fn shortcuts_section(ui: &mut Ui, c: &mut Col) {
    for (heading, items) in SHORTCUTS {
        group(ui, c, heading, "");
        let card = list_card(ui, c, &vec![ROW_H_SM; items.len()], false);
        for ((what, alts), &y) in items.iter().zip(&card.rows) {
            let mid = y + ROW_H_SM / 2.0;
            let left = keycaps(ui, c.right() - PAD_X, mid, alts);
            let label = Rect::ltrb(c.x + PAD_X, y, left - 12.0, y + ROW_H_SM);
            ui.g.text_ex(label, what, 14.0, theme::text(), Align::Left, false, true);
        }
    }
}

fn about_section(ui: &mut Ui, c: &mut Col, data: &SettingsData<'_>, actions: &mut Vec<AppAction>) {
    // Opening About checks for updates once per window, as Chrome and Edge do.
    if matches!(data.update, UpdateStatus::Idle) {
        actions.push(AppAction::CheckForUpdates);
    }
    let head = 88.0;
    let info: [(&str, &str); 4] = [
        ("Rendering engine", "Microsoft Edge WebView2"),
        ("Ad blocking", "adblock-rust"),
        ("Interface", "Native Win32 · Direct2D"),
        ("License", "MPL-2.0"),
    ];
    let card = list_card(ui, c, &[head, ROW_H, ROW_H_SM, ROW_H_SM, ROW_H_SM, ROW_H_SM], false);

    let top = card.rows[0];
    let logo = Rect::xywh(c.x + PAD_X, top + (head - 48.0) / 2.0, 48.0, 48.0);
    icons::app_icon(&mut ui.g, logo);
    let tx = logo.r + 16.0;
    let tr = c.right() - PAD_X;
    let mid = top + head / 2.0;
    ui.g.text_ex(Rect::ltrb(tx, mid - 24.0, tr, mid), "Terse", 18.0, theme::text(), Align::Left, true, true);
    let version = format!("Version {}", env!("CARGO_PKG_VERSION"));
    ui.g.text_ex(Rect::ltrb(tx, mid, tr, mid + 20.0), &version, 13.0, theme::text_dim(), Align::Left, false, true);

    update_row(ui, c, card.rows[1], data.update, actions);

    for ((k, v), &y) in info.iter().zip(&card.rows[2..]) {
        let half = c.x + c.w * 0.45;
        ui.g.text_ex(Rect::ltrb(c.x + PAD_X, y, half, y + ROW_H_SM), k, 14.0, theme::text(), Align::Left, false, true);
        ui.g.text_ex(Rect::ltrb(half, y, tr, y + ROW_H_SM), v, 13.0, theme::text_dim(), Align::Right, false, true);
    }

    group(ui, c, "Notices & trademarks", "");
    let notices = [
        (
            "Microsoft Edge WebView2",
            "WebView2 Runtime is proprietary Microsoft software. Terse is not affiliated with or endorsed by Microsoft.",
        ),
        (
            "Tor network",
            "Tor is a trademark of The Tor Project, Inc. Terse is not affiliated with or endorsed by The Tor Project.",
        ),
        (
            "Open-source notices",
            "Terse is licensed under MPL-2.0. See LICENSE and THIRD_PARTY_NOTICES.md for full license details.",
        ),
    ];
    let ncard = list_card(ui, c, &[ROW_H; 3], false);
    for ((title, desc), &y) in notices.iter().zip(&ncard.rows) {
        row_text(ui, c.x + PAD_X, tr, y, ROW_H, title, desc, theme::text_dim());
    }
}

// ------------------------------------------------------------------ layout

/// Software update: what the last check found, with the next step on the right.
fn update_row(ui: &mut Ui, c: &Col, y: f32, status: &UpdateStatus, actions: &mut Vec<AppAction>) {
    let current = update::CURRENT;
    let mut badge_label = None;
    let mut desc_color = theme::text_dim();
    let mut progress = None;
    let (title, desc, buttons) = match status {
        UpdateStatus::Idle | UpdateStatus::Checking => (
            "Checking for updates\u{2026}",
            "Asking GitHub for the latest release".to_string(),
            vec![("Checking\u{2026}", Btn::Secondary, false, AppAction::CheckForUpdates)],
        ),
        UpdateStatus::UpToDate => (
            "Terse is up to date",
            format!("Version {current} is the latest release"),
            vec![("Check again", Btn::Secondary, true, AppAction::CheckForUpdates)],
        ),
        UpdateStatus::Available(r) => {
            badge_label = Some(format!("v{}", r.version));
            let (desc, label) = if r.can_install() {
                ("Terse will close, install it and open again".to_string(), "Update now")
            } else {
                ("Download the new version from GitHub".to_string(), "Download")
            };
            (
                "Update available",
                desc,
                vec![
                    ("Release notes", Btn::Secondary, true, AppAction::OpenReleasePage),
                    (label, Btn::Primary, true, AppAction::InstallUpdate),
                ],
            )
        }
        UpdateStatus::Downloading { release, received, total } => {
            badge_label = Some(format!("v{}", release.version));
            let desc = match total {
                Some(t) if *t > 0 => {
                    progress = Some((*received as f32 / *t as f32).clamp(0.0, 1.0));
                    format!("{} of {}", format_bytes(*received), format_bytes(*t))
                }
                _ => format_bytes(*received),
            };
            ("Downloading update", desc, vec![("Downloading\u{2026}", Btn::Primary, false, AppAction::InstallUpdate)])
        }
        UpdateStatus::Installing => (
            "Installing update",
            "Terse will open again when it's done".to_string(),
            Vec::new(),
        ),
        UpdateStatus::Failed { release, error } => {
            desc_color = theme::danger();
            let (title, retry) = match release {
                Some(_) => ("Couldn't install the update", AppAction::InstallUpdate),
                None => ("Couldn't check for updates", AppAction::CheckForUpdates),
            };
            (title, error.clone(), vec![("Try again", Btn::Secondary, true, retry)])
        }
    };

    let left = button_group(ui, "about-update", c.right() - PAD_X, y + ROW_H / 2.0, &buttons, actions);
    let (l, r) = (c.x + PAD_X, left - 16.0);
    row_text(ui, l, r, y, ROW_H, title, &desc, desc_color);
    if let Some(label) = &badge_label {
        title_badge(ui, l, y, ROW_H, title, true, label, theme::accent());
    }
    if let Some(p) = progress {
        // Slim bar along the bottom of the row.
        let bar = Rect::ltrb(l, y + ROW_H - 8.0, r, y + ROW_H - 5.0);
        ui.g.fill_rect(bar, 1.5, theme::divider());
        let eased = ui.anim(id_of("about-update-bar"), p, 0.14);
        ui.g.fill_rect(Rect::xywh(bar.l, bar.t, (bar.w() * eased).max(3.0), bar.h()), 1.5, theme::accent());
    }
}
/// Page title and description, closed by a hairline across the column.
fn page_header(ui: &mut Ui, c: &mut Col, title: &str, blurb: &str) {
    ui.g.text_ex(Rect::xywh(c.x, c.y, c.w, 36.0), title, 26.0, theme::text(), Align::Left, true, true);
    c.y += 36.0 + 4.0;
    if !blurb.is_empty() {
        ui.g.text_ex(Rect::xywh(c.x, c.y, c.w, 20.0), blurb, 14.0, theme::text_dim(), Align::Left, false, true);
        c.y += 20.0;
    }
    c.y += 24.0;
    let ly = c.y.round() + 0.5;
    ui.g.line(pt(c.x, ly), pt(c.right(), ly), theme::divider(), 1.0);
    c.y += 32.0;
}

/// Heading (and optional description) of a group of settings; leaves `c.y` where its card
/// starts. Returns the heading's line, for a note right-aligned beside it.
fn group(ui: &mut Ui, c: &mut Col, title: &str, desc: &str) -> Rect {
    if !c.first {
        c.y += GROUP_GAP;
    }
    c.first = false;
    let head = Rect::xywh(c.x, c.y, c.w, 22.0);
    ui.g.text_ex(head, title, 15.0, theme::text(), Align::Left, true, true);
    c.y += 22.0;
    if !desc.is_empty() {
        ui.g.text_ex(Rect::xywh(c.x, c.y + 2.0, c.w, 18.0), desc, 13.0, theme::text_dim(), Align::Left, false, true);
        c.y += 20.0;
    }
    c.y += 12.0;
    head
}

/// Card border: a little stronger than the page's hairlines so groups read as units.
pub(super) fn edge() -> Color {
    theme::text().mul_alpha(0.10)
}

/// Card footers and table headers: a step off the card, toward the page.
fn footer_bg() -> Color {
    theme::card().lerp(theme::page(), 0.55).lerp(theme::text(), 0.015)
}

pub(super) fn panel(ui: &mut Ui, r: Rect, border: Color) {
    ui.g.fill_rect(r, RADIUS, theme::card());
    ui.g.stroke_rect(r, RADIUS, border, 1.0);
}

/// A laid-out card: its rectangle, each row's top and the footer's top.
struct Card {
    rect: Rect,
    rows: Vec<f32>,
    footer: f32,
}

/// Draws a card of rows with the given heights (and a footer strip when `footer`), with
/// dividers between the rows, and moves `c.y` below it.
fn list_card(ui: &mut Ui, c: &mut Col, heights: &[f32], footer: bool) -> Card {
    c.first = false;
    let body: f32 = heights.iter().sum();
    let rect = Rect::xywh(c.x, c.y, c.w, body + if footer { FOOTER_H } else { 0.0 });
    panel(ui, rect, edge());
    let mut rows = Vec::with_capacity(heights.len());
    let mut y = rect.t;
    for (i, h) in heights.iter().enumerate() {
        if i > 0 {
            divider(ui, c, y);
        }
        rows.push(y);
        y += h;
    }
    if footer {
        paint_footer(ui, Rect::ltrb(rect.l, y, rect.r, rect.b));
    }
    c.y = rect.b;
    Card { rect, rows, footer: y }
}

/// Tinted strip along the bottom of a card, below a hairline.
fn paint_footer(ui: &mut Ui, r: Rect) {
    let inner = Rect::ltrb(r.l + 1.0, r.t, r.r - 1.0, r.b - 1.0);
    let bg = footer_bg();
    ui.g.fill_rect(inner, RADIUS - 1.0, bg);
    ui.g.fill_rect(Rect::ltrb(inner.l, inner.t, inner.r, inner.b - RADIUS), 0.0, bg);
    let y = r.t.round() + 0.5;
    ui.g.line(pt(r.l + 1.0, y), pt(r.r - 1.0, y), edge(), 1.0);
}

/// A footer's note on the left and its buttons on the right.
#[allow(clippy::too_many_arguments)]
fn footer(
    ui: &mut Ui,
    c: &Col,
    y: f32,
    key: &str,
    note: &str,
    buttons: &[(&str, Btn, bool, AppAction)],
    actions: &mut Vec<AppAction>,
) {
    let left = button_group(ui, key, c.right() - PAD_X, y + FOOTER_H / 2.0, buttons, actions);
    let r = Rect::ltrb(c.x + PAD_X, y, left - 16.0, y + FOOTER_H);
    ui.g.text_ex(r, note, 13.0, theme::text_dim(), Align::Left, false, true);
}

fn divider(ui: &mut Ui, c: &Col, y: f32) {
    let y = y.round() + 0.5;
    ui.g.line(pt(c.x + 1.0, y), pt(c.right() - 1.0, y), edge(), 1.0);
}

// ------------------------------------------------------------------ rows

/// Title (+ optional description) vertically centred in a row of height `h` at `y`.
#[allow(clippy::too_many_arguments)]
pub(super) fn row_text(ui: &mut Ui, l: f32, r: f32, y: f32, h: f32, title: &str, desc: &str, desc_color: Color) {
    if desc.is_empty() {
        ui.g.text_ex(Rect::ltrb(l, y, r, y + h), title, 14.0, theme::text(), Align::Left, false, true);
        return;
    }
    let mid = y + h / 2.0;
    ui.g.text_ex(Rect::ltrb(l, mid - 21.0, r, mid - 1.0), title, 14.0, theme::text(), Align::Left, false, true);
    ui.g.text_ex(Rect::ltrb(l, mid + 1.0, r, mid + 19.0), desc, 13.0, desc_color, Align::Left, false, true);
}

/// A badge just after a row's title (as laid out by [`row_text`]).
#[allow(clippy::too_many_arguments)]
pub(super) fn title_badge(ui: &mut Ui, l: f32, y: f32, h: f32, title: &str, has_desc: bool, label: &str, col: Color) {
    let mid = y + h / 2.0;
    let cy = if has_desc { mid - 11.0 } else { mid };
    let x = l + ui.g.measure(title, 14.0, false) + 8.0;
    badge(ui, x, cy, label, col);
}

/// Small tinted pill with a label, left edge at `x`, centred on `cy`.
pub(super) fn badge(ui: &mut Ui, x: f32, cy: f32, label: &str, col: Color) {
    let w = ui.g.measure(label, 11.5, true) + 14.0;
    let r = Rect::xywh(x, cy - 10.0, w, 20.0);
    ui.g.fill_rect(r, 10.0, col.mul_alpha(0.16));
    ui.g.text_ex(r, label, 11.5, col, Align::Center, true, false);
}

pub(super) fn restart_badge() -> (&'static str, Color) {
    ("Restart required", theme::warn())
}

/// One on/off row.
struct Switch {
    title: &'static str,
    desc: &'static str,
    id: &'static str,
    on: bool,
    action: AppAction,
    badge: Option<(&'static str, Color)>,
}

/// A row with a switch on the right; the whole row toggles it.
fn switch_row(ui: &mut Ui, c: &Col, y: f32, s: &Switch, actions: &mut Vec<AppAction>) {
    let row = Rect::xywh(c.x, y, c.w, ROW_H);
    let id = id_of((s.id, "row"));
    let resp = ui.interact(id, row);
    let (h, p) = ui.hover_press(id, &resp);
    if h > 0.0 {
        ui.g.fill_rect(row.shrink(4.0), 6.0, wash(h * 0.6, p));
    }
    // The row claims the press first, so the switch itself never reports a second click.
    let tl = c.right() - PAD_X - 36.0;
    let hit = toggle(ui, id_of(s.id), pt(tl, y + (ROW_H - 20.0) / 2.0), s.on);
    if resp.clicked || hit {
        actions.push(s.action.clone());
    }
    row_text(ui, c.x + PAD_X, tl - 24.0, y, ROW_H, s.title, s.desc, theme::text_dim());
    if let Some((label, col)) = s.badge {
        title_badge(ui, c.x + PAD_X, y, ROW_H, s.title, !s.desc.is_empty(), label, col);
    }
}

/// A row with a title and description on the left and buttons on the right.
#[allow(clippy::too_many_arguments)]
fn action_row(
    ui: &mut Ui,
    c: &Col,
    y: f32,
    key: &str,
    title: &str,
    desc: &str,
    buttons: &[(&str, Btn, bool, AppAction)],
    actions: &mut Vec<AppAction>,
) {
    let left = button_group(ui, key, c.right() - PAD_X, y + ROW_H / 2.0, buttons, actions);
    row_text(ui, c.x + PAD_X, left - 16.0, y, ROW_H, title, desc, theme::text_dim());
}

/// A selectable row with a radio indicator on the right; returns true when clicked.
fn choice_row(ui: &mut Ui, id: u64, row: Rect, on: bool) -> bool {
    let resp = ui.interact(id, row);
    let (h, p) = ui.hover_press(id, &resp);
    if h > 0.0 {
        ui.g.fill_rect(row.shrink(4.0), 6.0, wash(h * 0.6, p));
    }
    let t = ui.anim(id ^ 0x3, on as u8 as f32, 0.12);
    radio(ui, pt(row.r - PAD_X - 9.0, row.center().y), t);
    resp.clicked
}

/// Radio indicator; `t` is how selected it is (0..=1, animated).
fn radio(ui: &mut Ui, c: Pt, t: f32) {
    if t < 1.0 {
        ui.g.stroke_circle(c, 9.0, theme::text_faint().mul_alpha(1.0 - t), 1.5);
    }
    if t > 0.0 {
        ui.g.fill_circle(c, 9.0, theme::accent_strong().mul_alpha(t));
        ui.g.fill_circle(c, 3.5 * t, Color::WHITE);
    }
}

// ------------------------------------------------------------------ buttons

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Btn {
    /// Bordered and neutral: most actions.
    Secondary,
    /// Filled with the accent: the one action a card is about.
    Primary,
    /// Red outline: removes or resets something.
    Danger,
}

/// A button sized to its label, right edge at `right`, centred on `cy`. Returns its rectangle
/// and whether it was clicked.
pub(super) fn btn(ui: &mut Ui, id: u64, right: f32, cy: f32, label: &str, kind: Btn, enabled: bool) -> (Rect, bool) {
    let bold = kind == Btn::Primary;
    let w = (ui.g.measure(label, 13.0, bold) + 28.0).max(72.0).round();
    let r = Rect::xywh(right - w, cy - BTN_H / 2.0, w, BTN_H);
    let resp = if enabled { ui.interact(id, r) } else { Resp::default() };
    let (h, p) = ui.hover_press(id, &resp);
    let radius = 6.0;
    match kind {
        Btn::Primary => {
            let base = theme::accent_strong();
            let fill = if enabled {
                base.lerp(Color::WHITE, 0.12 * h).lerp(Color::rgb(0, 0, 0), 0.15 * p)
            } else {
                base.mul_alpha(0.35)
            };
            ui.g.fill_rect(r, radius, fill);
            let col = if enabled { Color::WHITE } else { Color::WHITE.mul_alpha(0.6) };
            ui.g.text_ex(r, label, 13.0, col, Align::Center, true, true);
        }
        Btn::Secondary => {
            ui.g.fill_rect(r, radius, theme::card());
            if h > 0.0 {
                ui.g.fill_rect(r, radius, wash(h, p));
            }
            ui.g.stroke_rect(r, radius, theme::border(), 1.0);
            let col = if enabled { theme::text() } else { theme::text_faint() };
            ui.g.text_ex(r, label, 13.0, col, Align::Center, false, true);
        }
        Btn::Danger => {
            let d = theme::danger();
            ui.g.fill_rect(r, radius, theme::card());
            if h > 0.0 {
                ui.g.fill_rect(r, radius, d.mul_alpha(0.12 * h + 0.10 * p));
            }
            ui.g.stroke_rect(r, radius, d.mul_alpha(if enabled { 0.55 } else { 0.25 }), 1.0);
            let col = if enabled { d } else { d.mul_alpha(0.45) };
            ui.g.text_ex(r, label, 13.0, col, Align::Center, false, true);
        }
    }
    (r, resp.clicked)
}

/// Buttons laid out right to left from `right` in reading order, centred on `cy`. Returns the
/// left edge of the leftmost one (`right` when there are none).
fn button_group(
    ui: &mut Ui,
    key: &str,
    right: f32,
    cy: f32,
    buttons: &[(&str, Btn, bool, AppAction)],
    actions: &mut Vec<AppAction>,
) -> f32 {
    let mut x = right;
    for (i, (label, kind, enabled, action)) in buttons.iter().enumerate().rev() {
        let (r, hit) = btn(ui, id_of((key, i)), x, cy, label, *kind, *enabled);
        if hit {
            actions.push(action.clone());
        }
        x = r.l - 8.0;
    }
    if buttons.is_empty() { right } else { x + 8.0 }
}

/// A danger button that asks for a second click within a few seconds. Returns its rectangle
/// and whether the action was confirmed this frame.
fn confirm_btn(
    ui: &mut Ui,
    state: &mut SettingsState,
    key: String,
    right: f32,
    cy: f32,
    label: &str,
    enabled: bool,
) -> (Rect, bool) {
    let confirming = state.confirm.as_ref().is_some_and(|(k, _)| *k == key);
    let shown = if confirming { "Click to confirm" } else { label };
    let (r, hit) = btn(ui, id_of(("confirm", key.as_str())), right, cy, shown, Btn::Danger, enabled);
    if confirming {
        ui.request_frame_after(CONFIRM_FOR);
    }
    if !hit {
        return (r, false);
    }
    if confirming {
        state.confirm = None;
        (r, true)
    } else {
        state.confirm = Some((key, Instant::now()));
        (r, false)
    }
}

/// Draws key combinations right-aligned at `right`, centred on `mid`; returns the left edge.
fn keycaps(ui: &mut Ui, right: f32, mid: f32, alts: &[&[&str]]) -> f32 {
    let mut x = right;
    for (ai, keys) in alts.iter().enumerate().rev() {
        for key in keys.iter().rev() {
            let w = (ui.g.measure(key, 12.0, true) + 16.0).max(26.0);
            let r = Rect::xywh(x - w, mid - 13.0, w, 24.0);
            ui.g.fill_rect(r.translate(0.0, 2.0), 6.0, theme::keycap_edge());
            ui.g.fill_rect(r, 6.0, theme::keycap());
            ui.g.stroke_rect(r, 6.0, theme::border(), 1.0);
            ui.g.text_ex(r, key, 12.0, theme::text(), Align::Center, true, false);
            x = r.l - 4.0;
        }
        if ai > 0 {
            let w = 24.0;
            let r = Rect::xywh(x - w, mid - 12.0, w, 24.0);
            ui.g.text_ex(r, "or", 12.0, theme::text_faint(), Align::Center, false, false);
            x = r.l - 4.0;
        }
    }
    x
}

/// 1234567 -> "1,234,567".
pub(super) fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::thousands;

    #[test]
    fn groups_digits() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(1234567), "1,234,567");
    }
}
