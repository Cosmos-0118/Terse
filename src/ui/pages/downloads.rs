//! Downloads page (`terse://downloads`): live transfers, search, category filters,
//! date-grouped download history, and download folder / parallel-downloading controls.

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

const CONTENT_MAX: f32 = 880.0;
const LIVE_CARD_H: f32 = 86.0;
const ROW_H: f32 = 66.0;
const PAD_X: f32 = 16.0;
const PREFS_H: f32 = 52.0;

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
}

#[derive(Default)]
pub struct DownloadsState {
    scroll: Scroll,
    query: String,
    filter: Filter,
    confirm_clear: bool,
    view: View,
    /// Cached `Path::exists` results for completed entries, refreshed on revision change or ~3s.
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

        for (i, e) in data.entries.iter().enumerate().rev() {
            let filter_ok = match self.filter {
                Filter::All => true,
                Filter::Active => e.state.is_live(),
                Filter::Category(cat) => e.category() == cat,
            };
            if !filter_ok {
                continue;
            }
            if !needle.is_empty() {
                let in_name = e.filename.to_ascii_lowercase().contains(&needle);
                let in_url = e.url.to_ascii_lowercase().contains(&needle);
                let in_cat = e.category().label().to_ascii_lowercase().contains(&needle);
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
        };
    }

    fn refresh_exists(&mut self, data: &DownloadsData<'_>) {
        let stale = self.exists_rev != data.revision
            || self
                .exists_at
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(3));
        if !stale {
            return;
        }
        self.exists.clear();
        for e in data.entries {
            if e.state == DownloadState::Completed {
                self.exists.insert(e.id, !e.path.is_empty() && Path::new(&e.path).exists());
            }
        }
        self.exists_rev = data.revision;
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
    let top = full.t + kit::TOP_PAD - state.scroll.offset;
    let mut y = top;

    // Header
    let total = data.entries.len();
    let finished = data.entries.iter().filter(|e| e.state.is_finished()).count();
    let subtitle = if data.incognito {
        if total == 0 {
            "Incognito \u{00B7} Files stay on disk; this list clears when you close the window".to_string()
        } else {
            format!("{} \u{00B7} Clears when this Incognito window closes", build_subtitle(total, data.summary))
        }
    } else {
        build_subtitle(total, data.summary)
    };
    let reserve = if w < 560.0 {
        0.0
    } else if state.confirm_clear {
        390.0
    } else {
        260.0
    };
    let head_b = kit::header(
        ui,
        x,
        w,
        y,
        reserve,
        "Downloads",
        &subtitle,
        |g, c, col| icons::download(g, c, 22.0, col),
    );
    if w >= 560.0 {
        header_controls(ui, x + w, y + 5.0, state, finished, actions);
        y = head_b + 18.0;
    } else {
        y = head_b + 10.0;
        header_controls(ui, x + w, y, state, finished, actions);
        y += 32.0 + 14.0;
    }
    // Download preferences strip (save location + parallel downloading toggle).
    prefs_strip(ui, Rect::xywh(x, y, w, PREFS_H), state, &data, actions);
    y += PREFS_H + 14.0;

    // Search + category chips.
    kit::search_field(
        ui,
        id_of("dl-search"),
        Rect::xywh(x, y, w, 42.0),
        &mut state.query,
        "Search downloads",
    );
    y += 42.0 + 12.0;

    let live_count = data.summary.active + data.summary.paused;
    if live_count == 0 && state.filter == Filter::Active {
        state.filter = Filter::All;
    }
    let mut filter_options: Vec<(Filter, String)> = Vec::with_capacity(8);
    filter_options.push((Filter::All, "All".to_string()));
    if live_count > 0 {
        filter_options.push((Filter::Active, format!("Active ({live_count})")));
    }
    for cat in FileCategory::ALL {
        filter_options.push((Filter::Category(cat), cat.label().to_string()));
    }
    let chips: Vec<(String, bool)> = filter_options
        .iter()
        .map(|(f, label)| (label.clone(), *f == state.filter))
        .collect();
    let (chips_b, hit) = kit::chip_row(ui, "dl-filter", x, y, w, &chips);
    if let Some(i) = hit {
        state.filter = filter_options[i].0;
    }
    y = chips_b + 10.0;

