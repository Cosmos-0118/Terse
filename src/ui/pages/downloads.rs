//! Downloads page (`terse://downloads`), laid out like the Settings page: a page header with a
//! hairline, a search field and filter chips, then titled groups of bordered cards (transfers in
//! progress first, then history by day), with an optional card of download settings.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use super::kit::{self, Scroll};
use super::settings::{self as s, Btn};
use crate::app::actions::AppAction;
use crate::model::datetime::{clock12, day_heading, local_day};
use crate::model::downloads::{
    DownloadEntry, DownloadState, DownloadSummary, FileCategory, default_downloads_dir,
    format_bytes, format_eta, format_speed,
};
use crate::model::omnibox::host_of;
use crate::platform::gfx::{Align, Color, Rect, pt};
use crate::ui::widgets::{toggle, wash};
use crate::ui::{Ui, icons, id_of, theme};
use crate::engine::file_icon::FileIcons;

const CONTENT_MAX: f32 = 720.0;
const TOP_PAD: f32 = 40.0;
const LIVE_ROW_H: f32 = 80.0;
const ROW_H: f32 = s::ROW_H;
/// Native file icon size in rows (DIPs).
const ICON: f32 = 32.0;
const PAD_X: f32 = s::PAD_X;
const SEARCH_H: f32 = 36.0;
const GROUP_GAP: f32 = 32.0;
/// Right-hand columns of a history row: size, then time.
const SIZE_W: f32 = 76.0;
const TIME_W: f32 = 72.0;
const COL_GAP: f32 = 24.0;
/// How long "Click to confirm" waits for the second click on Clear.
const CONFIRM_FOR: Duration = Duration::from_secs(4);

pub struct DownloadsData<'a> {
    /// Oldest first, as stored.
    pub entries: &'a [DownloadEntry],
    pub summary: DownloadSummary,
    /// Bumped whenever `entries` changes.
    pub revision: u64,
    /// Current Unix time and local UTC offset, both in seconds.
    pub now: u64,
    pub offset: i64,
    /// Configured custom download folder (`None` = system Downloads folder).
    pub custom_dir: Option<&'a str>,
    pub parallel_downloads: bool,
    /// Whether `parallel_downloads` was changed since launch (needs restart to take effect).
    pub parallel_restart_needed: bool,
    pub incognito: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Filter {
    #[default]
    All,
    Active,
    Category(FileCategory),
}

struct Group {
    day: i64,
    items: Vec<usize>,
}

#[derive(Default)]
struct View {
    key: Option<(String, Filter, u64, i64)>,
    live: Vec<usize>,
    groups: Vec<Group>,
    matches: usize,
    cat_counts: [usize; 6],
}

#[derive(Default)]
pub struct DownloadsState {
    scroll: Scroll,
    query: String,
    filter: Filter,
    /// When Clear was first clicked; a second click within [`CONFIRM_FOR`] clears.
    confirm_clear: Option<Instant>,
    show_settings: bool,
    view: View,
    /// Cached `Path::exists` results for completed entries, refreshed when the completed set
    /// changes or every ~3s.
    exists: HashMap<u64, bool>,
    exists_rev: u64,
    exists_at: Option<Instant>,
    /// Recently copied entry ID + timestamp for inline checkmark feedback.
    copied: Option<(u64, Instant)>,
    /// Cached system default downloads folder string.
    default_dir_str: Option<String>,
}

impl DownloadsState {
    pub fn mark_copied(&mut self, id: u64) {
        self.copied = Some((id, Instant::now()));
    }

    fn refresh(&mut self, data: &DownloadsData<'_>) {
        let today = local_day(data.now, data.offset);
        let key = (self.query.clone(), self.filter, data.revision, today);
        if self.view.key.as_ref() == Some(&key) {
            return;
        }
        let needle = self.query.trim().to_ascii_lowercase();
        let mut live = Vec::new();
        let mut groups: Vec<Group> = Vec::new();
        let mut matches = 0usize;
        let mut cat_counts = [0usize; 6];

        for (i, e) in data.entries.iter().enumerate().rev() {
            let cat = e.category();
            if let Some(pos) = FileCategory::ALL.iter().position(|&c| c == cat) {
                cat_counts[pos] += 1;
            }
            let filter_ok = match self.filter {
                Filter::All => true,
                Filter::Active => e.state.is_live(),
                Filter::Category(c) => cat == c,
            };
            if !filter_ok {
                continue;
            }
            if !needle.is_empty() {
                let in_name = e.filename.to_ascii_lowercase().contains(&needle);
                let in_url = e.url.to_ascii_lowercase().contains(&needle);
                let in_cat = cat.label().to_ascii_lowercase().contains(&needle);
                if !in_name && !in_url && !in_cat {
                    continue;
                }
            }
            matches += 1;
            if e.state.is_live() {
                live.push(i);
            } else {
                let stamp = e.completed_at.unwrap_or(e.started_at);
                let day = local_day(stamp, data.offset);
                match groups.last_mut() {
                    Some(g) if g.day == day => g.items.push(i),
                    _ => groups.push(Group { day, items: vec![i] }),
                }
            }
        }
        self.view = View {
            key: Some(key),
            live,
            groups,
            matches,
            cat_counts,
        };
    }

