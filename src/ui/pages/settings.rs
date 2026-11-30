//! Settings page (terse://settings), drawn natively in the tab's content area.
//!
//! Laid out like modern browser / SaaS settings: a fixed sidebar of categories on the left
//! (collapsing to an icon rail when the window is narrow) and the selected category in a
//! centred, scrollable column on the right.

use super::kit;
use crate::platform::gfx::{Align, Color, Gfx, Pt, Rect, pt};
use crate::model::blocklog::{BlockEntry, BlockKind, BlockLog, MAX_ENTRIES};
use crate::model::datetime::clock24;
use crate::model::omnibox::host_of;
use crate::model::settings::{AppSettings, EngineFlags, MAX_SHORTCUTS, SearchEngine, ThemeId};
use crate::model::storage;
use crate::model::themes::Wallpaper;
use std::time::Instant;
use crate::model::tab::{CUSTOMIZE_URL, DIAGNOSTICS_URL, PRIVACY_URL};
use crate::app::actions::AppAction;
use crate::engine::favicon::FaviconCache;
use crate::ui::widgets::{button, toggle, wash};
use crate::ui::{Ui, icons, id_of, theme};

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
    /// What the shield stopped this session (Privacy and security > Activity).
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Section {
    #[default]
    Search,
    Appearance,
    Privacy,
    Startup,
    NewTab,
    /// Start Page themes, the user's effects and top-bar colours.
    Customize,
    /// Not a pane: opens the History page in its own tab.
    History,
    /// Not a pane: opens the Downloads page in its own tab.
    Downloads,
    /// Opt-in engine features: casting and GPU rasterization.
    System,
    /// Opt-in logging switches and where log files go.
    Diagnostics,
    Shortcuts,
    About,
}

