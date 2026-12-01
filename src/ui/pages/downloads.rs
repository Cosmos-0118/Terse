//! Downloads page (`terse://downloads`): Chrome-inspired centered layout with live transfer
//! cards, contextual category filters, date-grouped download history, and a collapsible
//! download settings drawer.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use super::kit::{self, Scroll};
use crate::app::actions::AppAction;
use crate::model::datetime::{clock12, day_heading, local_day};
use crate::model::downloads::{
    DownloadEntry, DownloadState, DownloadSummary, FileCategory, default_downloads_dir,
    format_bytes, format_eta, format_speed,
};
use crate::model::omnibox::host_of;
use crate::platform::gfx::{Align, Color, Rect, pt};
use crate::ui::widgets::{button, icon_button, toggle, wash};
use crate::ui::{Ui, icons, id_of, theme};
use crate::engine::file_icon::FileIcons;

const CONTENT_MAX: f32 = 760.0;
const LIVE_ROW_H: f32 = 76.0;
const ROW_H: f32 = 60.0;
/// Native file icon size in history rows (DIPs).
const ICON: f32 = 32.0;
const PAD_X: f32 = 16.0;
const SEARCH_H: f32 = 38.0;
const FILTER_H: f32 = 28.0;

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
    confirm_clear: bool,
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

    let real = state.scroll.begin(ui, full);
    let (x, w) = kit::column(full, CONTENT_MAX);
    let top = full.t + 26.0 - state.scroll.offset;
    let mut y = top;

    let total = data.entries.len();
    let finished = data.entries.iter().filter(|e| e.state.is_finished()).count();
    let live_count = data.summary.active + data.summary.paused;
    if finished == 0 {
        state.confirm_clear = false;
    }

    // 1. Clean Chrome-style header row: title + inline status pill on left, compact utilities on right.
    y = header_bar(ui, x, y, w, state, &data, total, finished, actions);
    y += 14.0;

    // 2. Compact search field (always ready for type-to-search).
    search_bar(ui, Rect::xywh(x, y, w, SEARCH_H), &mut state.query);
    y += SEARCH_H + 12.0;

    // 3. Optional collapsible settings drawer (opened via gear button in the header).
    if state.show_settings {
        let drawer_h = if data.parallel_restart_needed { 116.0 } else { 104.0 };
        settings_drawer(ui, Rect::xywh(x, y, w, drawer_h), state, &data, actions);
        y += drawer_h + 14.0;
    }

    // Refresh view index before drawing contextual filter tabs.
    if live_count == 0 && state.filter == Filter::Active {
        state.filter = Filter::All;
    }
    state.refresh(&data);
    state.refresh_exists(&data);

    // 4. Contextual filter tabs: only shown when filtering adds value (2+ categories or live+history).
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
    if show_filters {
        y = filter_tabs(ui, x, y, w, state, live_count, &populated_cats);
        state.refresh(&data);
        y += 14.0;
    } else {
        y += 4.0;
    }

    // 5. Downloads list or intentional empty state.
    if state.view.matches == 0 {
        let dir_label = match data.custom_dir {
            Some(custom) if !custom.trim().is_empty() => custom.to_string(),
            _ => state.default_dir_label().to_string(),
        };
        let cleared = empty_state(ui, x, y, w, total, &dir_label, state.filter, &state.query);
        if cleared {
            state.query.clear();
            state.filter = Filter::All;
        }
        y += 220.0;
    } else {
        // Active / paused transfers pinned at the top.
        if !state.view.live.is_empty() {
            let head_r = Rect::xywh(x + 2.0, y, w - 4.0, 22.0);
            let live_title = if state.view.live.len() == 1 {
                "In progress".to_string()
            } else {
                format!("In progress · {}", state.view.live.len())
            };
            ui.g.text_ex(head_r, &live_title, 12.5, theme::text_dim(), Align::Left, true, true);
            if state.view.live.len() > 1 && data.summary.total_speed_bps > 0 {
                let spd = format_speed(data.summary.total_speed_bps);
                ui.g.text_ex(head_r, &spd, 11.5, theme::text_faint(), Align::Right, false, true);
            }
            y += 28.0;

            let card_h = state.view.live.len() as f32 * LIVE_ROW_H;
            let card = Rect::xywh(x, y, w, card_h);
            if card.b >= full.t - 100.0 && card.t <= full.b + 100.0 {
                kit::panel(ui, card);
                for (row_i, &idx) in state.view.live.iter().enumerate() {
                    let row = Rect::xywh(x, y + row_i as f32 * LIVE_ROW_H, w, LIVE_ROW_H);
                    if row_i > 0 {
                        let sep = row.t.round() + 0.5;
                        ui.g.line(
                            pt(x + PAD_X + ICON + 14.0, sep),
                            pt(x + w - PAD_X, sep),
                            theme::divider(),
                            1.0,
                        );
                    }
                    live_row(ui, row, &data.entries[idx], icons, actions);
                }
            }
            y += card_h + 20.0;
        }

        // Date-grouped finished / interrupted downloads.
        let today = local_day(data.now, data.offset);
        for g in &state.view.groups {
            let heading = day_heading(g.day, today);
            let head_r = Rect::xywh(x + 2.0, y, w - 4.0, 22.0);
            ui.g.text_ex(head_r, &heading, 12.5, theme::text_dim(), Align::Left, true, true);
            if g.items.len() > 1 {
                let count_s = format!("{} items", g.items.len());
                ui.g.text_ex(head_r, &count_s, 11.5, theme::text_faint(), Align::Right, false, true);
            }
            y += 28.0;

            let card_h = g.items.len() as f32 * ROW_H;
            let card = Rect::xywh(x, y, w, card_h);
            if card.b >= full.t - 100.0 && card.t <= full.b + 100.0 {
                kit::panel(ui, card);
                for (row_i, &entry_idx) in g.items.iter().enumerate() {
                    let row = Rect::xywh(x, y + row_i as f32 * ROW_H, w, ROW_H);
                    if row.b < full.t - ROW_H || row.t > full.b + ROW_H {
                        continue;
                    }
                    if row_i > 0 {
                        let sep = row.t.round() + 0.5;
                        // Inset hairline divider aligned with the text (Chrome / macOS style).
                        ui.g.line(
                            pt(x + PAD_X + ICON + 14.0, sep),
                            pt(x + w - PAD_X, sep),
                            theme::divider(),
                            1.0,
                        );
                    }
                    let entry = &data.entries[entry_idx];
                    let file_exists = state.exists.get(&entry.id).copied().unwrap_or(false);
                    let just_copied = state.copied.is_some_and(|(cid, _)| cid == entry.id);
                    history_row(ui, row, entry, file_exists, just_copied, data.offset, icons, actions);
                }
            }
            y += card_h + 20.0;
        }
    }

    if data.summary.transferring || live_count > 0 {
        ui.request_frame_after(Duration::from_millis(250));
    }

    let content_h = (y - top) + 48.0;
    state.scroll.end(ui, full, content_h, real);
}