    fn refresh_exists(&mut self, data: &DownloadsData<'_>) {
        // Keyed on the set of completed entries, not `data.revision`: progress ticks bump the
        // revision ~10x/s and must not re-stat every finished file on the UI thread.
        let completed = data
            .entries
            .iter()
            .filter(|e| e.state == DownloadState::Completed)
            .fold(0xcbf2_9ce4_8422_2325u64, |h, e| {
                (h ^ e.id).wrapping_mul(0x0100_0000_01b3)
            });
        let stale = self.exists_rev != completed
            || self
                .exists_at
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(3));
        if !stale {
            return;
        }
        self.exists.clear();
        for e in data.entries {
            if e.state == DownloadState::Completed {
                self.exists
                    .insert(e.id, !e.path.is_empty() && Path::new(&e.path).exists());
            }
        }
        self.exists_rev = completed;
        self.exists_at = Some(Instant::now());
    }

    fn default_dir_label(&mut self) -> &str {
        self.default_dir_str
            .get_or_insert_with(|| default_downloads_dir().to_string_lossy().into_owned())
    }
}

pub fn render(
    ui: &mut Ui,
    full: Rect,
    state: &mut DownloadsState,
    data: DownloadsData<'_>,
    icons: &mut FileIcons,
    actions: &mut Vec<AppAction>,
) {
    // Expire transient "Copied" checkmarks cleanly.
    if let Some((_, at)) = state.copied {
        if at.elapsed() >= Duration::from_millis(1800) {
            state.copied = None;
        } else {
            ui.request_frame_after(Duration::from_millis(300));
        }
    }
    if state.confirm_clear.is_some_and(|at| at.elapsed() >= CONFIRM_FOR) {
        state.confirm_clear = None;
    }

    let real = state.scroll.begin(ui, full);
    let (x, w) = kit::column(full, CONTENT_MAX);
    let top = full.t + TOP_PAD - state.scroll.offset;
    let mut y = top;

    let total = data.entries.len();
    let finished = data.entries.iter().filter(|e| e.state.is_finished()).count();
    let live_count = data.summary.active + data.summary.paused;
    if finished == 0 {
        state.confirm_clear = None;
    }
    let dir = match data.custom_dir {
        Some(custom) if !custom.trim().is_empty() => custom.to_string(),
        _ => state.default_dir_label().to_string(),
    };

    y = page_header(ui, x, y, w, state, &data, &dir, actions);
    if state.show_settings {
        y = settings_card(ui, x, y, w, &dir, &data, actions) + GROUP_GAP;
    }

    if live_count == 0 && state.filter == Filter::Active {
        state.filter = Filter::All;
    }
    state.refresh(&data);
    state.refresh_exists(&data);

    // Filters only appear when they narrow something: two kinds of file, or transfers in
    // progress alongside history.
    let populated_cats: Vec<(FileCategory, usize)> = FileCategory::ALL
        .iter()
        .enumerate()
        .filter_map(|(idx, &cat)| {
            let n = state.view.cat_counts[idx];
            (n > 0).then_some((cat, n))
        })
        .collect();
    if let Filter::Category(c) = state.filter
        && !populated_cats.iter().any(|(cat, _)| *cat == c)
    {
        state.filter = Filter::All;
        state.refresh(&data);
    }
    let show_filters = populated_cats.len() >= 2 || (live_count > 0 && finished > 0);

    if total > 0 {
        kit::search_field(ui, id_of("dl-search"), Rect::xywh(x, y, w, SEARCH_H), &mut state.query, "Search downloads");
        y += SEARCH_H + 12.0;
    }

    // Filter chips on the left, Clear on the right (as in Settings > Blocked requests).
    if show_filters || finished > 0 {
        let mut chips_r = x + w;
        if finished > 0 {
            let label = if live_count > 0 { "Clear finished" } else { "Clear all" };
            let (r, confirmed) = clear_button(ui, state, x + w, y + s::BTN_H / 2.0, label);
            if confirmed {
                actions.push(AppAction::ClearFinishedDownloads);
            }
            chips_r = r.l - 12.0;
        }
        if show_filters {
            let mut targets = vec![Filter::All];
            let mut chips = vec![(format!("All  {total}"), state.filter == Filter::All)];
            if live_count > 0 {
                targets.push(Filter::Active);
                chips.push((format!("Active  {live_count}"), state.filter == Filter::Active));
            }
            for &(cat, n) in &populated_cats {
                targets.push(Filter::Category(cat));
                chips.push((format!("{}  {n}", cat.label()), state.filter == Filter::Category(cat)));
            }
            let (bottom, hit) = kit::chip_row(ui, "dl-filter", x, y, chips_r - x, &chips);
            if let Some(i) = hit {
                state.filter = targets[i];
                state.refresh(&data);
            }
            y = bottom;
        } else {
            y += s::BTN_H;
        }
        y += 12.0;
    }
    y += 16.0;

    if state.view.matches == 0 {
        let (bottom, cleared) = empty_state(ui, x, y, w, total, state.filter, &state.query);
        if cleared {
            state.query.clear();
            state.filter = Filter::All;
        }
        y = bottom;
    } else {
        let mut first = true;

        // Transfers in progress, pinned at the top.
        if !state.view.live.is_empty() {
            let note = if data.summary.total_speed_bps > 0 {
                format_speed(data.summary.total_speed_bps)
            } else {
                String::new()
            };
            y = group_head(ui, x, y, w, "In progress", &note);
            let card = Rect::xywh(x, y, w, state.view.live.len() as f32 * LIVE_ROW_H);
            if card.b >= full.t - 100.0 && card.t <= full.b + 100.0 {
                s::panel(ui, card, s::edge());
                for (row_i, &idx) in state.view.live.iter().enumerate() {
                    let row = Rect::xywh(x, y + row_i as f32 * LIVE_ROW_H, w, LIVE_ROW_H);
                    if row_i > 0 {
                        divider(ui, x, w, row.t);
                    }
                    live_row(ui, row, &data.entries[idx], icons, actions);
                }
            }
            y = card.b;
            first = false;
        }

        // Finished and interrupted downloads, one card per day.
        let today = local_day(data.now, data.offset);
        for g in &state.view.groups {
            if !first {
                y += GROUP_GAP;
            }
            first = false;
            let note = match g.items.len() {
                1 => "1 file".to_string(),
                n => format!("{n} files"),
            };
            y = group_head(ui, x, y, w, &day_heading(g.day, today), &note);
            let card = Rect::xywh(x, y, w, g.items.len() as f32 * ROW_H);
            if card.b >= full.t - 100.0 && card.t <= full.b + 100.0 {
                s::panel(ui, card, s::edge());
                for (row_i, &entry_idx) in g.items.iter().enumerate() {
                    let row = Rect::xywh(x, y + row_i as f32 * ROW_H, w, ROW_H);
                    if row.b < full.t - ROW_H || row.t > full.b + ROW_H {
                        continue;
                    }
                    if row_i > 0 {
                        divider(ui, x, w, row.t);
                    }
                    let entry = &data.entries[entry_idx];
                    let file_exists = state.exists.get(&entry.id).copied().unwrap_or(false);
                    let just_copied = state.copied.is_some_and(|(cid, _)| cid == entry.id);
                    history_row(ui, row, entry, file_exists, just_copied, data.offset, icons, actions);
                }
            }
            y = card.b;
        }
    }

    if data.summary.transferring || live_count > 0 {
        ui.request_frame_after(Duration::from_millis(250));
    }

    let content_h = (y - top) + 56.0;
    state.scroll.end(ui, full, content_h, real);
}

