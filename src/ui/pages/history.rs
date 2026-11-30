//! History page (terse://history), laid out like Chrome's: pages grouped by day, newest first,
//! with type-to-search, a date filter, per-row removal and "clear all".

use std::collections::HashMap;

use super::kit::{self, Scroll};
use crate::app::actions::AppAction;
use crate::engine::favicon::FaviconCache;
use crate::model::datetime::{clock12, day_heading, local_day};
use crate::model::history::HistoryEntry;
use crate::model::omnibox::host_of;
use crate::model::session::TopSite;
use crate::platform::gfx::{Align, Rect, pt};
use crate::ui::widgets::{button, icon_button, wash};
use crate::ui::{Ui, icons, id_of, theme};

const CONTENT_MAX: f32 = 860.0;
const ROW_H: f32 = 46.0;
const PAD_X: f32 = 16.0;
const TIME_W: f32 = 76.0;

pub struct HistoryData<'a> {
    /// Oldest first, as stored.
    pub entries: &'a [HistoryEntry],
    /// Known sites, for their icons.
    pub sites: &'a HashMap<String, TopSite>,
    /// Bumped whenever `entries` changes.
    pub revision: u64,
    /// Current Unix time and the local UTC offset, both in seconds.
    pub now: u64,
    pub offset: i64,
    pub incognito: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Range {
    #[default]
    All,
    Today,
    Yesterday,
    Week,
}

impl Range {
    const ALL: [Range; 4] = [Range::All, Range::Today, Range::Yesterday, Range::Week];

    fn label(self) -> &'static str {
        match self {
            Range::All => "All time",
            Range::Today => "Today",
            Range::Yesterday => "Yesterday",
            Range::Week => "Last 7 days",
        }
    }

    fn contains(self, day: i64, today: i64) -> bool {
        match self {
            Range::All => true,
            Range::Today => day == today,
            Range::Yesterday => day == today - 1,
            Range::Week => day > today - 7,
        }
    }
}

/// The entries of one local day, newest first, as indices into `HistoryData::entries`.
struct Group {
    day: i64,
    items: Vec<usize>,
}

#[derive(Default)]
struct View {
    key: Option<(String, Range, u64, i64)>,
    groups: Vec<Group>,
    matches: usize,
}

#[derive(Default)]
pub struct HistoryState {
    scroll: Scroll,
    query: String,
    range: Range,
    /// "Clear history" was pressed once; waiting for the confirmation.
    confirm_clear: bool,
    view: View,
}

impl HistoryState {
    /// Regroups the entries only when the filter or the history itself changed.
    fn refresh(&mut self, data: &HistoryData<'_>) {
        let today = local_day(data.now, data.offset);
        let key = (self.query.clone(), self.range, data.revision, today);
        if self.view.key.as_ref() == Some(&key) {
            return;
        }
        let needle = self.query.trim().to_lowercase();
        let mut groups: Vec<Group> = Vec::new();
        let mut matches = 0;
        for (i, e) in data.entries.iter().enumerate().rev() {
            let day = local_day(e.time, data.offset);
            if !self.range.contains(day, today) {
                continue;
            }
            if !needle.is_empty()
                && !e.title.to_lowercase().contains(&needle)
                && !e.url.to_lowercase().contains(&needle)
            {
                continue;
            }
            matches += 1;
            match groups.last_mut() {
                Some(g) if g.day == day => g.items.push(i),
                _ => groups.push(Group { day, items: vec![i] }),
            }
        }
        self.view = View { key: Some(key), groups, matches };
        self.scroll.offset = 0.0;
    }
}