#[allow(clippy::too_many_arguments)]
fn header_bar(
    ui: &mut Ui,
    x: f32,
    y: f32,
    w: f32,
    state: &mut DownloadsState,
    data: &DownloadsData<'_>,
    total: usize,
    finished: usize,
    actions: &mut Vec<AppAction>,
) -> f32 {
    let h = 36.0;
    let cy = y + h / 2.0;

    // Right-hand controls laid out right-to-left so we know exact space left for the title.
    let mut right = x + w;

    // Settings drawer toggle (gear icon).
    let gear_r = Rect::xywh(right - 32.0, cy - 16.0, 32.0, 32.0);
    let gear_id = id_of("dl-settings-btn");
    let gear_resp = ui.interact(gear_id, gear_r);
    ui.tooltip(gear_id, gear_r, "Download settings");
    let (gh, gp) = ui.hover_press(gear_id, &gear_resp);
    if state.show_settings {
        ui.g.fill_rect(gear_r, 8.0, theme::selected());
    }
    if gh > 0.0 {
        ui.g.fill_rect(gear_r, 8.0, wash(gh, gp));
    }
    let gear_col = if state.show_settings {
        theme::accent()
    } else {
        theme::icon().lerp(theme::text(), gh)
    };
    icons::gear(&mut ui.g, gear_r.center(), 15.5, gear_col);
    if data.parallel_restart_needed {
        ui.g.fill_circle(pt(gear_r.r - 6.0, gear_r.t + 6.0), 3.0, theme::warn());
    }
    if gear_resp.clicked {
        state.show_settings = !state.show_settings;
    }
    right = gear_r.l - 4.0;

    // Open downloads folder button.
    let folder_r = Rect::xywh(right - 32.0, cy - 16.0, 32.0, 32.0);
    let folder_id = id_of("dl-open-folder");
    let folder_resp = ui.interact(folder_id, folder_r);
    ui.tooltip(folder_id, folder_r, "Open downloads folder");
    let (fh, fp) = ui.hover_press(folder_id, &folder_resp);
    if fh > 0.0 {
        ui.g.fill_rect(folder_r, 8.0, wash(fh, fp));
    }
    icons::folder(&mut ui.g, folder_r.center(), 15.5, theme::icon().lerp(theme::text(), fh));
    if folder_resp.clicked {
        actions.push(AppAction::OpenDownloadFolder);
    }
    right = folder_r.l - 8.0;

    // Clear history control (ghost text button with clean inline confirmation).
    if finished > 0 {
        if state.confirm_clear {
            let cancel_w = 62.0;
            let cancel_r = Rect::xywh(right - cancel_w, cy - 14.0, cancel_w, 28.0);
            if button(ui, id_of("dl-clear-no"), cancel_r, "Cancel", true) {
                state.confirm_clear = false;
            }
            let confirm_w = 80.0;
            let confirm_r = Rect::xywh(cancel_r.l - 6.0 - confirm_w, cy - 14.0, confirm_w, 28.0);
            if kit::danger_button(ui, id_of("dl-clear-yes"), confirm_r, "Clear all") {
                actions.push(AppAction::ClearFinishedDownloads);
                state.confirm_clear = false;
            }
            right = confirm_r.l - 12.0;
        } else {
            let label = if data.summary.active + data.summary.paused > 0 {
                "Clear finished"
            } else {
                "Clear all"
            };
            let btn_w = ui.g.measure(label, 12.5, false) + 20.0;
            let btn_r = Rect::xywh(right - btn_w, cy - 14.0, btn_w, 28.0);
            let cid = id_of("dl-clear-btn");
            let resp = ui.interact(cid, btn_r);
            let (ch, cp) = ui.hover_press(cid, &resp);
            if ch > 0.0 {
                ui.g.fill_rect(btn_r, 8.0, wash(ch, cp));
            }
            ui.g.text_ex(
                btn_r,
                label,
                12.5,
                theme::text_dim().lerp(theme::text(), ch),
                Align::Center,
                false,
                true,
            );
            if resp.clicked {
                state.confirm_clear = true;
            }
            right = btn_r.l - 10.0;
        }
    }

    // Left title + inline compact status badge.
    let title = "Downloads";
    let title_w = ui.g.measure(title, 22.0, true);
    let title_r = Rect::ltrb(x, y, (x + title_w + 4.0).min(right), y + h);
    ui.g.text_ex(title_r, title, 22.0, theme::text(), Align::Left, true, true);

    let mut bx = x + title_w + 12.0;
    if data.summary.active > 0 {
        let badge_txt = if data.summary.total_speed_bps > 0 {
            format!("{} active · {}", data.summary.active, format_speed(data.summary.total_speed_bps))
        } else {
            format!("{} active", data.summary.active)
        };
        bx = status_pill(ui, bx, cy, right, &badge_txt, theme::accent());
    } else if data.summary.paused > 0 {
        let badge_txt = format!("{} paused", data.summary.paused);
        bx = status_pill(ui, bx, cy, right, &badge_txt, theme::warn());
    } else if total > 0 && bx + 64.0 < right {
        let count_s = if total == 1 {
            "1 item".to_string()
        } else {
            format!("{total} items")
        };
        ui.g.text_ex(
            Rect::ltrb(bx, y + 3.0, right, y + h),
            &count_s,
            12.5,
            theme::text_faint(),
            Align::Left,
            false,
            true,
        );
        bx += ui.g.measure(&count_s, 12.5, false) + 10.0;
    }

    if data.incognito && bx + 78.0 < right {
        let _ = status_pill(ui, bx, cy, right, "Incognito", theme::text_dim());
    }

    y + h
}