/// Title with status badges and the page's buttons, a line on where files are saved, then a
/// hairline across the column (the Settings page header). Returns the y below it.
#[allow(clippy::too_many_arguments)]
fn page_header(
    ui: &mut Ui,
    x: f32,
    y: f32,
    w: f32,
    state: &mut DownloadsState,
    data: &DownloadsData<'_>,
    dir: &str,
    actions: &mut Vec<AppAction>,
) -> f32 {
    let h = 36.0;
    let cy = y + h / 2.0;

    let (set_r, hit) = s::btn(ui, id_of("dl-settings-btn"), x + w, cy, "Settings", Btn::Secondary, true);
    if hit {
        state.show_settings = !state.show_settings;
    }
    if data.parallel_restart_needed && !state.show_settings {
        ui.g.fill_circle(pt(set_r.r - 6.0, set_r.t + 6.0), 3.5, theme::warn());
    }
    let (open_r, hit) = s::btn(ui, id_of("dl-open-folder"), set_r.l - 8.0, cy, "Open folder", Btn::Secondary, true);
    if hit {
        actions.push(AppAction::OpenDownloadFolder);
    }
    let right = open_r.l - 16.0;

    let title = "Downloads";
    let title_w = ui.g.measure(title, 26.0, true);
    ui.g.text_ex(Rect::ltrb(x, y, right.max(x + title_w), y + h), title, 26.0, theme::text(), Align::Left, true, true);

    let mut badges: Vec<(String, Color)> = Vec::new();
    if data.summary.active > 0 {
        badges.push((format!("{} active", data.summary.active), theme::accent()));
    }
    if data.summary.paused > 0 {
        badges.push((format!("{} paused", data.summary.paused), theme::warn()));
    }
    if data.incognito {
        badges.push(("Incognito".to_string(), theme::text_dim()));
    }
    let mut bx = x + title_w + 12.0;
    for (label, col) in &badges {
        let bw = ui.g.measure(label, 11.5, true) + 14.0;
        if bx + bw > right {
            break;
        }
        s::badge(ui, bx, cy + 1.0, label, *col);
        bx += bw + 6.0;
    }

    let mut y = y + h + 4.0;
    let blurb = format!("Files are saved to {dir}");
    ui.g.text_ex(Rect::xywh(x, y, w, 20.0), &blurb, 14.0, theme::text_dim(), Align::Left, false, true);
    y += 20.0 + 24.0;
    let ly = y.round() + 0.5;
    ui.g.line(pt(x, ly), pt(x + w, ly), theme::divider(), 1.0);
    y + 32.0
}