    state.refresh(&data);
    state.refresh_exists(&data);

    if state.view.matches == 0 {
        empty_state(ui, x, y, w, total, state.filter, &state.query);
        y += 220.0;
    } else {
        // 1. Pinned active / paused downloads.
        if !state.view.live.is_empty() {
            let head_r = Rect::xywh(x + 4.0, y + 6.0, w - 8.0, 22.0);
            ui.g.text_ex(head_r, "In progress", 13.0, theme::text_dim(), Align::Left, true, true);
            if data.summary.total_speed_bps > 0 {
                let spd = format_speed(data.summary.total_speed_bps);
                ui.g.text_ex(head_r, &spd, 12.5, theme::accent(), Align::Right, true, true);
            }
            y += 34.0;

            for &idx in &state.view.live {
                let entry = &data.entries[idx];
                let card = Rect::xywh(x, y, w, LIVE_CARD_H);
                if card.b >= full.t - 80.0 && card.t <= full.b + 80.0 {
                    live_card(ui, card, entry, actions);
                }
                y += LIVE_CARD_H + 10.0;
            }
            y += 8.0;
        }

        // 2. Date-grouped completed / interrupted / canceled downloads.
        let today = local_day(data.now, data.offset);
        for g in &state.view.groups {
            let heading = day_heading(g.day, today);
            ui.g.text_ex(
                Rect::xywh(x + 4.0, y + 6.0, w - 8.0, 22.0),
                &heading,
                13.0,
                theme::text_dim(),
                Align::Left,
                true,
                true,
            );
            y += 34.0;

            let card_h = g.items.len() as f32 * ROW_H;
            let card = Rect::xywh(x, y, w, card_h);
            if card.b >= full.t - 80.0 && card.t <= full.b + 80.0 {
                kit::panel(ui, card);
                for (row_i, &entry_idx) in g.items.iter().enumerate() {
                    let row = Rect::xywh(x, y + row_i as f32 * ROW_H, w, ROW_H);
                    if row.b < full.t - ROW_H || row.t > full.b + ROW_H {
                        continue;
                    }
                    if row_i > 0 {
                        let sep = row.t.round() + 0.5;
                        ui.g.line(
                            pt(x + PAD_X, sep),
                            pt(x + w - PAD_X, sep),
                            theme::divider(),
                            1.0,
                        );
                    }
                    let entry = &data.entries[entry_idx];
                    let file_exists = state.exists.get(&entry.id).copied().unwrap_or(false);
                    let just_copied = state.copied.is_some_and(|(cid, _)| cid == entry.id);
                    history_row(ui, row, entry, file_exists, just_copied, data.offset, actions);
                }
            }
            y += card_h + 18.0;
        }
    }

    // Periodic refresh while any download is live so ETA/speed feels crisp.
    if data.summary.transferring {
        ui.request_frame_after(Duration::from_millis(250));
    }

    let content_h = (y - top) + 2.0 * kit::TOP_PAD;
    state.scroll.end(ui, full, content_h, real);
}

fn build_subtitle(total: usize, summary: DownloadSummary) -> String {
    if summary.active > 0 {
        let mut parts = vec![if summary.active == 1 {
            "1 active".to_string()
        } else {
            format!("{} active", summary.active)
        }];
        if summary.total_speed_bps > 0 {
            parts.push(format_speed(summary.total_speed_bps));
        }
        if total > summary.active {
            parts.push(format!("{total} total"));
        }
        return parts.join(" · ");
    }
    if summary.paused > 0 {
        return format!("{} paused · {total} total", summary.paused);
    }
    match total {
        0 => "Files you download will appear here".to_string(),
        1 => "1 file · saved on this device".to_string(),
        n => format!("{n} files · saved on this device"),
    }
}

