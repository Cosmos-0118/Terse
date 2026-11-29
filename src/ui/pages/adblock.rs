//! Ad blocking page (terse://adblock): what the shield stopped, laid out like a DNS-blocker's
//! query log: a few headline numbers, then one row per blocked item with its time, target,
//! status and the page that asked.

use std::collections::HashMap;

use super::kit::{self, Scroll};
use super::settings::thousands;
use crate::app::actions::AppAction;
use crate::model::blocklog::{BlockEntry, BlockKind, BlockLog};
use crate::model::datetime::{clock24, short_date};
use crate::platform::gfx::{Align, Rect, pt};
use crate::ui::widgets::{button, toggle};
use crate::ui::{Ui, icons, id_of, theme};

const CONTENT_MAX: f32 = 980.0;
const ROW_H: f32 = 54.0;
const HEAD_H: f32 = 38.0;
const PAD_X: f32 = 18.0;
const TIME_W: f32 = 104.0;
const STATUS_W: f32 = 210.0;
const SITE_W: f32 = 170.0;
/// Below this column width the "on page" column is dropped.
const SITE_MIN_W: f32 = 760.0;
const STAT_H: f32 = 92.0;

pub struct AdblockData<'a> {
    pub log: &'a BlockLog,
    pub enabled: bool,
    /// Everything stopped this session, including page-guard removals that have no row.
    pub blocked_total: u64,
    pub rule_count: u64,
    /// Local UTC offset in seconds.
    pub offset: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Filter {
    #[default]
    All,
    Kind(BlockKind),
}

#[derive(Default)]
pub struct AdblockState {
    scroll: Scroll,
    query: String,
    filter: Filter,
}