/// A group's heading with an optional note on the right. Returns the y where its card starts.
fn group_head(ui: &mut Ui, x: f32, y: f32, w: f32, title: &str, note: &str) -> f32 {
    let head = Rect::xywh(x, y, w, 22.0);
    ui.g.text_ex(head, title, 15.0, theme::text(), Align::Left, true, true);
    if !note.is_empty() {
        ui.g.text_ex(head, note, 13.0, theme::text_dim(), Align::Right, false, true);
    }
    y + 22.0 + 12.0
}

/// Full-width hairline between two rows of a card.
fn divider(ui: &mut Ui, x: f32, w: f32, y: f32) {
    let y = y.round() + 0.5;
    ui.g.line(pt(x + 1.0, y), pt(x + w - 1.0, y), s::edge(), 1.0);
}

/// Clear, which asks for a second click within a few seconds. Returns its rectangle and whether
/// the clear was confirmed this frame.
fn clear_button(ui: &mut Ui, state: &mut DownloadsState, right: f32, cy: f32, label: &str) -> (Rect, bool) {
    let confirming = state.confirm_clear.is_some();
    let (shown, kind) = if confirming { ("Click to confirm", Btn::Danger) } else { (label, Btn::Secondary) };
    let (r, hit) = s::btn(ui, id_of("dl-clear"), right, cy, shown, kind, true);
    if confirming {
        ui.request_frame_after(CONFIRM_FOR);
    }
    if !hit {
        return (r, false);
    }
    if confirming {
        state.confirm_clear = None;
        (r, true)
    } else {
        state.confirm_clear = Some(Instant::now());
        (r, false)
    }
}

/// The "Download settings" group: save location and parallel downloading.
fn settings_card(
    ui: &mut Ui,
    x: f32,
    y: f32,
    w: f32,
    dir: &str,
    data: &DownloadsData<'_>,
    actions: &mut Vec<AppAction>,
) -> f32 {
    let y = group_head(ui, x, y, w, "Download settings", "");
    let card = Rect::xywh(x, y, w, ROW_H * 2.0);
    s::panel(ui, card, s::edge());

    // Location: the folder on the left, Reset / Change on the right.
    let cy = y + ROW_H / 2.0;
    let (change_r, hit) = s::btn(ui, id_of("dl-dir-change"), x + w - PAD_X, cy, "Change", Btn::Secondary, true);
    if hit {
        actions.push(AppAction::ChooseDownloadFolder);
    }
    let mut right = change_r.l;
    if data.custom_dir.is_some_and(|d| !d.trim().is_empty()) {
        let (reset_r, hit) = s::btn(ui, id_of("dl-dir-reset"), right - 8.0, cy, "Reset", Btn::Secondary, true);
        if hit {
            actions.push(AppAction::ResetDownloadFolder);
        }
        right = reset_r.l;
    }
    s::row_text(ui, x + PAD_X, right - 16.0, y, ROW_H, "Location", dir, theme::text_dim());

    // Parallel downloading: the whole row toggles it.
    let row = Rect::xywh(x, y + ROW_H, w, ROW_H);
    divider(ui, x, w, row.t);
    let id = id_of(("dl-parallel", "row"));
    let resp = ui.interact(id, row);
    let (h, p) = ui.hover_press(id, &resp);
    if h > 0.0 {
        ui.g.fill_rect(row.shrink(4.0), 6.0, wash(h * 0.6, p));
    }
    let tl = row.r - PAD_X - 36.0;
    let hit = toggle(ui, id_of("dl-parallel"), pt(tl, row.t + (ROW_H - 20.0) / 2.0), data.parallel_downloads);
    if resp.clicked || hit {
        actions.push(AppAction::SetParallelDownloads(!data.parallel_downloads));
    }
    let title = "Parallel downloading";
    let desc = "Download large files over several connections at once";
    s::row_text(ui, x + PAD_X, tl - 24.0, row.t, ROW_H, title, desc, theme::text_dim());
    if data.parallel_restart_needed {
        let (label, col) = s::restart_badge();
        s::title_badge(ui, x + PAD_X, row.t, ROW_H, title, true, label, col);
    }
    card.b
}






