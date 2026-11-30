//! Dedicated Incognito details page (`terse://incognito`), reached from the eye icon on the
//! Incognito New Tab page or from the toolbar Incognito menu.

use super::kit::{self, Scroll};
use crate::app::actions::AppAction;
use crate::model::tab::PRIVACY_URL;
use crate::platform::gfx::{Align, Color, Rect, pt};
use crate::ui::widgets::button;
use crate::ui::{Ui, icons, id_of, theme};

const CONTENT_MAX: f32 = 760.0;
const ROW_H: f32 = 58.0;
const PAD_X: f32 = 18.0;

pub struct IncognitoData {
    pub adblock_on: bool,
}

#[derive(Default)]
pub struct IncognitoState {
    scroll: Scroll,
}

struct Row {
    title: &'static str,
    detail: &'static str,
}

const DISCARDED: &[Row] = &[
    Row {
        title: "Browsing history & tabs",
        detail: "Never written to history.json or session.json; Ctrl+Shift+T is disabled.",
    },
    Row {
        title: "Cookies, cache & site storage",
        detail: "Isolated in a WebView2 InPrivate profile inside a temporary folder deleted on close.",
    },
    Row {
        title: "Passwords & form autofill",
        detail: "Disabled at the WebView2 engine level for every tab in this window.",
    },
    Row {
        title: "Favicons & download list",
        detail: "Memory-only; no disk favicon cache and no background requests outside WebView2.",
    },
    Row {
        title: "Telemetry, profiling & suggestions",
        detail: "Diagnostic logs, frame profiler, page preloading, LAN casting, and search suggestions are off.",
    },
];

const KEPT: &[Row] = &[
    Row {
        title: "Downloaded files",
        detail: "Files you save remain in your Downloads folder; Terse's download list clears on close.",
    },
    Row {
        title: "Bookmarks you create",
        detail: "Pages you explicitly star (Ctrl+D) are saved to your bookmarks.",
    },
];

const EXTERNAL: &[Row] = &[
    Row {
        title: "Websites & signed-in accounts",
        detail: "Remote sites still see your IP address and any account you actively sign into.",
    },
    Row {
        title: "Network & ISP",
        detail: "Your router, employer, school, or internet provider can still see domains you connect to.",
    },
];

pub fn render(
    ui: &mut Ui,
    full: Rect,
    state: &mut IncognitoState,
    data: IncognitoData,
    actions: &mut Vec<AppAction>,
) {
    let real = state.scroll.begin(ui, full);
    let (x, w) = kit::column(full, CONTENT_MAX);
    let top = full.t + kit::TOP_PAD - state.scroll.offset;
    let mut y = top;

    let head_b = kit::header(
        ui,
        x,
        w,
        y,
        0.0,
        "Incognito details",
        "What this window discards, keeps locally, and cannot hide on the network",
        |g, c, col| icons::incognito(g, c, 22.0, col),
    );
    y = head_b + 24.0;

    y = draw_section(ui, full, x, w, y, "Cleared when this window closes", theme::accent(), DISCARDED);
    y += 22.0;
    y = draw_section(ui, full, x, w, y, "Kept on this device", theme::success(), KEPT);
    y += 22.0;
    y = draw_section(ui, full, x, w, y, "Still visible outside Terse", theme::warn(), EXTERNAL);
    y += 22.0;

    // Session protections card
    ui.g.text_ex(
        Rect::ltrb(x + 4.0, y, x + w, y + 20.0),
        "Session protections",
        13.0,
        theme::text_dim(),
        Align::Left,
        true,
        true,
    );
    y += 28.0;
    let card = Rect::xywh(x, y, w, ROW_H);
    if card.b >= full.t && card.t <= full.b {
        kit::panel(ui, card);
        let btn_rect = Rect::xywh(card.r - PAD_X - 128.0, card.center().y - 16.0, 128.0, 32.0);
        if button(ui, id_of("incog-privacy-btn"), btn_rect, "Privacy settings", true) {
            actions.push(AppAction::Open(PRIVACY_URL.to_string()));
        }
        let icon_c = pt(card.l + PAD_X + 10.0, card.center().y);
        let col = if data.adblock_on { theme::accent() } else { theme::text_dim() };
        icons::shield(&mut ui.g, icon_c, 16.0, col, data.adblock_on);
        let tx = card.l + PAD_X + 30.0;
        let tr = (btn_rect.l - 14.0).max(tx + 80.0);
        let status = if data.adblock_on {
            "Ad & tracker shields are active"
        } else {
            "Ad & tracker shields are paused"
        };
        ui.g.text_ex(
            Rect::ltrb(tx, card.t + 10.0, tr, card.t + 30.0),
            status,
            13.5,
            theme::text(),
            Align::Left,
            true,
            true,
        );
        ui.g.text_ex(
            Rect::ltrb(tx, card.t + 30.0, tr, card.t + 48.0),
            "Site-trust overrides made in Incognito stay in memory and are never saved to settings.",
            12.0,
            theme::text_dim(),
            Align::Left,
            false,
            true,
        );
    }
    y = card.b;

    state.scroll.end(ui, full, y - top + 2.0 * kit::TOP_PAD, real);
}

#[allow(clippy::too_many_arguments)]
fn draw_section(
    ui: &mut Ui,
    full: Rect,
    x: f32,
    w: f32,
    mut y: f32,
    heading: &str,
    dot_col: Color,
    rows: &[Row],
) -> f32 {
    ui.g.text_ex(
        Rect::ltrb(x + 4.0, y, x + w, y + 20.0),
        heading,
        13.0,
        theme::text_dim(),
        Align::Left,
        true,
        true,
    );
    y += 28.0;
    let card = Rect::xywh(x, y, w, rows.len() as f32 * ROW_H);
    if card.b >= full.t && card.t <= full.b {
        kit::panel(ui, card);
        for (i, row) in rows.iter().enumerate() {
            let r = Rect::xywh(card.l, card.t + i as f32 * ROW_H, card.w(), ROW_H);
            if r.b < full.t || r.t > full.b {
                continue;
            }
            if i > 0 {
                let ly = r.t.round() + 0.5;
                ui.g.line(pt(r.l + PAD_X, ly), pt(r.r - PAD_X, ly), theme::divider(), 1.0);
            }
            ui.g.fill_circle(pt(r.l + PAD_X + 4.0, r.t + 20.0), 3.0, dot_col);
            let tx = r.l + PAD_X + 18.0;
            let tr = r.r - PAD_X;
            ui.g.text_ex(
                Rect::ltrb(tx, r.t + 10.0, tr, r.t + 30.0),
                row.title,
                13.5,
                theme::text(),
                Align::Left,
                true,
                true,
            );
            ui.g.text_ex(
                Rect::ltrb(tx, r.t + 30.0, tr, r.t + 48.0),
                row.detail,
                12.0,
                theme::text_dim(),
                Align::Left,
                false,
                true,
            );
        }
    }
    card.b
}