pub fn render(
    ui: &mut Ui,
    full: Rect,
    state: &mut HistoryState,
    data: HistoryData<'_>,
    favicons: &mut FaviconCache,
    actions: &mut Vec<AppAction>,
) {
    let real = state.scroll.begin(ui, full);
    let (x, w) = kit::column(full, CONTENT_MAX);
    let top = full.t + kit::TOP_PAD - state.scroll.offset;
    let mut y = top;

    // Header, with "clear" on the right.
    let total = data.entries.len();
    if data.incognito {
        let head_b = kit::header(
            ui,
            x,
            w,
            y,
            0.0,
            "History",
            "Disabled in Incognito mode",
            |g, c, col| icons::incognito(g, c, 22.0, col),
        );
        let mid = head_b + 110.0;
        icons::incognito(&mut ui.g, pt(x + w / 2.0, mid - 38.0), 34.0, theme::accent());
        ui.g.text_ex(
            Rect::ltrb(x, mid - 8.0, x + w, mid + 14.0),
            "History isn\u{2019}t saved in Incognito",
            15.5,
            theme::text(),
            Align::Center,
            true,
            true,
        );
        ui.g.text_ex(
            Rect::ltrb(x, mid + 16.0, x + w, mid + 38.0),
            "Pages you visit in this window aren\u{2019}t recorded and leave no trace when you close it.",
            13.0,
            theme::text_dim(),
            Align::Center,
            false,
            true,
        );
        state.scroll.end(ui, full, (mid + 80.0 - top).max(0.0), real);
        return;
    }
    let subtitle = match total {
        0 => "Pages you visit will show up here".to_string(),
        1 => "1 page · kept only on this device".to_string(),
        n => format!("{n} pages · kept only on this device"),
    };
    let reserve = if state.confirm_clear { 330.0 } else { 150.0 };
    let reserve = if w < 520.0 { 0.0 } else { reserve };
    let head_b = kit::header(ui, x, w, y, reserve, "History", &subtitle, |g, c, col| icons::clock(g, c, 22.0, col));
    if w >= 520.0 {
        clear_controls(ui, x + w, y + 5.0, state, total, actions);
    }
    y = head_b + 22.0;

    // Search and date filter.
    kit::search_field(ui, id_of("hist-search"), Rect::xywh(x, y, w, 42.0), &mut state.query, "Search history");
    y += 42.0 + 14.0;
    let chips: Vec<(String, bool)> =
        Range::ALL.iter().map(|r| (r.label().to_string(), *r == state.range)).collect();
    let (chips_b, hit) = kit::chip_row(ui, "hist-range", x, y, w, &chips);
    if let Some(i) = hit {
        state.range = Range::ALL[i];
    }
    y = chips_b + 8.0;

    // Re-filter before drawing, so a change made above shows this frame.
    state.refresh(&data);
    let today = local_day(data.now, data.offset);

    if state.view.matches == 0 {
        let (title, note) = if total == 0 {
            ("No history yet", "Sites you open will be listed here.".to_string())
        } else if state.query.trim().is_empty() {
            ("Nothing in this period", "Try a longer date range.".to_string())
        } else {
            ("No matching pages", format!("Nothing matches \u{201c}{}\u{201d}.", state.query.trim()))
        };
        let mid = y + 90.0;
        icons::clock(&mut ui.g, pt(x + w / 2.0, mid - 36.0), 30.0, theme::text_faint());
        ui.g.text_ex(Rect::ltrb(x, mid - 8.0, x + w, mid + 14.0), title, 15.0, theme::text(), Align::Center, true, true);
        ui.g.text_ex(Rect::ltrb(x, mid + 14.0, x + w, mid + 34.0), &note, 13.0, theme::text_dim(), Align::Center, false, true);
        y = mid + 60.0;
    }

    for group in &state.view.groups {
        y += 12.0;
        ui.g.text_ex(
            Rect::ltrb(x + 4.0, y, x + w, y + 20.0),
            &day_heading(group.day, today),
            13.0,
            theme::text_dim(),
            Align::Left,
            true,
            true,
        );
        y += 20.0 + 8.0;
        let card = Rect::xywh(x, y, w, group.items.len() as f32 * ROW_H);
        y = card.b;
        if card.b < full.t || card.t > full.b {
            continue;
        }
        kit::panel(ui, card);
        for (k, &i) in group.items.iter().enumerate() {
            let row = Rect::xywh(card.l, card.t + k as f32 * ROW_H, card.w(), ROW_H);
            if row.b < full.t || row.t > full.b {
                continue;
            }
            let Some(entry) = data.entries.get(i) else { continue };
            if k > 0 {
                let ly = row.t.round() + 0.5;
                ui.g.line(pt(row.l + PAD_X, ly), pt(row.r - PAD_X, ly), theme::divider(), 1.0);
            }
            entry_row(ui, row, i, entry, &data, favicons, actions);
        }
    }

    state.scroll.end(ui, full, y - top + 2.0 * kit::TOP_PAD, real);
}