/// One transfer in progress, laid out like a history row (Edge / Safari downloads): the native
/// icon, the name, a slim progress bar and a single line of telemetry, with round Pause/Resume
/// and Cancel buttons centred on the right.
fn live_row(
    ui: &mut Ui,
    row: Rect,
    entry: &DownloadEntry,
    icons: &mut FileIcons,
    actions: &mut Vec<AppAction>,
) {
    let paused = entry.state == DownloadState::Paused;
    let cy = row.center().y;
    let btn = 32.0;

    // The file type's native icon (the file is still being written, so never its own icon).
    let icon_r = Rect::xywh(row.l + PAD_X, cy - ICON / 2.0, ICON, ICON);
    file_icon(ui, icons, icon_r, entry, false, if paused { 0.6 } else { 1.0 });

    // Round icon buttons, right to left: Cancel, then Pause / Resume.
    let cancel_r = Rect::xywh(row.r - PAD_X - btn, cy - btn / 2.0, btn, btn);
    let cancel_id = id_of(("dl-cancel", entry.id));
    let cancel_resp = ui.interact(cancel_id, cancel_r);
    ui.tooltip(cancel_id, cancel_r, "Cancel download");
    let (ch, cp) = ui.hover_press(cancel_id, &cancel_resp);
    let bg = theme::chip()
        .lerp(theme::danger().mul_alpha(0.16), ch)
        .lerp(theme::danger().mul_alpha(0.26), cp);
    ui.g.fill_rect(cancel_r, btn / 2.0, bg);
    let fg = theme::icon().lerp(theme::danger(), ch);
    icons::close(&mut ui.g, cancel_r.center(), 10.0, fg);
    if cancel_resp.clicked {
        actions.push(AppAction::CancelDownload(entry.id));
    }
    let mut controls_l = cancel_r.l;

    let can_toggle = entry.state == DownloadState::InProgress || (paused && entry.can_resume);
    if can_toggle {
        let toggle_r = Rect::xywh(cancel_r.l - 8.0 - btn, cy - btn / 2.0, btn, btn);
        let toggle_id = id_of(("dl-toggle", entry.id));
        let toggle_resp = ui.interact(toggle_id, toggle_r);
        ui.tooltip(toggle_id, toggle_r, if paused { "Resume" } else { "Pause" });
        let (th, tp) = ui.hover_press(toggle_id, &toggle_resp);
        let (bg, fg) = if paused {
            (
                theme::accent().mul_alpha(0.16 + 0.08 * th + 0.08 * tp),
                theme::accent(),
            )
        } else {
            (
                theme::chip().lerp(theme::chip_hover(), th).lerp(theme::button_press(), tp),
                theme::icon().lerp(theme::text(), th),
            )
        };
        ui.g.fill_rect(toggle_r, btn / 2.0, bg);
        if paused {
            icons::play(&mut ui.g, pt(toggle_r.center().x + 1.0, cy), 13.0, fg);
        } else {
            icons::pause(&mut ui.g, toggle_r.center(), 14.0, fg);
        }
        if toggle_resp.clicked {
            actions.push(if paused {
                AppAction::ResumeDownload(entry.id)
            } else {
                AppAction::PauseDownload(entry.id)
            });
        }
        controls_l = toggle_r.l;
    }

    let text_l = icon_r.r + 16.0;
    let text_r = (controls_l - 24.0).max(text_l + 80.0);

    // Name.
    ui.g.text_ex(
        Rect::ltrb(text_l, cy - 28.0, text_r, cy - 8.0),
        &entry.filename,
        14.0,
        theme::text(),
        Align::Left,
        false,
        true,
    );

    // Progress bar, the width of the text column.
    let bar = Rect::ltrb(text_l, cy - 2.0, text_r, cy + 2.0);
    ui.g.fill_rect(bar, 2.0, theme::divider());
    let fill_col = if paused { theme::text_faint() } else { theme::accent() };
    let known_started = entry.progress().filter(|_| entry.received_bytes > 0 || paused);
    if let Some(p) = known_started {
        let eased = ui.anim(id_of(("dl-bar", entry.id)), p, 0.14);
        let fill_w = (bar.w() * eased).clamp(4.0, bar.w());
        ui.g.fill_rect(Rect::xywh(bar.l, bar.t, fill_w, bar.h()), 2.0, fill_col);
    } else if !paused {
        // Indeterminate sweep while negotiating or when the total size is unknown.
        let seg_w = (bar.w() * 0.28).clamp(36.0, 120.0);
        let phase = ((ui.time * 0.65) % 1.0) as f32;
        let x0 = bar.l - seg_w + (bar.w() + seg_w) * phase;
        ui.g.push_clip(bar);
        ui.g.fill_rect(Rect::xywh(x0, bar.t, seg_w, bar.h()), 2.0, fill_col);
        ui.g.pop_clip();
        ui.request_animation();
    }

    // Under the bar: the amount on the left; on the right the time left and the speed, each in
    // its own slot, or a Paused badge.
    let meta = Rect::ltrb(text_l, cy + 8.0, text_r, cy + 28.0);
    let amount = match (entry.total_bytes, entry.received_bytes) {
        (Some(total), got) if got > 0 || paused => format!("{} of {}", format_bytes(got), format_bytes(total)),
        (None, got) if got > 0 => format_bytes(got),
        _ if paused => String::new(),
        _ => "Starting\u{2026}".to_string(),
    };
    let mut right = meta.r;
    if paused {
        let label = "Paused";
        let bw = ui.g.measure(label, 11.5, true) + 14.0;
        s::badge(ui, right - bw, meta.center().y, label, theme::warn());
        right -= bw + 16.0;
    } else {
        if let Some(eta) = entry.eta_secs {
            let left = format_eta(eta);
            ui.g.text_ex(Rect::ltrb(meta.l, meta.t, right, meta.b), &left, 13.0, theme::text_faint(), Align::Right, false, true);
            right -= ui.g.measure(&left, 13.0, false) + 16.0;
        }
        if entry.speed_bps > 0 {
            let speed = format_speed(entry.speed_bps);
            ui.g.text_ex(Rect::ltrb(meta.l, meta.t, right, meta.b), &speed, 13.0, theme::text_dim(), Align::Right, false, true);
            right -= ui.g.measure(&speed, 13.0, false) + 16.0;
        }
    }
    if !amount.is_empty() {
        let r = right.max(meta.l + 40.0);
        ui.g.text_ex(Rect::ltrb(meta.l, meta.t, r, meta.b), &amount, 13.0, theme::text_dim(), Align::Left, false, true);
    }
}