fn header_controls(
    ui: &mut Ui,
    right: f32,
    y: f32,
    state: &mut DownloadsState,
    finished: usize,
    actions: &mut Vec<AppAction>,
) {
    let h = 32.0;
    if state.confirm_clear {
        let cancel_r = Rect::xywh(right - 78.0, y, 78.0, h);
        let confirm_r = Rect::xywh(cancel_r.l - 8.0 - 118.0, y, 118.0, h);
        let prompt = Rect::xywh(confirm_r.l - 138.0, y, 130.0, h);
        ui.g.text_ex(prompt, "Clear finished?", 13.0, theme::text_dim(), Align::Right, false, true);
        if kit::danger_button(ui, id_of("dl-clear-yes"), confirm_r, "Clear list") {
            actions.push(AppAction::ClearFinishedDownloads);
            state.confirm_clear = false;
        }
        if button(ui, id_of("dl-clear-no"), cancel_r, "Cancel", true) {
            state.confirm_clear = false;
        }
    } else {
        let clear_r = Rect::xywh(right - 122.0, y, 122.0, h);
        let folder_r = Rect::xywh(clear_r.l - 8.0 - 114.0, y, 114.0, h);
        if button(ui, id_of("dl-open-dir"), folder_r, "Open folder", true) {
            actions.push(AppAction::OpenDownloadFolder);
        }
        if button(ui, id_of("dl-clear"), clear_r, "Clear finished", finished > 0) {
            state.confirm_clear = true;
        }
    }
}