/// "Clear history" on the right edge, turning into a two-step confirmation.
fn clear_controls(
    ui: &mut Ui,
    right: f32,
    y: f32,
    state: &mut HistoryState,
    total: usize,
    actions: &mut Vec<AppAction>,
) {
    if state.confirm_clear {
        let delete = Rect::xywh(right - 110.0, y, 110.0, 34.0);
        if kit::danger_button(ui, id_of("hist-clear-yes"), delete, "Delete all") {
            actions.push(AppAction::ClearHistory);
            state.confirm_clear = false;
        }
        let cancel = Rect::xywh(delete.l - 8.0 - 84.0, y, 84.0, 34.0);
        if button(ui, id_of("hist-clear-no"), cancel, "Cancel", true) {
            state.confirm_clear = false;
        }
        let label = Rect::ltrb(cancel.l - 190.0, y, cancel.l - 12.0, y + 34.0);
        ui.g.text_ex(label, "Delete every page?", 13.0, theme::text_dim(), Align::Right, false, true);
    } else {
        let clear = Rect::xywh(right - 132.0, y, 132.0, 34.0);
        if button(ui, id_of("hist-clear"), clear, "Clear history", total > 0) {
            state.confirm_clear = true;
        }
    }
}

fn entry_row(
    ui: &mut Ui,
    row: Rect,
    index: usize,
    e: &HistoryEntry,
    data: &HistoryData<'_>,
    favicons: &mut FaviconCache,
    actions: &mut Vec<AppAction>,
) {
    let mid = row.center().y;
    let hovered = ui.input.mouse_in && row.contains(ui.input.mouse);

    // The remove button is registered first, so a press on it never counts as a row click.
    let mut removed = false;
    if hovered {
        let rect = Rect::xywh(row.r - PAD_X - 28.0 + 6.0, mid - 14.0, 28.0, 28.0);
        let id = id_of(("hist-remove", index));
        if icon_button(ui, id, rect, true, |g, c, col| icons::close(g, c, 10.0, col)).clicked {
            actions.push(AppAction::RemoveHistory { url: e.url.clone(), time: e.time });
            removed = true;
        }
    }

    let id = id_of(("hist-row", index));
    let resp = ui.interact(id, row);
    let (h, p) = ui.hover_press(id, &resp);
    if h > 0.0 {
        ui.g.fill_rect(row.shrink(3.0), 8.0, wash(h, p));
    }
    if resp.clicked && !removed {
        actions.push(AppAction::OpenNewTab(e.url.clone()));
    }

    let time = Rect::ltrb(row.l + PAD_X, row.t, row.l + PAD_X + TIME_W, row.b);
    ui.g.text_ex(time, &clock12(e.time, data.offset), 12.5, theme::text_dim(), Align::Left, false, true);

    let host = host_of(&e.url).unwrap_or_default();
    let icon_c = pt(row.l + PAD_X + TIME_W + 11.0, mid);
    let icon_url = data.sites.get(&host).and_then(|s| s.favicon_url.clone());
    match icon_url.as_deref().and_then(|u| favicons.get(u).map(|i| (u, i))) {
        Some((u, icon)) => ui.g.image(u, icon.w, icon.h, &icon.rgba, Rect::center_size(icon_c, 16.0, 16.0)),
        None => icons::letter_badge(&mut ui.g, icon_c, 22.0, &host),
    }

    let left = icon_c.x + 11.0 + 14.0;
    let right = row.r - PAD_X - 28.0;
    if right <= left + 40.0 {
        return;
    }
    let title = if e.title.is_empty() { host.as_str() } else { e.title.as_str() };
    let title_w = ui.g.measure(title, 14.0, false).min((right - left) * 0.7);
    ui.g.text_ex(Rect::ltrb(left, row.t, left + title_w, row.b), title, 14.0, theme::text(), Align::Left, false, true);
    let dx = left + title_w + 12.0;
    if right > dx + 40.0 {
        ui.g.text_ex(Rect::ltrb(dx, row.t, right, row.b), &host, 12.5, theme::text_faint(), Align::Left, false, true);
    }
}