#[allow(clippy::too_many_arguments)]
fn history_row(
    ui: &mut Ui,
    row: Rect,
    entry: &DownloadEntry,
    file_exists: bool,
    just_copied: bool,
    offset: i64,
    icons: &mut FileIcons,
    actions: &mut Vec<AppAction>,
) {
    let completed = entry.state == DownloadState::Completed;
    let can_open = completed && file_exists;
    let cy = row.center().y;
    let btn = 30.0;
    let gap = 2.0;

    // Actions, right to left: remove, copy link, then show in folder (or download again).
    // Registered before the row so their clicks win over the row's.
    let right = row.r - PAD_X + 7.0;
    let remove_r = Rect::xywh(right - btn, cy - btn / 2.0, btn, btn);
    let copy_r = Rect::xywh(remove_r.l - gap - btn, cy - btn / 2.0, btn, btn);
    let prim_r = Rect::xywh(copy_r.l - gap - btn, cy - btn / 2.0, btn, btn);
    let rm_id = id_of(("dl-rm", entry.id));
    let cp_id = id_of(("dl-cp", entry.id));
    let prim_id = id_of(("dl-prim", entry.id));
    let rm_resp = ui.interact(rm_id, remove_r);
    let cp_resp = ui.interact(cp_id, copy_r);
    let prim_resp = ui.interact(prim_id, prim_r);

    let row_id = id_of(("dl-row", entry.id));
    let row_resp = ui.interact(row_id, row);
    let (h, p) = ui.hover_press(row_id, &row_resp);
    let hovered = row_resp.hovered
        || rm_resp.hovered
        || cp_resp.hovered
        || prim_resp.hovered
        || just_copied;
    let reveal = ui.anim(id_of(("dl-reveal", entry.id)), hovered as u8 as f32, 0.12);
    if h > 0.0 {
        ui.g.fill_rect(row.shrink(4.0), 6.0, wash(h * 0.6, p));
    }

    // Native icon; faded when there is no file to open.
    let icon_r = Rect::xywh(row.l + PAD_X, cy - ICON / 2.0, ICON, ICON);
    file_icon(ui, icons, icon_r, entry, file_exists, if can_open { 1.0 } else { 0.4 });

    // Right-hand columns: size, then time. The actions take the time's place on hover, so the
    // size stays put and nothing reflows. Narrow columns drop the size.
    let time_r = row.r - PAD_X;
    let time_l = time_r - TIME_W;
    let show_size = row.w() >= 480.0;
    let size_r = time_l - COL_GAP;
    let cols_l = if show_size { size_r - SIZE_W } else { time_l.min(prim_r.l) };

    // Name and source, as a Settings row's title and description.
    let text_l = icon_r.r + 16.0;
    let text_r = (cols_l - 16.0).max(text_l + 60.0);
    let mid = cy;
    let name_col = if can_open { theme::text() } else { theme::text_dim() };
    ui.g.text_ex(Rect::ltrb(text_l, mid - 21.0, text_r, mid - 1.0), &entry.filename, 14.0, name_col, Align::Left, false, true);

    let host = host_of(&entry.url).map(|h| h.trim_start_matches("www.").to_string()).unwrap_or_default();
    let (status, status_col, desc) = match entry.state {
        DownloadState::Failed => {
            let reason = entry.reason.as_deref().filter(|r| !r.is_empty());
            (Some("Failed"), theme::danger(), reason.map_or(host, str::to_string))
        }
        DownloadState::Canceled => (Some("Canceled"), theme::text_dim(), host),
        DownloadState::Completed if !file_exists => (Some("Deleted"), theme::text_dim(), host),
        _ => (None, theme::text_dim(), host),
    };
    let desc_r = Rect::ltrb(text_l, mid + 1.0, text_r, mid + 19.0);
    let mut desc_l = text_l;
    if let Some(label) = status {
        let bw = ui.g.measure(label, 11.5, true) + 14.0;
        if desc_l + bw <= text_r {
            s::badge(ui, desc_l, desc_r.center().y, label, status_col);
            desc_l += bw + 8.0;
        }
    }
    if !desc.is_empty() && desc_l + 24.0 < text_r {
        ui.g.text_ex(Rect::ltrb(desc_l, desc_r.t, text_r, desc_r.b), &desc, 13.0, theme::text_dim(), Align::Left, false, true);
    }

    let size = entry.total_bytes.unwrap_or(entry.received_bytes);
    if show_size && size > 0 && completed {
        let r = Rect::ltrb(size_r - SIZE_W, row.t, size_r, row.b);
        ui.g.text_ex(r, &format_bytes(size), 13.0, theme::text_dim(), Align::Right, false, true);
    }

    // Time at rest; fades out as the actions fade in.
    if reveal < 1.0 {
        let stamp = entry.completed_at.unwrap_or(entry.started_at);
        let col = theme::text_faint().mul_alpha(1.0 - reveal);
        let r = Rect::ltrb(time_l, row.t, time_r, row.b);
        ui.g.text_ex(r, &clock12(stamp, offset), 13.0, col, Align::Right, false, true);
    }

    if reveal > 0.0 {
        let ghost = |ui: &mut Ui, id: u64, r: Rect, resp: &crate::ui::Resp| -> Color {
            let (bh, bp) = ui.hover_press(id, resp);
            if bh > 0.0 {
                ui.g.fill_rect(r, 8.0, wash(bh, bp).mul_alpha(reveal));
            }
            theme::icon().lerp(theme::text(), bh).mul_alpha(reveal)
        };

        let col = ghost(ui, prim_id, prim_r, &prim_resp);
        if can_open {
            ui.tooltip(prim_id, prim_r, "Show in folder");
            icons::folder(&mut ui.g, prim_r.center(), 15.0, col);
        } else {
            ui.tooltip(prim_id, prim_r, "Download again");
            icons::reload(&mut ui.g, prim_r.center(), 14.0, col);
        }

        let col = ghost(ui, cp_id, copy_r, &cp_resp);
        ui.tooltip(cp_id, copy_r, if just_copied { "Link copied" } else { "Copy download link" });
        if just_copied {
            icons::check(&mut ui.g, copy_r.center(), 14.0, theme::success().mul_alpha(reveal));
        } else {
            icons::copy(&mut ui.g, copy_r.center(), 14.0, col);
        }

        let col = ghost(ui, rm_id, remove_r, &rm_resp);
        ui.tooltip(rm_id, remove_r, "Remove from list");
        icons::close(&mut ui.g, remove_r.center(), 10.5, col);
    }

    // Hidden actions never take clicks.
    let live = reveal > 0.5;
    if live && prim_resp.clicked {
        actions.push(if can_open {
            AppAction::ShowDownloadInFolder(entry.id)
        } else {
            AppAction::RetryDownload(entry.id)
        });
    } else if live && cp_resp.clicked {
        actions.push(AppAction::CopyDownloadUrl(entry.id));
    } else if live && rm_resp.clicked {
        actions.push(AppAction::RemoveDownload(entry.id));
    } else if row_resp.clicked && can_open {
        actions.push(AppAction::OpenDownload(entry.id));
    }
}