pub fn render(
    ui: &mut Ui,
    full: Rect,
    state: &mut AdblockState,
    data: AdblockData<'_>,
    actions: &mut Vec<AppAction>,
) {
    let real = state.scroll.begin(ui, full);
    let (x, w) = kit::column(full, CONTENT_MAX);
    let top = full.t + kit::TOP_PAD - state.scroll.offset;
    let mut y = top;

    // Header with the on/off switch.
    let subtitle = if data.enabled {
        "Everything the shield stopped since Terse started. Nothing here is saved"
    } else {
        "Ad blocking is turned off, so nothing is being stopped"
    };
    let reserve = if w >= 560.0 { 150.0 } else { 0.0 };
    let head_b = kit::header(ui, x, w, y, reserve, "Ad blocking", subtitle, |g, c, col| {
        icons::shield(g, c, 24.0, col, data.enabled)
    });
    if w >= 560.0 {
        let right = x + w;
        let tg = pt(right - 36.0, y + 12.0);
        if toggle(ui, id_of("adblock-page-toggle"), tg, data.enabled) {
            actions.push(AppAction::ToggleAdblock);
        }
        let label = if data.enabled { "On" } else { "Off" };
        let col = if data.enabled { theme::ACCENT } else { theme::TEXT_DIM };
        ui.g.text_ex(Rect::ltrb(right - 100.0, y + 8.0, right - 44.0, y + 36.0), label, 14.0, col, Align::Right, true, false);
    }
    y = head_b + 24.0;

    // Headline numbers.
    let (top_host, top_n) = most_blocked(data.log);
    let tiles: [(&str, String, String); 3] = [
        (
            "Stopped this session",
            thousands(data.blocked_total),
            "Ads, trackers and popups".to_string(),
        ),
        ("Filter rules", thousands(data.rule_count), "EasyList, EasyPrivacy, uBlock".to_string()),
        (
            "Most blocked",
            top_host.unwrap_or_else(|| "None yet".to_string()),
            if top_n > 0 { format!("{} requests", thousands(top_n as u64)) } else { "Nothing in the log".to_string() },
        ),
    ];
    let gap = 12.0;
    let narrow = w < 640.0;
    let per_row = if narrow { 1 } else { 3 };
    let tw = (w - gap * (per_row as f32 - 1.0)) / per_row as f32;
    for (i, (label, value, note)) in tiles.iter().enumerate() {
        let col = (i % per_row) as f32;
        let row = (i / per_row) as f32;
        let r = Rect::xywh(x + col * (tw + gap), y + row * (STAT_H + gap), tw, STAT_H);
        kit::panel(ui, r);
        let (tx, tr) = (r.l + PAD_X, r.r - PAD_X);
        ui.g.text_ex(Rect::ltrb(tx, r.t + 14.0, tr, r.t + 32.0), label, 12.5, theme::TEXT_DIM, Align::Left, false, true);
        let size = if i == 2 { 20.0 } else { 26.0 };
        ui.g.text_ex(Rect::ltrb(tx, r.t + 32.0, tr, r.t + 64.0), value, size, theme::TEXT, Align::Left, true, true);
        ui.g.text_ex(Rect::ltrb(tx, r.t + 64.0, tr, r.t + 82.0), note, 12.0, theme::TEXT_FAINT, Align::Left, false, true);
    }
    let rows = tiles.len().div_ceil(per_row) as f32;
    y += rows * STAT_H + (rows - 1.0) * gap + 22.0;

    // Search + clear.
    let clear_w = 100.0;
    kit::search_field(
        ui,
        id_of("adblock-search"),
        Rect::xywh(x, y, w - clear_w - 12.0, 42.0),
        &mut state.query,
        "Search domain or page",
    );
    if button(ui, id_of("adblock-clear"), Rect::xywh(x + w - clear_w, y + 4.0, clear_w, 34.0), "Clear log", !data.log.is_empty()) {
        actions.push(AppAction::ClearBlockLog);
    }
    y += 42.0 + 14.0;

    // Filters, with counts; kinds that never happened are left out.
    let mut chips = vec![(format!("All  {}", data.log.len()), state.filter == Filter::All)];
    let mut targets = vec![Filter::All];
    for kind in BlockKind::ALL {
        let n = data.log.count(kind);
        if n > 0 || state.filter == Filter::Kind(kind) {
            chips.push((format!("{}  {n}", kind.label()), state.filter == Filter::Kind(kind)));
            targets.push(Filter::Kind(kind));
        }
    }
    let (chips_b, hit) = kit::chip_row(ui, "adblock-filter", x, y, w, &chips);
    if let Some(i) = hit {
        state.filter = targets[i];
    }
    y = chips_b + 18.0;

    // The log.
    let needle = state.query.trim().to_lowercase();
    let shown: Vec<&BlockEntry> = data
        .log
        .iter_newest()
        .filter(|e| match state.filter {
            Filter::All => true,
            Filter::Kind(k) => e.kind == k,
        })
        .filter(|e| {
            needle.is_empty()
                || e.host.contains(&needle)
                || e.page_host.contains(&needle)
                || e.url.to_lowercase().contains(&needle)
        })
        .collect();

    let show_site = w >= SITE_MIN_W;
    let body_h = (shown.len().max(1) as f32 * ROW_H).max(if shown.is_empty() { 150.0 } else { 0.0 });
    let card = Rect::xywh(x, y, w, HEAD_H + body_h);
    kit::panel(ui, card);
    table_header(ui, card, show_site);

    if shown.is_empty() {
        empty_state(ui, Rect::ltrb(card.l, card.t + HEAD_H, card.r, card.b), &data, state.filter, &needle);
    }
    for (i, e) in shown.iter().enumerate() {
        let row = Rect::xywh(card.l, card.t + HEAD_H + i as f32 * ROW_H, card.w(), ROW_H);
        if row.b < full.t || row.t > full.b {
            continue;
        }
        let ly = row.t.round() + 0.5;
        ui.g.line(pt(row.l + PAD_X, ly), pt(row.r - PAD_X, ly), theme::DIVIDER, 1.0);
        log_row(ui, row, e, &data, show_site);
    }
    y = card.b;

    state.scroll.end(ui, full, y - top + 2.0 * kit::TOP_PAD, real);
}

/// Left edges of the columns: (time, request, status, site) and the right end of the request column.
struct Cols {
    time: f32,
    request: f32,
    request_r: f32,
    status: f32,
    site: f32,
    right: f32,
}

fn cols(card: Rect, show_site: bool) -> Cols {
    let right = card.r - PAD_X;
    let site = if show_site { right - SITE_W } else { right };
    let status = site - STATUS_W - if show_site { 12.0 } else { 0.0 };
    let time = card.l + PAD_X;
    let request = time + TIME_W;
    Cols { time, request, request_r: (status - 12.0).max(request + 60.0), status, site, right }
}

fn table_header(ui: &mut Ui, card: Rect, show_site: bool) {
    let c = cols(card, show_site);
    let (t, b) = (card.t, card.t + HEAD_H);
    let mut head = |l: f32, r: f32, s: &str| {
        ui.g.text_ex(Rect::ltrb(l, t, r, b), s, 12.0, theme::TEXT_DIM, Align::Left, true, true);
    };
    head(c.time, c.request, "Time");
    head(c.request, c.request_r, "Request");
    head(c.status, c.status + STATUS_W, "Status");
    if show_site {
        head(c.site, c.right, "On page");
    }
}