impl Section {
    const ALL: [Section; 12] = [
        Section::Search,
        Section::Appearance,
        Section::Privacy,
        Section::Startup,
        Section::NewTab,
        Section::Customize,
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
            Section::Startup => "On startup",
            Section::NewTab => "New tab page",
            Section::Customize => "Customize",
            Section::History => "History",
            Section::Downloads => "Downloads",
            Section::System => "System",
            Section::Diagnostics => "Diagnostics",
            Section::Shortcuts => "Keyboard shortcuts",
            Section::About => "About Terse",
        }
    }
    fn blurb(self) -> &'static str {
        match self {
            Section::Search => "Used for searches typed in the address bar and on the New Tab page.",
            Section::Appearance => "Pick a colour theme for Terse and how websites are shown.",
            Section::Privacy => "Block ads and trackers, and see what was stopped.",
            Section::Startup => "Choose what Terse shows when it starts.",
            Section::NewTab => "Choose the sites shown on the New Tab page.",
            Section::Customize => "Make the New Tab page and the top bar your own.",
            Section::System => "Optional engine features. Off by default; changes apply after you restart Terse.",
            Section::Diagnostics => "Off by default. While a switch is off, nothing is measured, collected or written.",
            Section::History => "",
            Section::Downloads => "",
            Section::Shortcuts => "Keys you can press anywhere in Terse.",
            Section::About => "A small browser built for speed and quiet.",
        }
    }
    /// First item of a new sidebar group (a divider is drawn above it).
    fn starts_group(self) -> bool {
        matches!(self, Section::Shortcuts | Section::About)
    }

    /// Sidebar entries that open their own tab instead of showing a pane here.
    fn opens_tab(self) -> Option<AppAction> {
        match self {
            Section::History => Some(AppAction::OpenHistory),
            Section::Downloads => Some(AppAction::OpenDownloads),
            _ => None,
        }
    }
    fn icon(self, g: &mut Gfx, c: Pt, col: Color) {
        let s = 18.0;
        match self {
            Section::Search => icons::search(g, c, s, col),
            Section::Appearance => icons::palette(g, c, s, col),
            Section::Privacy => icons::shield(g, c, s, col, false),
            Section::Startup => icons::power(g, c, s, col),
            Section::NewTab => icons::grid(g, c, s, col),
            Section::Customize => icons::pencil(g, c, s, col),
            Section::History => icons::clock(g, c, s, col),
            Section::Downloads => icons::download(g, c, s, col),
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
    /// Customize: theme whose Delete button asked to be confirmed, and when.
    confirm_delete: Option<(String, Instant)>,
    /// Customize: when the agent prompt was last copied ("Copied!" feedback).
    copied_at: Option<Instant>,
}

impl SettingsState {
    pub fn mark_copied(&mut self) {
        self.copied_at = Some(Instant::now());
    }

    /// Show the section a deep link names (terse://settings/privacy, .../diagnostics), from the top.
    pub fn deep_link(&mut self, url: &str) {
        self.section = match url {
            PRIVACY_URL => Section::Privacy,
            DIAGNOSTICS_URL => Section::Diagnostics,
            CUSTOMIZE_URL => Section::Customize,
            _ => return,
        };
        self.scroll = 0.0;
    }
}

/// (action, alternatives); each alternative is a key combination drawn as keycaps.
const SHORTCUTS: &[(&str, &[&[&str]])] = &[
    ("New tab", &[&["Ctrl", "T"]]),
    ("Close tab", &[&["Ctrl", "W"]]),
    ("Reopen closed tab", &[&["Ctrl", "Shift", "T"]]),
    ("Focus address bar", &[&["Ctrl", "L"], &["F6"]]),
    ("Next tab", &[&["Ctrl", "Tab"]]),
    ("Previous tab", &[&["Ctrl", "Shift", "Tab"]]),
    ("Go to tab 1–9", &[&["Ctrl", "1–9"]]),
    ("Reload", &[&["Ctrl", "R"], &["F5"]]),
    ("Back", &[&["Alt", "←"]]),
    ("Forward", &[&["Alt", "→"]]),
    ("Find in page", &[&["Ctrl", "F"]]),
    ("Zoom in / out", &[&["Ctrl", "+"], &["Ctrl", "−"]]),
    ("Full screen", &[&["F11"]]),
    ("History", &[&["Ctrl", "H"]]),
    ("Downloads", &[&["Ctrl", "J"]]),
    ("Developer tools", &[&["F12"]]),
];

const SIDEBAR_W: f32 = 260.0;
const RAIL_W: f32 = 68.0;
/// Below this content width the sidebar collapses to an icon rail.
const COMPACT_BELOW: f32 = 800.0;
const NAV_H: f32 = 40.0;
const CONTENT_MAX: f32 = 720.0;
const TOP_PAD: f32 = 36.0;
const ROW_H: f32 = 64.0;
const PAD_X: f32 = 20.0;
const RADIUS: f32 = 12.0;

// Activity log table.
const LOG_HEAD_H: f32 = 36.0;
const LOG_ROW_H: f32 = 40.0;
const TIME_W: f32 = 80.0;
const KIND_W: f32 = 108.0;
const PAGE_W: f32 = 168.0;
/// Below this column width the "Page" column is dropped.
const PAGE_MIN_W: f32 = 600.0;

/// Left edge, width and running y of the content column.
struct Col {
    x: f32,
    w: f32,
    y: f32,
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

    let col_w = (pane.w() - 64.0).clamp(280.0, CONTENT_MAX);
    let mut c = Col {
        x: pane.l + ((pane.w() - col_w) / 2.0).max(16.0),
        w: col_w,
        y: pane.t + TOP_PAD - state.scroll,
    };
    let top = c.y;

    ui.g.push_clip(pane);
    let sec = state.section;
    ui.g.text_ex(Rect::xywh(c.x, c.y, c.w, 34.0), sec.title(), 24.0, theme::text(), Align::Left, true, true);
    c.y += 34.0 + 2.0;
    ui.g.text_ex(Rect::xywh(c.x, c.y, c.w, 20.0), sec.blurb(), 13.5, theme::text_dim(), Align::Left, false, true);
    c.y += 20.0 + 24.0;

    match sec {
        Section::Search => search_section(ui, &mut c, &data, favicons, actions),
        Section::Appearance => appearance_section(ui, &mut c, &data, actions),
        Section::Privacy => privacy_section(ui, &mut c, pane, state, &data, actions),
        Section::Startup => startup_section(ui, &mut c, &data, actions),
        Section::NewTab => newtab_section(ui, &mut c, &data, favicons, actions),
        Section::Customize => customize_section(ui, &mut c, state, &data, actions),
        Section::Shortcuts => shortcuts_section(ui, &mut c),
        Section::About => about_section(ui, &mut c),
        Section::System => system_section(ui, &mut c, &data, actions),
        Section::Diagnostics => diagnostics_section(ui, &mut c, state, &data, actions),
        Section::History | Section::Downloads => {}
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
    let logo_x = if compact { side.l + (side.w() - 36.0) / 2.0 } else { side.l + 24.0 };
    let logo = Rect::xywh(logo_x, side.t + 20.0, 36.0, 36.0);
    icons::gear(&mut ui.g, logo.center(), 24.0, theme::accent());
    if !compact {
        ui.g.text_ex(
            Rect::ltrb(logo.r + 12.0, logo.t, side.r - 16.0, logo.b),
            "Settings",
            20.0,
            theme::text(),
            Align::Left,
            true,
            true,
        );
    }

    let mut y = logo.b + 24.0;
    for sec in Section::ALL {
        if sec.starts_group() {
            let ly = (y + 8.0).round() + 0.5;
            ui.g.line(pt(side.l + 16.0, ly), pt(side.r - 16.0, ly), theme::divider(), 1.0);
            y += 17.0;
        }
        let r = if compact {
            Rect::xywh(side.l + (side.w() - 44.0) / 2.0, y, 44.0, NAV_H)
        } else {
            Rect::xywh(side.l + 12.0, y, side.w() - 24.0, NAV_H)
        };
        let id = id_of(("settings-nav", sec as u8));
        let resp = ui.interact(id, r);
        let (h, p) = ui.hover_press(id, &resp);
        let on = state.section == sec;
        if on {
            ui.g.fill_rect(r, 10.0, theme::selected());
        } else if h > 0.0 {
            ui.g.fill_rect(r, 10.0, wash(h, p));
        }
        let col = if on { theme::accent() } else { theme::icon().lerp(theme::text(), h) };
        let icon_at = if compact { r.center() } else { pt(r.l + 22.0, r.center().y) };
        sec.icon(&mut ui.g, icon_at, col);
        if !compact {
            let text_col = if on { theme::accent() } else { theme::text() };
            let label = Rect::ltrb(r.l + 44.0, r.t, r.r - 8.0, r.b);
            ui.g.text_ex(label, sec.title(), 13.5, text_col, Align::Left, on, true);
        }
        if resp.clicked && let Some(action) = sec.opens_tab() {
            actions.push(action);
        } else if resp.clicked && !on {
            state.section = sec;
            state.scroll = 0.0;
        }
        y += NAV_H + 4.0;
    }

    let x = side.r.round() - 0.5;
    ui.g.line(pt(x, side.t), pt(x, side.b), theme::divider(), 1.0);
}

// ----------------------------------------------------------------- sections

fn search_section(
    ui: &mut Ui,
    c: &mut Col,
    data: &SettingsData<'_>,
    favicons: &mut FaviconCache,
    actions: &mut Vec<AppAction>,
) {
    let h = 56.0;
    let engines = SearchEngine::ALL;
    card(ui, c, engines.len() as f32 * h);
    for (i, e) in engines.into_iter().enumerate() {
        let row = Rect::xywh(c.x, c.y + i as f32 * h, c.w, h);
        if i > 0 {
            divider(ui, c, row.t);
        }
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
        let l = c.x + PAD_X + 42.0;
        row_text(ui, l, c.right() - PAD_X - 40.0, row.t, h, e.name(), e.domain(), theme::text_dim());
    }
    c.y += engines.len() as f32 * h;
}

fn appearance_section(ui: &mut Ui, c: &mut Col, data: &SettingsData<'_>, actions: &mut Vec<AppAction>) {
    let h = 56.0;
    let themes = ThemeId::ALL;
    card(ui, c, themes.len() as f32 * h);
    for (i, t) in themes.into_iter().enumerate() {
        let row = Rect::xywh(c.x, c.y + i as f32 * h, c.w, h);
        if i > 0 {
            divider(ui, c, row.t);
        }
        let on = t == data.settings.theme;
        if choice_row(ui, id_of(("theme", i)), row, on) && !on {
            actions.push(AppAction::SetTheme(t));
        }
        swatch(ui, Rect::xywh(c.x + PAD_X, row.t + (h - 30.0) / 2.0, 46.0, 30.0), theme::preview(t));
        let desc = match t {
            ThemeId::System => "Match Windows light or dark mode",
            ThemeId::Light => "Bright, like Chrome and Edge",
            ThemeId::Dark => "Neutral dark, like Chrome and Edge",
            ThemeId::CatppuccinMocha => "Soft pastel on deep purple-grey",
            ThemeId::Nord => "Cool, muted arctic blues",
            ThemeId::TokyoNight => "Deep blue with neon accents",
            ThemeId::Gruvbox => "Warm retro browns and amber",
            ThemeId::RosePine => "Quiet, low-contrast rose and iris",
            ThemeId::Dracula => "High-contrast purple and pink",
        };
        row_text(ui, c.x + PAD_X + 60.0, c.right() - PAD_X - 40.0, row.t, h, t.name(), desc, theme::text_dim());
    }
    c.y += themes.len() as f32 * h;

    group_label(ui, c, "Websites");
    let on = data.settings.force_dark_pages;
    let card_y = c.y;
    card(ui, c, ROW_H);
    row_text(
        ui,
        c.x + PAD_X,
        c.right() - PAD_X - 56.0,
        card_y,
        ROW_H,
        "Darken websites",
        "Render sites that have no dark theme of their own in dark colours",
        theme::text_dim(),
    );
    if toggle(
        ui,
        id_of("force-dark-toggle"),
        pt(c.right() - PAD_X - 36.0, card_y + (ROW_H - 20.0) / 2.0),
        on,
    ) {
        actions.push(AppAction::SetForceDarkPages(!on));
    }
    c.y += ROW_H;
}

/// Miniature browser window painted in a theme's colours.
fn swatch(ui: &mut Ui, r: Rect, p: &theme::Palette) {
    ui.g.fill_rect(r, 6.0, p.frame);
    let body = Rect::ltrb(r.l + 3.0, r.t + 9.0, r.r - 3.0, r.b - 3.0);
    ui.g.fill_rect(body, 3.0, p.page);
    ui.g.fill_rect(Rect::ltrb(body.l, body.t, body.r, body.t + 6.0), 0.0, p.toolbar);
    ui.g.fill_circle(pt(body.r - 7.0, body.b - 6.0), 3.0, p.accent);
    ui.g.stroke_rect(r, 6.0, p.border, 1.0);
}

fn privacy_section(
    ui: &mut Ui,
    c: &mut Col,
    pane: Rect,
    state: &mut SettingsState,
    data: &SettingsData<'_>,
    actions: &mut Vec<AppAction>,
) {
    let s = data.settings;
    let text_r = c.right() - PAD_X - 110.0;
    let toggle_at = |c: &Col, y: f32| pt(c.right() - PAD_X - 36.0, y + (ROW_H - 20.0) / 2.0);

    // Protection: the switch and the lists behind it.
    let card_y = c.y;
    card(ui, c, ROW_H * 2.0);
    row_text(ui, c.x + PAD_X, text_r, card_y, ROW_H, "Block ads and trackers", "Applies to every site you visit", theme::text_dim());
    if toggle(ui, id_of("adblock-toggle"), toggle_at(c, card_y), s.adblock_enabled) {
        actions.push(AppAction::ToggleAdblock);
    }
    let row2 = card_y + ROW_H;
    divider(ui, c, row2);
    let rules = thousands(data.rule_count);
    let (status, color) = match data.filter_status {
        FilterStatus::Idle => (format!("{rules} rules from EasyList, EasyPrivacy and uBlock"), theme::text_dim()),
        FilterStatus::Updating => ("Downloading…".to_string(), theme::text_dim()),
        FilterStatus::Updated => (format!("Up to date · {rules} rules"), theme::success()),
        FilterStatus::Failed(e) => (format!("Update failed: {e}"), theme::danger()),
    };
    row_text(ui, c.x + PAD_X, text_r, row2, ROW_H, "Filter lists", &status, color);
    let busy = matches!(data.filter_status, FilterStatus::Updating);
    let btn = Rect::xywh(c.right() - PAD_X - 92.0, row2 + (ROW_H - 32.0) / 2.0, 92.0, 32.0);
    if button(ui, id_of("update-lists"), btn, if busy { "Updating…" } else { "Update" }, !busy) {
        actions.push(AppAction::UpdateFilterLists);
    }
    c.y += ROW_H * 2.0;

    group_label(ui, c, "Autofill and passwords");
    switch_card(
        ui,
        c,
        &[
            Switch {
                title: "Offer to save passwords",
                desc: "Keep off if you use a password manager",
                id: "passwords-toggle",
                on: s.save_passwords,
                action: AppAction::SetSavePasswords(!s.save_passwords),
            },
            Switch {
                title: "Fill in forms automatically",
                desc: "Addresses and other details you've typed before",
                id: "autofill-toggle",
                on: s.autofill_forms,
                action: AppAction::SetAutofillForms(!s.autofill_forms),
            },
        ],
        actions,
    );

    group_label(ui, c, "Preloading");
    let pending = s.preload_pages != data.engine_at_boot.preload_pages;
    switch_card(
        ui,
        c,
        &[Switch {
            title: "Preload pages",
            desc: if pending {
                "Restart Terse to apply"
            } else {
                "Load pages a site expects you to open next. Uses more memory and data"
            },
            id: "preload-toggle",
            on: s.preload_pages,
            action: AppAction::SetPreloadPages(!s.preload_pages),
        }],
        actions,
    );

    activity_log(ui, c, pane, state, data, actions);
}

fn system_section(ui: &mut Ui, c: &mut Col, data: &SettingsData<'_>, actions: &mut Vec<AppAction>) {
    let s = data.settings;
    let boot = data.engine_at_boot;
    let desc = |pending: bool, text: &'static str| if pending { "Restart Terse to apply" } else { text };
    switch_card(
        ui,
        c,
        &[
            Switch {
                title: "Cast to devices",
                desc: desc(
                    s.casting != boot.casting,
                    "Lets sites find Chromecast and smart TVs on your network",
                ),
                id: "casting-toggle",
                on: s.casting,
                action: AppAction::SetCasting(!s.casting),
            },
            Switch {
                title: "GPU rasterization",
                desc: desc(
                    s.gpu_rasterization != boot.gpu_rasterization,
                    "Draw pages on the graphics card. Uses more GPU memory",
                ),
                id: "gpu-raster-toggle",
                on: s.gpu_rasterization,
                action: AppAction::SetGpuRasterization(!s.gpu_rasterization),
            },
        ],
        actions,
    );
}

/// One on/off row in a [`switch_card`].
struct Switch {
    title: &'static str,
    desc: &'static str,
    id: &'static str,
    on: bool,
    action: AppAction,
}

/// A card of on/off rows; pushes a row's action when its switch is clicked.
fn switch_card(ui: &mut Ui, c: &mut Col, rows: &[Switch], actions: &mut Vec<AppAction>) {
    let text_r = c.right() - PAD_X - 110.0;
    let card_y = c.y;
    card(ui, c, ROW_H * rows.len() as f32);
    for (i, row) in rows.iter().enumerate() {
        let y = card_y + i as f32 * ROW_H;
        if i > 0 {
            divider(ui, c, y);
        }
        row_text(ui, c.x + PAD_X, text_r, y, ROW_H, row.title, row.desc, theme::text_dim());
        if toggle(ui, id_of(row.id), pt(c.right() - PAD_X - 36.0, y + (ROW_H - 20.0) / 2.0), row.on) {
            actions.push(row.action.clone());
        }
    }
    c.y += ROW_H * rows.len() as f32;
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

    // Heading, with the session total on the right.
    c.y += 28.0;
    let head = Rect::xywh(c.x + 4.0, c.y, c.w - 4.0, 20.0);
    ui.g.text_ex(head, "Activity", 13.0, theme::text_dim(), Align::Left, true, false);
    let total = match data.blocked_total {
        0 => "Nothing stopped yet".to_string(),
        n => format!("{} stopped this session", thousands(n)),
    };
    ui.g.text_ex(head, &total, 12.5, theme::text_faint(), Align::Right, false, true);
    c.y += 20.0 + 10.0;

    kit::search_field(
        ui,
        id_of("log-search"),
        Rect::xywh(c.x, c.y, c.w, 38.0),
        &mut state.log_query,
        "Filter by domain or page",
    );
    c.y += 38.0 + 12.0;

    // Kind filters with counts (kinds that never happened are left out), Clear on the right.
    let clear_w = 76.0;
    let mut chips = vec![(format!("All  {}", log.len()), state.log_filter.is_none())];
    let mut targets = vec![None];
    for kind in BlockKind::ALL {
        let n = log.count(kind);
        if n > 0 || state.log_filter == Some(kind) {
            chips.push((format!("{}  {n}", kind.label()), state.log_filter == Some(kind)));
            targets.push(Some(kind));
        }
    }
    let (chips_b, hit) = kit::chip_row(ui, "log-filter", c.x, c.y, c.w - clear_w - 12.0, &chips);
    if let Some(i) = hit {
        state.log_filter = targets[i];
    }
    let clear = Rect::xywh(c.right() - clear_w, c.y, clear_w, 32.0);
    if button(ui, id_of("log-clear"), clear, "Clear", !log.is_empty()) {
        actions.push(AppAction::ClearBlockLog);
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
    let table = Rect::xywh(c.x, c.y, c.w, LOG_HEAD_H + body_h);
    panel(ui, table);
    let cols = LogCols::new(table, show_page);

    let (t, b) = (table.t, table.t + LOG_HEAD_H);
    let mut head = |l: f32, r: f32, s: &str| {
        ui.g.text_ex(Rect::ltrb(l, t, r, b), s, 12.0, theme::text_faint(), Align::Left, false, true);
    };
    head(cols.time, cols.kind, "Time");
    head(cols.kind, cols.request, "Status");
    head(cols.request, cols.request_r, "Request");
    if show_page {
        head(cols.page, cols.right, "Page");
    }
    let body = Rect::ltrb(table.l, b, table.r, table.b);
    let ly = b.round() + 0.5;
    ui.g.line(pt(table.l, ly), pt(table.r, ly), theme::divider(), 1.0);

    if shown.is_empty() {
        let (title, note) = if !data.settings.adblock_enabled && log.is_empty() {
            ("Blocking is off", "Turn on Block ads and trackers to start.")
        } else if log.is_empty() {
            ("Nothing blocked yet", "Ads, trackers and popups appear here as pages load.")
        } else if !needle.is_empty() {
            ("No matches", "Nothing in the log matches your search.")
        } else {
            ("Nothing of this kind", "Choose another filter.")
        };
        let mid = body.center().y;
        ui.g.text_ex(Rect::ltrb(body.l, mid - 20.0, body.r, mid), title, 14.0, theme::text(), Align::Center, false, true);
        ui.g.text_ex(Rect::ltrb(body.l, mid, body.r, mid + 20.0), note, 12.5, theme::text_dim(), Align::Center, false, true);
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
    c.y = table.b + 10.0;

    let note = format!("Kept in memory for this session only, up to the latest {} entries.", thousands(MAX_ENTRIES as u64));
    ui.g.text_ex(Rect::xywh(c.x + 4.0, c.y, c.w - 4.0, 18.0), &note, 12.0, theme::text_faint(), Align::Left, false, true);
    c.y += 18.0;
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
    let text_r = c.right() - PAD_X - 110.0;

    // Logging switches.
    let card_y = c.y;
    card(ui, c, ROW_H * 2.0);
    let switches = [
        (
            "Write a diagnostics log",
            "Records blocking decisions in telemetry.log",
            "telemetry-toggle",
            data.telemetry,
            AppAction::SetTelemetry(!data.telemetry),
        ),
        (
            "Record slow frames",
            "Records interface stalls over 4 ms in perf.log",
            "perf-toggle",
            data.perf_log,
            AppAction::SetPerfLog(!data.perf_log),
        ),
    ];
    for (i, (title, desc, id, on, action)) in switches.into_iter().enumerate() {
        let y = card_y + i as f32 * ROW_H;
        if i > 0 {
            divider(ui, c, y);
        }
        row_text(ui, c.x + PAD_X, text_r, y, ROW_H, title, desc, theme::text_dim());
        if toggle(ui, id_of(id), pt(c.right() - PAD_X - 36.0, y + (ROW_H - 20.0) / 2.0), on) {
            actions.push(action);
        }
    }
    c.y += ROW_H * 2.0;

    // Blocked requests are listed under Privacy and security.
    group_label(ui, c, "Activity");
    let card_y = c.y;
    card(ui, c, ROW_H);
    let desc = match data.log.len() {
        0 => "Nothing stopped yet this session".to_string(),
        1 => "1 request in this session's log".to_string(),
        n => format!("{} requests in this session's log", thousands(n as u64)),
    };
    row_text(ui, c.x + PAD_X, text_r, card_y, ROW_H, "Blocked requests", &desc, theme::text_dim());
    let btn = Rect::xywh(c.right() - PAD_X - 92.0, card_y + (ROW_H - 32.0) / 2.0, 92.0, 32.0);
    if button(ui, id_of("view-log"), btn, "View log", true) {
        state.section = Section::Privacy;
        state.scroll = 0.0;
    }
    c.y += ROW_H;

    // Where files go.
    group_label(ui, c, "Log files");
    let card_y = c.y;
    card(ui, c, ROW_H);
    let dir = state
        .logs_dir
        .get_or_insert_with(|| storage::logs_dir().display().to_string());
    row_text(ui, c.x + PAD_X, c.right() - PAD_X, card_y, ROW_H, "Saved to", dir, theme::text_dim());
    c.y += ROW_H;
}
fn startup_section(ui: &mut Ui, c: &mut Col, data: &SettingsData<'_>, actions: &mut Vec<AppAction>) {
    let options = [
        (false, "Open the New Tab page", "Start with a single, fresh tab"),
        (true, "Continue where you left off", "Reopen the tabs you had open last time"),
    ];
    card(ui, c, options.len() as f32 * ROW_H);
    for (i, (restore, title, desc)) in options.into_iter().enumerate() {
        let row = Rect::xywh(c.x, c.y + i as f32 * ROW_H, c.w, ROW_H);
        if i > 0 {
            divider(ui, c, row.t);
        }
        let on = data.settings.restore_session == restore;
        if choice_row(ui, id_of(("startup", i)), row, on) && !on {
            actions.push(AppAction::SetRestoreSession(restore));
        }
        row_text(ui, c.x + PAD_X, c.right() - PAD_X - 40.0, row.t, ROW_H, title, desc, theme::text_dim());
    }
    c.y += options.len() as f32 * ROW_H;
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
    let card_y = c.y;
    card(ui, c, ROW_H * 2.0);
    let text_r = c.right() - PAD_X - 110.0;
    row_text(
        ui,
        c.x + PAD_X,
        text_r,
        card_y,
        ROW_H,
        "Show recently visited sites",
        "Your most visited sites appear below the search box",
        theme::text_dim(),
    );
    if toggle(
        ui,
        id_of("recent-toggle"),
        pt(c.right() - PAD_X - 36.0, card_y + (ROW_H - 20.0) / 2.0),
        s.show_recent_sites,
    ) {
        actions.push(AppAction::SetShowRecentSites(!s.show_recent_sites));
    }
    let row2 = card_y + ROW_H;
    divider(ui, c, row2);
    let desc = match n {
        0 => "No sites remembered yet".to_string(),
        1 => "1 site remembered from your browsing".to_string(),
        n => format!("{n} sites remembered from your browsing"),
    };
    row_text(ui, c.x + PAD_X, text_r, row2, ROW_H, "Browsing history for this page", &desc, theme::text_dim());
    let btn = Rect::xywh(c.right() - PAD_X - 92.0, row2 + (ROW_H - 32.0) / 2.0, 92.0, 32.0);
    if button(ui, id_of("clear-sites"), btn, "Clear", n > 0) {
        actions.push(AppAction::ClearTopSites);
    }
    c.y += ROW_H * 2.0;

    // Pinned shortcuts.
    group_label(ui, c, "Shortcuts");
    let count = s.shortcuts.len();
    card(ui, c, (count + 1) as f32 * ROW_H);
    for (i, site) in s.shortcuts.iter().enumerate() {
        let y = c.y + i as f32 * ROW_H;
        if i > 0 {
            divider(ui, c, y);
        }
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
        row_text(ui, c.x + PAD_X + 42.0, text_r - 20.0, y, ROW_H, &host, &site.url, theme::text_dim());
        let btn = Rect::xywh(c.right() - PAD_X - 92.0, y + (ROW_H - 32.0) / 2.0, 92.0, 32.0);
        if button(ui, id_of(("remove-shortcut", i)), btn, "Remove", true) {
            actions.push(AppAction::RemoveShortcut(site.url.clone()));
        }
    }
    let y = c.y + count as f32 * ROW_H;
    if count > 0 {
        divider(ui, c, y);
    }
    let full = count >= MAX_SHORTCUTS;
    let desc = if full {
        "You can pin up to 10 sites"
    } else if data.adding_shortcut {
        "Type the site's address in the address bar and press Enter"
    } else {
        "Pin a site to the New Tab page"
    };
    row_text(ui, c.x + PAD_X, text_r, y, ROW_H, "Add a shortcut", desc, theme::text_dim());
    let btn = Rect::xywh(c.right() - PAD_X - 92.0, y + (ROW_H - 32.0) / 2.0, 92.0, 32.0);
    if button(ui, id_of("add-shortcut"), btn, "Add", !full) {
        actions.push(AppAction::AddShortcutPrompt);
    }
    c.y += (count + 1) as f32 * ROW_H;
}

const CONFIRM_DELETE_FOR: std::time::Duration = std::time::Duration::from_secs(4);
const FEEDBACK_FOR: std::time::Duration = std::time::Duration::from_secs(3);

/// A card row: title and description on the left, up to three buttons on the right.
fn action_row(
    ui: &mut Ui,
    c: &mut Col,
    key: &str,
    title: &str,
    desc: &str,
    buttons: &[(&str, bool, AppAction)],
    actions: &mut Vec<AppAction>,
) {
    let (bw, gap) = (112.0, 8.0);
    let n = buttons.len() as f32;
    let buttons_w = n * bw + (n - 1.0).max(0.0) * gap;
    let y = c.y;
    card(ui, c, ROW_H);
    row_text(ui, c.x + PAD_X, c.right() - PAD_X - buttons_w - 12.0, y, ROW_H, title, desc, theme::text_dim());
    let left = c.right() - PAD_X - buttons_w;
    for (i, (label, enabled, action)) in buttons.iter().enumerate() {
        let r = Rect::xywh(left + i as f32 * (bw + gap), y + (ROW_H - 36.0) / 2.0, bw, 36.0);
        if button(ui, id_of((key, i)), r, label, *enabled) {
            actions.push(action.clone());
        }
    }
    c.y += ROW_H;
}

fn customize_section(
    ui: &mut Ui,
    c: &mut Col,
    state: &mut SettingsState,
    data: &SettingsData<'_>,
    actions: &mut Vec<AppAction>,
) {
    let active = data.settings.start_page.as_deref();
    if state.confirm_delete.as_ref().is_some_and(|(_, at)| at.elapsed() >= CONFIRM_DELETE_FOR) {
        state.confirm_delete = None;
    }
    group_label_first(ui, c, "New tab page");
    let rows = 1 + data.themes.len();
    card(ui, c, rows as f32 * ROW_H);
    for i in 0..rows {
        let row = Rect::xywh(c.x, c.y + i as f32 * ROW_H, c.w, ROW_H);
        if i > 0 {
            divider(ui, c, row.t);
        }
        let (id, title, desc) = match i {
            0 => (None, "Default", "The built-in New Tab page"),
            n => (Some(&data.themes[n - 1]), data.themes[n - 1].as_str(), "Custom page from your themes folder"),
        };
        // The delete button is hit-tested before the row so a click on it doesn't select the row.
        let mut right = c.right() - PAD_X - 40.0;
        if let Some(theme_id) = id {
            let confirming = state.confirm_delete.as_ref().is_some_and(|(t, _)| t == theme_id);
            let r = Rect::xywh(right - 84.0, row.t + (ROW_H - 32.0) / 2.0, 84.0, 32.0);
            if button(ui, id_of(("delete-theme", i)), r, if confirming { "Confirm?" } else { "Delete" }, true) {
                if confirming {
                    state.confirm_delete = None;
                    actions.push(AppAction::DeleteTheme(theme_id.clone()));
                } else {
                    state.confirm_delete = Some((theme_id.clone(), Instant::now()));
                }
            }
            if confirming {
                ui.request_frame_after(CONFIRM_DELETE_FOR);
            }
            right = r.l - 12.0;
        }
        let on = active == id.map(String::as_str);
        if choice_row(ui, id_of(("start-theme", i)), row, on) && !on {
            actions.push(AppAction::SetStartPage(id.cloned()));
        }
        row_text(ui, c.x + PAD_X, right, row.t, ROW_H, title, desc, theme::text_dim());
    }
    c.y += rows as f32 * ROW_H;

    group_label(ui, c, "Theme");
    let has = active.is_some();
    let buttons: [(&str, bool, AppAction); 5] = [
        ("New theme", true, AppAction::NewTheme),
        ("Open folder", true, AppAction::OpenThemeFolder),
        ("Reload", has, AppAction::ReloadStartPage),
        ("Undo change", has && data.can_undo, AppAction::UndoTheme),
        ("Reset to starter", has, AppAction::ResetTheme),
    ];
    let gap = 8.0;
    let bw = ((c.w - 2.0 * PAD_X - gap * (buttons.len() as f32 - 1.0)) / buttons.len() as f32).max(60.0);
    card(ui, c, 64.0);
    for (i, (label, enabled, action)) in buttons.into_iter().enumerate() {
        let r = Rect::xywh(c.x + PAD_X + i as f32 * (bw + gap), c.y + 14.0, bw, 36.0);
        if button(ui, id_of(("theme-btn", i)), r, label, enabled) {
            actions.push(action);
        }
    }
    c.y += 64.0;

    group_label(ui, c, "Code");
    action_row(
        ui,
        c,
        "code-editor",
        "Edit the theme's code",
        "index.html, style.css, script.js and your effects, with live reload",
        &[("Open editor", has, AppAction::OpenEditor)],
        actions,
    );

    group_label(ui, c, "Wallpaper");
    let desc = match data.media {
        MediaStatus::Working(name) => format!("Optimising {name}..."),
        MediaStatus::Failed(why) => why.clone(),
        MediaStatus::Done(msg) => msg.clone(),
        MediaStatus::Idle => match data.wallpaper {
            Some(w) => format!("{} (\"{}\"){}", if w.kind == "video" { "Video" } else { "Image" }, w.file, w.note.as_deref().map(|n| format!(" - {n}")).unwrap_or_default()),
            None if has => "None. Pick an image, GIF or video; it is resized and converted for you".to_string(),
            None => "Choose a custom page above first".to_string(),
        },
    };
    let working = matches!(data.media, MediaStatus::Working(_));
    let has_wall = data.wallpaper.is_some();
    action_row(
        ui,
        c,
        "wallpaper",
        "Wallpaper",
        &desc,
        &[
            ("Choose...", has && !working, AppAction::ChooseWallpaper),
            ("Match top bar", has_wall, AppAction::MatchTopBar),
            ("Remove", has_wall, AppAction::RemoveWallpaper),
        ],
        actions,
    );
    if working {
        ui.request_animation();
    }

    group_label(ui, c, "Use an AI agent");
    let copied = state.copied_at.is_some_and(|t| t.elapsed() < FEEDBACK_FOR);
    if copied {
        ui.request_frame_after(FEEDBACK_FOR);
    }
    action_row(
        ui,
        c,
        "agent-prompt",
        "Copy prompt for AI agents",
        "Paste it into your coding agent, then tell it what you want to change",
        &[(if copied { "Copied!" } else { "Copy prompt" }, true, AppAction::CopyAgentPrompt)],
        actions,
    );

    group_label(ui, c, "Your effects");
    action_row(
        ui,
        c,
        "effects",
        "Effects folder",
        "Drop a .js file in to add your own effect (see README.md)",
        &[("Open folder", true, AppAction::OpenEffectsFolder)],
        actions,
    );

    group_label(ui, c, "Top bar");
    action_row(
        ui,
        c,
        "reset-custom",
        "Colours come from the theme's theme.json",
        "Reset everything with Ctrl+Shift+Alt+R at any time",
        &[("Reset all", true, AppAction::ResetCustomization)],
        actions,
    );
}

/// Heading for the first card of a section (no extra gap above it).
fn group_label_first(ui: &mut Ui, c: &mut Col, title: &str) {
    ui.g.text_ex(Rect::xywh(c.x + 4.0, c.y, c.w, 20.0), title, 13.0, theme::text_dim(), Align::Left, true, false);
    c.y += 20.0 + 10.0;
}

fn shortcuts_section(ui: &mut Ui, c: &mut Col) {
    let h = 48.0;
    card(ui, c, SHORTCUTS.len() as f32 * h);
    for (i, (what, alts)) in SHORTCUTS.iter().enumerate() {
        let y = c.y + i as f32 * h;
        if i > 0 {
            divider(ui, c, y);
        }
        let mid = y + h / 2.0;
        let left = keycaps(ui, c.right() - PAD_X, mid, alts);
        let label = Rect::ltrb(c.x + PAD_X, y, left - 12.0, y + h);
        ui.g.text_ex(label, what, 14.0, theme::text(), Align::Left, false, true);
    }
    c.y += SHORTCUTS.len() as f32 * h;
}

fn about_section(ui: &mut Ui, c: &mut Col) {
    let head = 88.0;
    let info: [(&str, &str); 3] = [
        ("Rendering engine", "Microsoft Edge WebView2"),
        ("Ad blocking", "adblock-rust"),
        ("Interface", "Native Win32 · Direct2D"),
    ];
    let row = 48.0;
    card(ui, c, head + info.len() as f32 * row);

    let logo = Rect::xywh(c.x + PAD_X, c.y + (head - 48.0) / 2.0, 48.0, 48.0);
    icons::app_icon(&mut ui.g, logo);
    let tx = logo.r + 16.0;
    let tr = c.right() - PAD_X;
    let mid = c.y + head / 2.0;
    ui.g.text_ex(Rect::ltrb(tx, mid - 24.0, tr, mid), "Terse", 18.0, theme::text(), Align::Left, true, true);
    let version = format!("Version {}", env!("CARGO_PKG_VERSION"));
    ui.g.text_ex(Rect::ltrb(tx, mid, tr, mid + 20.0), &version, 13.0, theme::text_dim(), Align::Left, false, true);

    for (i, (k, v)) in info.iter().enumerate() {
        let y = c.y + head + i as f32 * row;
        divider(ui, c, y);
        let half = c.x + c.w * 0.45;
        ui.g.text_ex(Rect::ltrb(c.x + PAD_X, y, half, y + row), k, 14.0, theme::text(), Align::Left, false, true);
        ui.g.text_ex(Rect::ltrb(half, y, tr, y + row), v, 13.0, theme::text_dim(), Align::Right, false, true);
    }
    c.y += head + info.len() as f32 * row;
}

// ------------------------------------------------------------------ widgets

/// Small heading above a card inside a section.
fn group_label(ui: &mut Ui, c: &mut Col, title: &str) {
    c.y += 28.0;
    ui.g.text_ex(Rect::xywh(c.x + 4.0, c.y, c.w, 20.0), title, 13.0, theme::text_dim(), Align::Left, true, false);
    c.y += 20.0 + 10.0;
}

fn panel(ui: &mut Ui, r: Rect) {
    ui.g.fill_rect(r, RADIUS, theme::card());
    ui.g.stroke_rect(r, RADIUS, theme::card_border(), 1.0);
}

fn card(ui: &mut Ui, c: &Col, h: f32) {
    panel(ui, Rect::xywh(c.x, c.y, c.w, h));
}

fn divider(ui: &mut Ui, c: &Col, y: f32) {
    let y = y.round() + 0.5;
    ui.g.line(pt(c.x + PAD_X, y), pt(c.right() - PAD_X, y), theme::divider(), 1.0);
}

/// Title (+ optional description) vertically centred in a row of height `h` at `y`.
#[allow(clippy::too_many_arguments)]
fn row_text(ui: &mut Ui, l: f32, r: f32, y: f32, h: f32, title: &str, desc: &str, desc_color: Color) {
    if desc.is_empty() {
        ui.g.text_ex(Rect::ltrb(l, y, r, y + h), title, 14.0, theme::text(), Align::Left, false, true);
        return;
    }
    let mid = y + h / 2.0;
    ui.g.text_ex(Rect::ltrb(l, mid - 20.0, r, mid), title, 14.0, theme::text(), Align::Left, false, true);
    ui.g.text_ex(Rect::ltrb(l, mid, r, mid + 18.0), desc, 12.5, desc_color, Align::Left, false, true);
}

/// A selectable card row with a radio indicator on the right; returns true when clicked.
fn choice_row(ui: &mut Ui, id: u64, row: Rect, on: bool) -> bool {
    let resp = ui.interact(id, row);
    let (h, p) = ui.hover_press(id, &resp);
    if h > 0.0 {
        ui.g.fill_rect(row.shrink(4.0), 8.0, wash(h, p));
    }
    let t = ui.anim(id ^ 0x3, on as u8 as f32, 0.12);
    let dot = pt(row.r - PAD_X - 9.0, row.center().y);
    ui.g.stroke_circle(dot, 9.0, theme::text_dim().lerp(theme::accent(), t), 2.0);
    if t > 0.0 {
        ui.g.fill_circle(dot, 4.5 * t, theme::accent());
    }
    resp.clicked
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