/// The file's native Windows icon (what Explorer shows), snapped to device pixels so it stays
/// sharp. Until it has been extracted, a quiet document glyph holds its place.
fn file_icon(ui: &mut Ui, icons: &mut FileIcons, r: Rect, entry: &DownloadEntry, on_disk: bool, opacity: f32) {
    let ext = Path::new(&entry.filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    // An app's icon lives inside the file. Until it is on disk the shell can only offer the
    // dated generic "program" icon, so draw a calm tile instead.
    if !on_disk && crate::platform::shell_icon::is_per_file(ext) {
        let tile = Rect::center_size(r.center(), r.w(), r.h());
        ui.g.fill_rect(tile, 9.0, theme::accent().mul_alpha(0.15 * opacity));
        let col = theme::accent().mul_alpha(opacity);
        icons::file_category(&mut ui.g, tile.center(), r.w() * 0.56, col, entry.category());
        return;
    }
    let scale = ui.g.scale.max(0.5);
    let px = (r.w() * scale).round().max(16.0) as u32;
    if let Some((key, icon)) = icons.get(&entry.path, ext, on_disk, px) {
        let side = icon.px as f32 / scale;
        let l = ((r.center().x - side / 2.0) * scale).round() / scale;
        let t = ((r.center().y - side / 2.0) * scale).round() / scale;
        ui.g.image_alpha(&key, icon.px, icon.px, &icon.rgba, Rect::xywh(l, t, side, side), opacity);
        return;
    }
    let col = theme::text_faint().mul_alpha(opacity.max(0.5));
    let page = Rect::center_size(r.center(), r.w() * 0.7, r.h() * 0.86);
    ui.g.fill_rect(page, 4.0, theme::chip().mul_alpha(opacity));
    ui.g.stroke_rect(page, 4.0, theme::divider(), 1.0);
    icons::file_category(&mut ui.g, page.center(), r.w() * 0.36, col, entry.category());
}


/// Placeholder when nothing matches, in the style of Settings > Blocked requests. Returns the y
/// below it and whether "Clear filters" was clicked.
fn empty_state(ui: &mut Ui, x: f32, y: f32, w: f32, total: usize, filter: Filter, query: &str) -> (f32, bool) {
    let (title, note) = if total == 0 {
        ("No downloads yet".to_string(), "Files you download will show up here.".to_string())
    } else if !query.trim().is_empty() {
        (
            format!("No downloads match \u{201c}{}\u{201d}", query.trim()),
            "Try a different file name, site or file type.".to_string(),
        )
    } else {
        let label = match filter {
            Filter::All => "downloads",
            Filter::Active => "active downloads",
            Filter::Category(c) => c.label(),
        };
        (format!("No {label}"), "Choose another filter or clear your search.".to_string())
    };

    let cx = x + w / 2.0;
    let mut y = y + 40.0;
    let badge = pt(cx, y + 28.0);
    ui.g.fill_circle(badge, 28.0, theme::text().mul_alpha(0.05));
    ui.g.stroke_circle(badge, 28.0, s::edge(), 1.0);
    if total == 0 {
        icons::download(&mut ui.g, badge, 22.0, theme::text_dim());
    } else {
        icons::search(&mut ui.g, badge, 20.0, theme::text_dim());
    }
    y += 56.0 + 20.0;
    ui.g.text_ex(Rect::xywh(x, y, w, 22.0), &title, 15.0, theme::text(), Align::Center, true, true);
    y += 26.0;
    ui.g.text_ex(Rect::xywh(x, y, w, 20.0), &note, 13.0, theme::text_dim(), Align::Center, false, true);
    y += 20.0;

    let mut cleared = false;
    if total > 0 && (!query.trim().is_empty() || filter != Filter::All) {
        let label = "Clear filters";
        let bw = (ui.g.measure(label, 13.0, false) + 28.0).max(72.0).round();
        let (b, hit) = s::btn(ui, id_of("dl-empty-reset"), cx + bw / 2.0, y + 20.0 + s::BTN_H / 2.0, label, Btn::Secondary, true);
        cleared = hit;
        y = b.b;
    }
    (y + 40.0, cleared)
}