fn status_pill(ui: &mut Ui, x: f32, cy: f32, max_r: f32, text: &str, col: Color) -> f32 {
    let pw = ui.g.measure(text, 11.5, true) + 16.0;
    if x + pw > max_r {
        return x;
    }
    let r = Rect::xywh(x, cy - 10.5, pw, 21.0);
    ui.g.fill_rect(r, 10.5, col.mul_alpha(0.13));
    ui.g.text_ex(r, text, 11.5, col, Align::Center, true, true);
    r.r + 8.0
}

fn search_bar(ui: &mut Ui, rect: Rect, text: &mut String) {
    for ch in std::mem::take(&mut ui.typed).chars() {
        match ch {
            '\u{8}' => {
                text.pop();
            }
            '\u{1b}' => text.clear(),
            c if !c.is_control() && text.chars().count() < 120 => text.push(c),
            _ => {}
        }
    }

    let cy = rect.center().y;
    let rad = 10.0;
    ui.g.fill_rect(rect, rad, theme::field());
    if text.is_empty() {
        ui.g.stroke_rect(rect, rad, theme::card_border().lerp(theme::border(), 0.45), 1.0);
    } else {
        ui.g.stroke_rect(rect, rad, theme::accent().mul_alpha(0.75), 1.4);
    }
    icons::search(&mut ui.g, pt(rect.l + 18.0, cy), 14.0, theme::text_dim());

    let left = rect.l + 38.0;
    let right = rect.r - 38.0;
    let line = Rect::ltrb(left, cy - 11.0, right, cy + 11.0);
    if text.is_empty() {
        ui.g.text_ex(line, "Search downloads", 13.5, theme::text_faint(), Align::Left, false, true);
    } else {
        ui.g.text_ex(line, text, 13.5, theme::text(), Align::Left, false, true);
    }
    let caret_x = (left + ui.g.measure(text, 13.5, false)).min(right);
    if ((ui.time / 0.5) as u64).is_multiple_of(2) {
        ui.g.line(pt(caret_x + 1.0, cy - 8.5), pt(caret_x + 1.0, cy + 8.5), theme::text(), 1.2);
    }
    ui.request_frame_after(Duration::from_millis(500));

    if !text.is_empty() {
        let clear = Rect::xywh(rect.r - 33.0, cy - 13.0, 26.0, 26.0);
        let clear_id = id_of("dl-search-clear");
        ui.tooltip(clear_id, clear, "Clear search");
        if icon_button(ui, clear_id, clear, true, |g, c, col| icons::close(g, c, 9.5, col)).clicked {
            text.clear();
        }
    }
}