fn prefs_strip(
    ui: &mut Ui,
    rect: Rect,
    state: &mut DownloadsState,
    data: &DownloadsData<'_>,
    actions: &mut Vec<AppAction>,
) {
    kit::panel(ui, rect);
    let cy = rect.center().y;
    let show_parallel = rect.w() >= 640.0;

    // Right-to-left controls.
    let mut right = rect.r - PAD_X;
    if show_parallel {
        let tog_x = right - 36.0;
        if toggle(ui, id_of("dl-parallel"), pt(tog_x, cy - 10.0), data.parallel_downloads) {
            actions.push(AppAction::SetParallelDownloads(!data.parallel_downloads));
        }
        let label = if data.parallel_restart_needed {
            "Parallel (restart)"
        } else {
            "Parallel"
        };
        let lw = ui.g.measure(label, 12.5, false) + 8.0;
        let lbl_r = Rect::xywh(tog_x - 8.0 - lw, rect.t, lw, rect.h());
        let lbl_col = if data.parallel_restart_needed {
            theme::warn()
        } else {
            theme::text_dim()
        };
        ui.g.text_ex(lbl_r, label, 12.5, lbl_col, Align::Right, false, true);
        let sep_x = (lbl_r.l - 12.0).round() + 0.5;
        ui.g.line(pt(sep_x, rect.t + 12.0), pt(sep_x, rect.b - 12.0), theme::divider(), 1.0);
        right = sep_x - 12.0;
    }

    if data.custom_dir.is_some() {
        let reset_r = Rect::xywh(right - 64.0, cy - 15.0, 64.0, 30.0);
        if button(ui, id_of("dl-dir-reset"), reset_r, "Reset", true) {
            actions.push(AppAction::ResetDownloadFolder);
        }
        right = reset_r.l - 6.0;
    }
    let change_r = Rect::xywh(right - 80.0, cy - 15.0, 80.0, 30.0);
    if button(ui, id_of("dl-dir-change"), change_r, "Change", true) {
        actions.push(AppAction::ChooseDownloadFolder);
    }
    right = change_r.l - 12.0;

    // Left: folder icon + path.
    icons::folder(&mut ui.g, pt(rect.l + PAD_X + 9.0, cy), 16.0, theme::text_dim());
    let prefix = "Save to";
    let pw = ui.g.measure(prefix, 12.5, true);
    let px = rect.l + PAD_X + 26.0;
    ui.g.text_ex(
        Rect::ltrb(px, rect.t, px + pw + 6.0, rect.b),
        prefix,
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
    let path_l = px + pw + 10.0;
    if right > path_l + 30.0 {
        ui.g.text_ex(
            Rect::ltrb(path_l, rect.t, right, rect.b),
            path_str,
            13.0,
            theme::text(),
            Align::Left,
            false,
            true,
        );
    }
}

fn live_card(ui: &mut Ui, card: Rect, entry: &DownloadEntry, actions: &mut Vec<AppAction>) {
    kit::panel(ui, card);

    let paused = entry.state == DownloadState::Paused;
    let accent = if paused { theme::warn() } else { theme::accent() };

    // Left file-category badge.
    let badge = Rect::xywh(card.l + PAD_X, card.center().y - 21.0, 42.0, 42.0);
    ui.g.fill_rect(badge, 10.0, accent.mul_alpha(0.14));
    icons::file_category(&mut ui.g, badge.center(), 20.0, accent, entry.category());

    // Right action buttons: Cancel + Pause/Resume.
    let btn_sz = 32.0;
    let cy = card.center().y;
    let cancel_r = Rect::xywh(card.r - PAD_X - btn_sz, cy - btn_sz / 2.0, btn_sz, btn_sz);
    if icon_button(ui, id_of(("dl-cancel", entry.id)), cancel_r, true, |g, c, col| {
        icons::close(g, c, 12.0, col)
    })
    .clicked
    {
        actions.push(AppAction::CancelDownload(entry.id));
    }

    let mut content_r = cancel_r.l - 10.0;
    let can_toggle = entry.state == DownloadState::InProgress || (paused && entry.can_resume);
    if can_toggle {
        let toggle_r = Rect::xywh(cancel_r.l - 4.0 - btn_sz, cy - btn_sz / 2.0, btn_sz, btn_sz);
        if icon_button(
            ui,
            id_of(("dl-toggle", entry.id)),
            toggle_r,
            true,
            |g, c, col| {
                if paused {
                    icons::play(g, c, 14.0, col);
                } else {
                    icons::pause(g, c, 14.0, col);
                }
            },
        )
        .clicked
        {
            if paused {
                actions.push(AppAction::ResumeDownload(entry.id));
            } else {
                actions.push(AppAction::PauseDownload(entry.id));
            }
        }
        content_r = toggle_r.l - 14.0;
    }

    let text_l = badge.r + 14.0;
    let text_w = (content_r - text_l).max(80.0);

    // Top line: filename + percentage / status badge.
    let pct_label = if paused {
        "Paused".to_string()
    } else if let Some(p) = entry.progress() {
        format!("{}%", (p * 100.0).round() as u32)
    } else {
        "Downloading".to_string()
    };
    let pct_w = ui.g.measure(&pct_label, 12.5, true) + 6.0;
    let name_r = Rect::ltrb(text_l, card.t + 13.0, (content_r - pct_w - 8.0).max(text_l + 40.0), card.t + 33.0);
    ui.g.text_ex(name_r, &entry.filename, 14.0, theme::text(), Align::Left, true, true);
    ui.g.text_ex(
        Rect::ltrb(content_r - pct_w, card.t + 14.0, content_r, card.t + 33.0),
        &pct_label,
        12.5,
        accent,
        Align::Right,
        true,
        true,
    );

    // Middle line: bytes · speed · ETA · host.
    let mut meta = Vec::with_capacity(4);
    if let Some(total) = entry.total_bytes {
        meta.push(format!("{} of {}", format_bytes(entry.received_bytes), format_bytes(total)));
    } else if entry.received_bytes > 0 {
        meta.push(format_bytes(entry.received_bytes));
    } else {
        meta.push("Starting…".to_string());
    }
    if !paused && entry.speed_bps > 0 {
        meta.push(format_speed(entry.speed_bps));
    }
    if !paused
        && let Some(eta) = entry.eta_secs
    {
        meta.push(format_eta(eta));
    }
    if let Some(host) = host_of(&entry.url) {
        meta.push(host);
    }
    let meta_str = meta.join(" · ");
    ui.g.text_ex(
        Rect::ltrb(text_l, card.t + 35.0, content_r, card.t + 53.0),
        &meta_str,
        12.0,
        theme::text_dim(),
        Align::Left,
        false,
        true,
    );

    // Bottom progress bar.
    let bar = Rect::xywh(text_l, card.b - 19.0, text_w, 5.0);
    ui.g.fill_rect(bar, 2.5, theme::divider());
    if let Some(p) = entry.progress() {
        let eased = ui.anim(id_of(("dl-bar", entry.id)), p, 0.14);
        let fill_w = (bar.w() * eased).clamp(5.0, bar.w());
        ui.g.fill_rect(Rect::xywh(bar.l, bar.t, fill_w, bar.h()), 2.5, accent);
    } else if !paused {
        // Smooth sliding indeterminate pill when server didn't send Content-Length.
        let seg_w = (bar.w() * 0.28).clamp(36.0, 120.0);
        let phase = ((ui.time * 0.65) % 1.0) as f32;
        let x0 = bar.l - seg_w + (bar.w() + seg_w) * phase;
        ui.g.push_clip(bar);
        ui.g.fill_rect(Rect::xywh(x0, bar.t, seg_w, bar.h()), 2.5, accent);
        ui.g.pop_clip();
        ui.request_animation();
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
    actions: &mut Vec<AppAction>,
) {
    let completed = entry.state == DownloadState::Completed;
    let can_open = completed && file_exists;
    let cy = row.center().y;
    let btn_sz = 30.0;

    // Action buttons registered BEFORE the row so clicks land cleanly on the buttons.
    let remove_r = Rect::xywh(row.r - PAD_X - btn_sz, cy - btn_sz / 2.0, btn_sz, btn_sz);
    let copy_r = Rect::xywh(remove_r.l - 4.0 - btn_sz, cy - btn_sz / 2.0, btn_sz, btn_sz);
    let primary_r = Rect::xywh(copy_r.l - 4.0 - btn_sz, cy - btn_sz / 2.0, btn_sz, btn_sz);

    let mut content_r = primary_r.l - 12.0;

    let rm_resp = ui.interact(id_of(("dl-rm", entry.id)), remove_r);
    let cp_resp = ui.interact(id_of(("dl-cp", entry.id)), copy_r);
    let prim_resp = ui.interact(id_of(("dl-prim", entry.id)), primary_r);

    // Optional "Open" pill button for completed files present on disk (when row is wide enough).
    let show_open_btn = can_open && row.w() >= 560.0;
    let open_r = Rect::xywh(primary_r.l - 8.0 - 62.0, cy - 14.0, 62.0, 28.0);
    let open_resp = if show_open_btn {
        content_r = open_r.l - 12.0;
        Some(ui.interact(id_of(("dl-open", entry.id)), open_r))
    } else {
        None
    };

    // Row click opens the file when available.
    let row_id = id_of(("dl-row", entry.id));
    let row_resp = ui.interact(row_id, row);
    let (h, p) = ui.hover_press(row_id, &row_resp);
    let show_actions = h > 0.01
        || rm_resp.hovered
        || cp_resp.hovered
        || prim_resp.hovered
        || open_resp.is_some_and(|r| r.hovered)
        || just_copied;
    if h > 0.0 {
        let inset = Rect::ltrb(row.l + 6.0, row.t + 4.0, row.r - 6.0, row.b - 4.0);
        ui.g.fill_rect(inset, 8.0, wash(h, p));
    }

    // Left category / status badge.
    let badge = Rect::xywh(row.l + PAD_X, cy - 19.0, 38.0, 38.0);
    let (badge_bg, badge_fg) = badge_colors(entry, file_exists);
    ui.g.fill_rect(badge, 10.0, badge_bg);
    icons::file_category(&mut ui.g, badge.center(), 18.0, badge_fg, entry.category());

    // Text lines.
    let text_l = badge.r + 14.0;
    let name_col = if can_open {
        theme::text()
    } else if entry.state == DownloadState::Failed {
        theme::text_dim()
    } else {
        theme::text_faint()
    };
    let name_rect = Rect::ltrb(text_l, row.t + 12.0, content_r, row.t + 33.0);
    ui.g.text_ex(name_rect, &entry.filename, 14.0, name_col, Align::Left, can_open, true);

    // Metadata line: status/size · host · time.
    let stamp = entry.completed_at.unwrap_or(entry.started_at);
    let time_s = clock12(stamp, offset);
    let host = host_of(&entry.url);
    let size = entry.total_bytes.unwrap_or(entry.received_bytes);

    let (status_prefix, status_col) = match entry.state {
        DownloadState::Completed if file_exists => (None, theme::text_dim()),
        DownloadState::Completed => (Some("Removed from disk"), theme::text_faint()),
        DownloadState::Canceled => (Some("Canceled"), theme::text_faint()),
        DownloadState::Failed => (
            Some(entry.reason.as_deref().unwrap_or("Failed")),
            theme::danger(),
        ),
        DownloadState::InProgress | DownloadState::Paused => (None, theme::text_dim()),
    };

    let mut tail = Vec::with_capacity(3);
    if size > 0 && entry.state != DownloadState::Canceled {
        tail.push(format_bytes(size));
    }
    if let Some(h) = host {
        tail.push(h);
    }
    tail.push(time_s);
    let tail_str = tail.join(" · ");

    let meta_y0 = row.t + 34.0;
    let meta_y1 = row.t + 53.0;
    if let Some(prefix) = status_prefix {
        let pw = ui.g.measure(prefix, 12.0, false);
        ui.g.text_ex(
            Rect::ltrb(text_l, meta_y0, (text_l + pw + 4.0).min(content_r), meta_y1),
            prefix,
            12.0,
            status_col,
            Align::Left,
            false,
            true,
        );
        let rest_l = text_l + pw + 6.0;
        if rest_l + 24.0 < content_r {
            let rest = format!("· {tail_str}");
            ui.g.text_ex(
                Rect::ltrb(rest_l, meta_y0, content_r, meta_y1),
                &rest,
                12.0,
                theme::text_faint(),
                Align::Left,
                false,
                true,
            );
        }
    } else {
        ui.g.text_ex(
            Rect::ltrb(text_l, meta_y0, content_r, meta_y1),
            &tail_str,
            12.0,
            theme::text_dim(),
            Align::Left,
            false,
            true,
        );
    }

    // Paint right-hand action buttons cleanly.
    if let Some(r) = open_resp {
        let (bh, bp) = ui.hover_press(id_of(("dl-open", entry.id)), &r);
        let fill = if show_actions {
            theme::chip().lerp(theme::chip_hover(), bh).lerp(theme::button_press(), bp)
        } else {
            theme::chip().mul_alpha(0.65)
        };
        ui.g.fill_rect(open_r, 8.0, fill);
        ui.g.text_ex(open_r, "Open", 12.5, theme::text(), Align::Center, false, true);
        if r.clicked {
            actions.push(AppAction::OpenDownload(entry.id));
        }
    }

    // Primary icon button: Show in folder (if completed + exists) or Retry (if missing/failed/canceled).
    {
        let (bh, bp) = ui.hover_press(id_of(("dl-prim", entry.id)), &prim_resp);
        if bh > 0.0 {
            ui.g.fill_rect(primary_r, btn_sz / 2.0, wash(bh, bp));
        }
        let col = if show_actions {
            theme::icon().lerp(theme::text(), bh)
        } else {
            theme::text_dim()
        };
        if can_open {
            icons::folder(&mut ui.g, primary_r.center(), 15.0, col);
        } else {
            icons::reload(&mut ui.g, primary_r.center(), 14.5, col);
        }
        if prim_resp.clicked {
            if can_open {
                actions.push(AppAction::ShowDownloadInFolder(entry.id));
            } else {
                actions.push(AppAction::RetryDownload(entry.id));
            }
        }
    }

    // Copy URL button (flips briefly to green checkmark after click).
    {
        let (bh, bp) = ui.hover_press(id_of(("dl-cp", entry.id)), &cp_resp);
        if bh > 0.0 {
            ui.g.fill_rect(copy_r, btn_sz / 2.0, wash(bh, bp));
        }
        if just_copied {
            icons::check(&mut ui.g, copy_r.center(), 14.0, theme::success());
        } else if show_actions {
            icons::copy(&mut ui.g, copy_r.center(), 14.0, theme::icon().lerp(theme::text(), bh));
        }
        if cp_resp.clicked {
            actions.push(AppAction::CopyDownloadUrl(entry.id));
        }
    }

    // Remove from list button.
    {
        let (bh, bp) = ui.hover_press(id_of(("dl-rm", entry.id)), &rm_resp);
        if bh > 0.0 {
            ui.g.fill_rect(remove_r, btn_sz / 2.0, wash(bh, bp));
        }
        if show_actions {
            icons::close(&mut ui.g, remove_r.center(), 11.0, theme::text_dim().lerp(theme::text(), bh));
        }
        if rm_resp.clicked {
            actions.push(AppAction::RemoveDownload(entry.id));
        }
    }

    if row_resp.clicked && can_open {
        actions.push(AppAction::OpenDownload(entry.id));
    }
}

fn badge_colors(entry: &DownloadEntry, file_exists: bool) -> (Color, Color) {
    match entry.state {
        DownloadState::Failed => (theme::danger().mul_alpha(0.14), theme::danger()),
        DownloadState::Canceled => (theme::chip(), theme::text_faint()),
        DownloadState::Completed if !file_exists => (theme::chip(), theme::text_faint()),
        _ => {
            let fg = match entry.category() {
                FileCategory::Document | FileCategory::App => theme::accent(),
                FileCategory::Image | FileCategory::Media => theme::success(),
                FileCategory::Archive => theme::warn(),
                FileCategory::Other => theme::text_dim(),
            };
            (fg.mul_alpha(0.14), fg)
        }
    }
}

fn empty_state(ui: &mut Ui, x: f32, y: f32, w: f32, total: usize, filter: Filter, query: &str) {
    let (title, note) = if total == 0 {
        (
            "No downloads yet",
            "Files you download from the web will show up here.".to_string(),
        )
    } else if !query.trim().is_empty() {
        (
            "No matching downloads",
            format!("Nothing matches \u{201c}{}\u{201d}.", query.trim()),
        )
    } else {
        let what = match filter {
            Filter::All => "downloads",
            Filter::Active => "active downloads",
            Filter::Category(c) => c.label(),
        };
        (
            "Nothing here",
            format!("No {what} in your download list."),
        )
    };
    let mid = y + 96.0;
    icons::download(&mut ui.g, pt(x + w / 2.0, mid - 38.0), 32.0, theme::text_faint());
    ui.g.text_ex(
        Rect::xywh(x, mid, w, 24.0),
        title,
        16.0,
        theme::text(),
        Align::Center,
        true,
        true,
    );
    ui.g.text_ex(
        Rect::xywh(x, mid + 28.0, w, 20.0),
        &note,
        13.0,
        theme::text_dim(),
        Align::Center,
        false,
        true,
    );
}