fn log_row(ui: &mut Ui, row: Rect, e: &BlockEntry, data: &AdblockData<'_>, show_site: bool) {
    let c = cols(row, show_site);
    let (t, mid, b) = (row.t, row.center().y, row.b);

    ui.g.text_ex(Rect::ltrb(c.time, t + 9.0, c.request, mid), &clock24(e.time, data.offset), 13.0, theme::TEXT, Align::Left, false, true);
    let date = short_date(crate::model::datetime::local_day(e.time, data.offset));
    ui.g.text_ex(Rect::ltrb(c.time, mid, c.request, b - 9.0), &date, 11.5, theme::TEXT_FAINT, Align::Left, false, true);

    let name = if e.host.is_empty() { e.url.as_str() } else { e.host.as_str() };
    ui.g.text_ex(Rect::ltrb(c.request, t + 9.0, c.request_r, mid), name, 14.0, theme::TEXT, Align::Left, false, true);
    let detail = match (e.resource.is_empty(), path_of(&e.url, &e.host)) {
        (true, p) => p.to_string(),
        (false, "") | (false, "/") => e.resource.clone(),
        (false, p) => format!("{}  \u{00b7}  {p}", e.resource),
    };
    ui.g.text_ex(Rect::ltrb(c.request, mid, c.request_r, b - 9.0), &detail, 12.0, theme::TEXT_DIM, Align::Left, false, true);

    let color = if e.kind == BlockKind::Replaced { kit::WARN } else { theme::DANGER };
    let sr = c.status + STATUS_W;
    ui.g.text_ex(Rect::ltrb(c.status, t + 9.0, sr, mid), e.kind.label(), 13.0, color, Align::Left, true, true);
    ui.g.text_ex(Rect::ltrb(c.status, mid, sr, b - 9.0), e.kind.reason(), 12.0, theme::TEXT_DIM, Align::Left, false, true);

    if show_site {
        let page = if e.page_host.is_empty() { "-" } else { e.page_host.as_str() };
        ui.g.text_ex(Rect::ltrb(c.site, t, c.right, b), page, 13.0, theme::TEXT_DIM, Align::Left, false, true);
    }
}

fn empty_state(ui: &mut Ui, area: Rect, data: &AdblockData<'_>, filter: Filter, needle: &str) {
    let (title, note) = if !data.enabled && data.log.is_empty() {
        ("Ad blocking is off", "Turn it on above to start blocking.")
    } else if data.log.is_empty() {
        ("Nothing blocked yet", "Blocked ads, trackers and popups appear here as pages load.")
    } else if !needle.is_empty() {
        ("No matches", "Nothing in the log matches your search.")
    } else if filter != Filter::All {
        ("Nothing of this kind", "Pick another filter to see the rest.")
    } else {
        ("Nothing to show", "")
    };
    let mid = area.center().y;
    icons::shield(&mut ui.g, pt(area.center().x, mid - 34.0), 28.0, theme::TEXT_FAINT, false);
    ui.g.text_ex(Rect::ltrb(area.l, mid - 8.0, area.r, mid + 14.0), title, 15.0, theme::TEXT, Align::Center, true, true);
    ui.g.text_ex(Rect::ltrb(area.l, mid + 14.0, area.r, mid + 34.0), note, 13.0, theme::TEXT_DIM, Align::Center, false, true);
}

/// The host that appears most often in the log, and how often.
fn most_blocked(log: &BlockLog) -> (Option<String>, usize) {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for e in log.iter_newest().filter(|e| !e.host.is_empty()) {
        *counts.entry(e.host.as_str()).or_default() += 1;
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
        .map_or((None, 0), |(h, n)| (Some(h.to_string()), n))
}

/// Everything after the host in `url` ("/pagead/js/x.js?a=1"), or "" if there is nothing.
fn path_of<'a>(url: &'a str, host: &str) -> &'a str {
    match url.find(host) {
        Some(at) if !host.is_empty() => &url[at + host.len()..],
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::blocklog::{BlockEntry, BlockKind, BlockLog};

    fn entry(host: &str) -> BlockEntry {
        BlockEntry {
            time: 0,
            url: format!("https://{host}/a.js"),
            host: host.into(),
            kind: BlockKind::Blocked,
            resource: "Script".into(),
            page_host: "site.example".into(),
        }
    }

    #[test]
    fn finds_the_busiest_host() {
        let mut log = BlockLog::default();
        assert_eq!(most_blocked(&log), (None, 0));
        for h in ["a.example", "b.example", "b.example"] {
            log.push(entry(h));
        }
        assert_eq!(most_blocked(&log), (Some("b.example".into()), 2));
    }

    #[test]
    fn splits_the_path() {
        assert_eq!(path_of("https://ads.example/x/y.js?a=1", "ads.example"), "/x/y.js?a=1");
        assert_eq!(path_of("https://ads.example", "ads.example"), "");
        assert_eq!(path_of("weird", ""), "");
    }
}