fn settings_drawer(
    ui: &mut Ui,
    rect: Rect,
    state: &mut DownloadsState,
    data: &DownloadsData<'_>,
    actions: &mut Vec<AppAction>,
) {
    kit::panel(ui, rect);

    // Row 1: Save location.
    let row1 = Rect::xywh(rect.l, rect.t, rect.w(), 50.0);
    let cy1 = row1.center().y;
    let mut right = row1.r - PAD_X;

    let change_r = Rect::xywh(right - 72.0, cy1 - 14.0, 72.0, 28.0);
    if button(ui, id_of("dl-dir-change"), change_r, "Change", true) {
        actions.push(AppAction::ChooseDownloadFolder);
    }
    right = change_r.l - 6.0;

    if data.custom_dir.is_some_and(|s| !s.trim().is_empty()) {
        let reset_r = Rect::xywh(right - 60.0, cy1 - 14.0, 60.0, 28.0);
        let rid = id_of("dl-dir-reset");
        let resp = ui.interact(rid, reset_r);
        let (h, p) = ui.hover_press(rid, &resp);
        if h > 0.0 {
            ui.g.fill_rect(reset_r, 8.0, wash(h, p));
        }
        ui.g.text_ex(
            reset_r,
            "Reset",
            12.5,
            theme::text_dim().lerp(theme::text(), h),
            Align::Center,
            false,
            true,
        );
        if resp.clicked {
            actions.push(AppAction::ResetDownloadFolder);
        }
        right = reset_r.l - 8.0;
    }

    let left = row1.l + PAD_X;
    icons::folder(&mut ui.g, pt(left + 9.0, cy1), 14.5, theme::text_dim());
    let label_l = left + 26.0;
    let label_w = ui.g.measure("Location", 12.5, true);
    ui.g.text_ex(
        Rect::ltrb(label_l, row1.t, label_l + label_w + 4.0, row1.b),
        "Location",
        12.5,
        theme::text_dim(),
        Align::Left,
        true,
        true,
    );
    let path_str = match data.custom_dir {
        Some(custom) if !custom.trim().is_empty() => custom,
        _ => state.default_dir_label(),
    };
    let path_l = label_l + label_w + 12.0;
    if right > path_l + 30.0 {
        ui.g.text_ex(
            Rect::ltrb(path_l, row1.t, right - 8.0, row1.b),
            path_str,
            12.5,
            theme::text(),
            Align::Left,
            false,
            true,
        );
    }

    // Divider between row 1 and row 2.
    let sep = row1.b.round() + 0.5;
    ui.g.line(
        pt(rect.l + PAD_X, sep),
        pt(rect.r - PAD_X, sep),
        theme::divider(),
        1.0,
    );

    // Row 2: Parallel downloading toggle.
    let row2 = Rect::ltrb(rect.l, row1.b, rect.r, rect.b);
    let cy2 = row2.center().y;
    let toggle_x = row2.r - PAD_X - 36.0;
    if toggle(
        ui,
        id_of("dl-parallel"),
        pt(toggle_x, cy2 - 10.0),
        data.parallel_downloads,
    ) {
        actions.push(AppAction::SetParallelDownloads(!data.parallel_downloads));
    }

    let text_r = toggle_x - 16.0;
    ui.g.text_ex(
        Rect::ltrb(left, row2.t + 10.0, text_r, row2.t + 28.0),
        "Parallel downloading",
        13.0,
        theme::text(),
        Align::Left,
        true,
        true,
    );
    let (sub, sub_col) = if data.parallel_restart_needed {
        ("Restart Terse for this change to take effect", theme::warn())
    } else {
        ("Accelerate large files using concurrent download streams", theme::text_faint())
    };
    ui.g.text_ex(
        Rect::ltrb(left, row2.t + 29.0, text_r, row2.b - 6.0),
        sub,
        11.5,
        sub_col,
        Align::Left,
        false,
        true,
    );
}

fn filter_tabs(
    ui: &mut Ui,
    x: f32,
    y: f32,
    w: f32,
    state: &mut DownloadsState,
    live_count: usize,
    populated_cats: &[(FileCategory, usize)],
) -> f32 {
    let mut items: Vec<(Filter, String)> = Vec::with_capacity(populated_cats.len() + 2);
    items.push((Filter::All, "All".to_string()));
    if live_count > 0 {
        items.push((Filter::Active, format!("Active ({live_count})")));
    }
    for &(cat, count) in populated_cats {
        items.push((Filter::Category(cat), format!("{} ({count})", cat.label())));
    }

    let (mut cx, mut cy) = (x, y);
    for (i, (filt, label)) in items.iter().enumerate() {
        let on = *filt == state.filter;
        let pw = ui.g.measure(label, 12.5, on) + 22.0;
        if cx > x && cx + pw > x + w {
            cx = x;
            cy += FILTER_H + 6.0;
        }
        let r = Rect::xywh(cx, cy, pw, FILTER_H);
        let id = id_of(("dl-tab", i));
        let resp = ui.interact(id, r);
        let (h, p) = ui.hover_press(id, &resp);
        if on {
            ui.g.fill_rect(r, 8.0, theme::selected());
        } else if h > 0.0 {
            ui.g.fill_rect(r, 8.0, wash(h, p));
        }
        let col = if on {
            theme::accent()
        } else {
            theme::text_dim().lerp(theme::text(), h)
        };
        ui.g.text_ex(r, label, 12.5, col, Align::Center, on, false);
        if resp.clicked {
            state.filter = *filt;
        }
        cx = r.r + 4.0;
    }
    cy + FILTER_H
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

    let text_l = icon_r.r + 14.0;
    let text_r = (controls_l - 20.0).max(text_l + 80.0);

    // Name.
    ui.g.text_ex(
        Rect::ltrb(text_l, cy - 26.0, text_r, cy - 8.0),
        &entry.filename,
        13.5,
        theme::text(),
        Align::Left,
        true,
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

    // Telemetry: amount on the left, speed and time left (or state) on the right.
    let amount = match (entry.total_bytes, entry.received_bytes) {
        (Some(total), 0) if !paused => format!("Starting \u{00b7} {}", format_bytes(total)),
        (Some(total), got) => format!("{} of {}", format_bytes(got), format_bytes(total)),
        (None, got) if got > 0 => format_bytes(got),
        _ if paused => String::new(),
        _ => "Starting\u{2026}".to_string(),
    };
    let status = if paused {
        "Paused".to_string()
    } else {
        let mut parts = Vec::with_capacity(2);
        if entry.speed_bps > 0 {
            parts.push(format_speed(entry.speed_bps));
        }
        if let Some(eta) = entry.eta_secs {
            parts.push(format_eta(eta));
        }
        parts.join(" \u{00b7} ")
    };
    let meta = Rect::ltrb(text_l, cy + 8.0, text_r, cy + 25.0);
    let status_w = if status.is_empty() { 0.0 } else { ui.g.measure(&status, 12.0, false) + 12.0 };
    let status_col = if paused { theme::warn() } else { theme::text_faint() };
    ui.g.text_ex(
        Rect::ltrb(meta.l, meta.t, (meta.r - status_w).max(meta.l + 40.0), meta.b),
        &amount,
        12.0,
        theme::text_dim(),
        Align::Left,
        false,
        true,
    );
    if !status.is_empty() {
        ui.g.text_ex(meta, &status, 12.0, status_col, Align::Right, false, true);
    }
}

/// One finished or interrupted download. At rest it shows only the file's native icon, its name,
/// one quiet metadata line and the time. On hover the time gives way to the row's actions
/// (Linear / Gmail style), so a long list stays calm and scannable.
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
        let inset = Rect::ltrb(row.l + 5.0, row.t + 3.0, row.r - 5.0, row.b - 3.0);
        ui.g.fill_rect(inset, 9.0, wash(h * 0.85, p));
    }

    // Native icon; faded when there is no file to open.
    let icon_r = Rect::xywh(row.l + PAD_X, cy - ICON / 2.0, ICON, ICON);
    file_icon(ui, icons, icon_r, entry, file_exists, if can_open { 1.0 } else { 0.4 });

    // Name and metadata, kept clear of the action strip so nothing reflows on hover.
    let text_l = icon_r.r + 14.0;
    let text_r = (prim_r.l - 10.0).max(text_l + 60.0);
    let name_col = if can_open { theme::text() } else { theme::text_dim() };
    ui.g.text_ex(
        Rect::ltrb(text_l, cy - 19.0, text_r, cy - 1.0),
        &entry.filename,
        13.5,
        name_col,
        Align::Left,
        true,
        true,
    );

    let host = host_of(&entry.url).map(|h| h.trim_start_matches("www.").to_string());
    let size = entry.total_bytes.unwrap_or(entry.received_bytes);
    let (status, status_col) = match entry.state {
        DownloadState::Failed => (
            Some(match entry.reason.as_deref() {
                Some(r) if !r.is_empty() => format!("Failed \u{2013} {r}"),
                _ => "Failed".to_string(),
            }),
            theme::danger(),
        ),
        DownloadState::Canceled => (Some("Canceled".to_string()), theme::text_dim()),
        DownloadState::Completed if !file_exists => (Some("Deleted".to_string()), theme::text_dim()),
        _ => (None, theme::text_dim()),
    };
    let mut rest = Vec::with_capacity(2);
    if size > 0 && status.is_none() {
        rest.push(format_bytes(size));
    }
    if let Some(h) = host {
        rest.push(h);
    }
    let rest = rest.join(" \u{00b7} ");
    let meta_r = Rect::ltrb(text_l, cy + 1.0, text_r, cy + 18.0);
    let mut meta_l = text_l;
    if let Some(status) = status.as_deref() {
        let sw = ui.g.measure(status, 12.0, false).min(text_r - text_l);
        ui.g.text_ex(Rect::ltrb(meta_l, meta_r.t, meta_l + sw + 1.0, meta_r.b), status, 12.0, status_col, Align::Left, false, true);
        meta_l += sw;
        if !rest.is_empty() {
            meta_l += 1.0;
        }
    }
    if !rest.is_empty() && meta_l + 24.0 < text_r {
        let rest = if status.is_some() { format!(" \u{00b7} {rest}") } else { rest };
        ui.g.text_ex(Rect::ltrb(meta_l, meta_r.t, text_r, meta_r.b), &rest, 12.0, theme::text_faint(), Align::Left, false, true);
    }

    // Time at rest; fades out as the actions fade in.
    if reveal < 1.0 {
        let stamp = entry.completed_at.unwrap_or(entry.started_at);
        let time_r = Rect::ltrb(prim_r.l, row.t, row.r - PAD_X, row.b);
        let col = theme::text_faint().mul_alpha(1.0 - reveal);
        ui.g.text_ex(time_r, &clock12(stamp, offset), 12.0, col, Align::Right, false, true);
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


/// Returns true if the user clicked "Clear filters".
#[allow(clippy::too_many_arguments)]
fn empty_state(
    ui: &mut Ui,
    x: f32,
    y: f32,
    w: f32,
    total: usize,
    default_dir: &str,
    filter: Filter,
    query: &str,
) -> bool {
    let cx = x + w / 2.0;
    let cy = y + 66.0;
    ui.g.fill_circle(pt(cx, cy), 28.0, theme::card());
    ui.g.stroke_circle(pt(cx, cy), 28.0, theme::card_border(), 1.0);
    if total == 0 {
        icons::download(&mut ui.g, pt(cx, cy), 22.0, theme::text_dim());
    } else {
        icons::search(&mut ui.g, pt(cx, cy), 20.0, theme::text_dim());
    }

    let (title, body) = if total == 0 {
        (
            "No downloads yet".to_string(),
            format!("Files you download appear here · saving to {default_dir}"),
        )
    } else if !query.trim().is_empty() {
        (
            format!("No downloads match “{}”", query.trim()),
            "Try a different filename, domain, or file type.".to_string(),
        )
    } else {
        let label = match filter {
            Filter::All => "downloads",
            Filter::Active => "active downloads",
            Filter::Category(c) => c.label(),
        };
        (
            format!("No {label}"),
            "Try switching filters or clearing your search.".to_string(),
        )
    };

    ui.g.text_ex(
        Rect::xywh(x, cy + 40.0, w, 24.0),
        &title,
        15.0,
        theme::text(),
        Align::Center,
        true,
        true,
    );
    ui.g.text_ex(
        Rect::xywh(x, cy + 66.0, w, 20.0),
        &body,
        12.5,
        theme::text_faint(),
        Align::Center,
        false,
        true,
    );

    if total > 0 && (!query.trim().is_empty() || filter != Filter::All) {
        let btn_r = Rect::xywh(cx - 56.0, cy + 98.0, 112.0, 30.0);
        return button(ui, id_of("dl-empty-reset"), btn_r, "Clear filters", true);
    }
    false
}
