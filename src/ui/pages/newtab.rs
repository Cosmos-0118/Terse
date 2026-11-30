//! New Tab page: optionally, site tiles (typing happens in the address bar).

use crate::app::actions::AppAction;
use crate::engine::favicon::FaviconCache;
use crate::engine::tor::TorState;
use crate::model::downloads::format_bytes;
use crate::model::tab::INCOGNITO_URL;
use crate::platform::gfx::{Align, Rect, pt};
use crate::ui::widgets::{button, wash};
use crate::ui::{Ui, icons, id_of, theme};

const TILE_W: f32 = 112.0;
const TILE_H: f32 = 104.0;
const ROW_GAP: f32 = 8.0;
const MAX_PER_ROW: usize = 5;
/// Side of the bottom-right square that reveals the Customize button.
const HOT_ZONE: f32 = 96.0;

/// One site tile: a user shortcut or a recently visited site.
#[derive(Debug, Clone)]
pub struct Tile {
    pub host: String,
    pub url: String,
    pub title: String,
    pub favicon_url: Option<String>,
    /// True for shortcuts the user pinned; false for recently visited sites.
    pub pinned: bool,
}

pub fn render(
    ui: &mut Ui,
    full: Rect,
    tiles: &[Tile],
    favicons: &mut FaviconCache,
    actions: &mut Vec<AppAction>,
) {
    ui.g.fill_rect(full, 0.0, theme::page());
    ui.g.push_clip(full);

    let grid_w = (full.w() - 64.0).clamp(280.0, 600.0);
    let cx = full.center().x;
    let per_row = ((grid_w / TILE_W) as usize).clamp(1, MAX_PER_ROW);
    let grid_top = full.t + (full.h() * 0.30).clamp(56.0, 260.0);
    for (i, tile) in tiles.iter().enumerate() {
        let (row, col) = (i / per_row, i % per_row);
        let row_count = (tiles.len() - row * per_row).min(per_row);
        let row_left = cx - (row_count as f32 * TILE_W) / 2.0;
        let rect = Rect::xywh(
            row_left + col as f32 * TILE_W,
            grid_top + row as f32 * (TILE_H + ROW_GAP),
            TILE_W,
            TILE_H,
        );
        let body = rect.shrink(4.0);

        // The remove button sits well inside the tile's rounded corner and claims presses
        // before the tile does.
        let x_rect = Rect::center_size(pt(body.r - 16.0, body.t + 16.0), 20.0, 20.0);
        let tid = id_of(("tile", &tile.host));
        let hovering = ui.input.mouse_in && rect.contains(ui.input.mouse);
        let mut remove = false;
        let mut x_state = None;
        if hovering {
            let xid = id_of(("tile-x", &tile.host));
            let xr = ui.interact(xid, x_rect);
            x_state = Some(ui.hover_press(xid, &xr));
            remove = xr.clicked;
        }

        let resp = ui.interact(tid, rect);
        let (h, p) = ui.hover_press(tid, &resp);
        if h > 0.0 {
            ui.g.fill_rect(body, 14.0, wash(h, p));
        }

        let icon_c = pt(rect.center().x, rect.t + 35.0);
        ui.g.fill_circle(icon_c, 22.0, theme::card());
        match tile.favicon_url.as_deref().and_then(|u| favicons.get(u).map(|i| (u, i))) {
            Some((url, icon)) => ui.g.image(
                url,
                icon.w,
                icon.h,
                &icon.rgba,
                Rect::center_size(icon_c, 24.0, 24.0),
            ),
            None => icons::letter_badge(&mut ui.g, icon_c, 28.0, &tile.host),
        }
        ui.g.text_ex(
            Rect::ltrb(body.l + 6.0, rect.t + 66.0, body.r - 6.0, rect.t + 88.0),
            &tile.title,
            12.5,
            theme::text_dim().lerp(theme::text(), h),
            Align::Center,
            false,
            true,
        );

        // Drawn last so it stays above the tile wash, with its own hover/press state.
        if let Some((xh, xp)) = x_state {
            ui.g.fill_circle(x_rect.center(), 10.0, wash(xh.max(0.5), xp));
            icons::close(&mut ui.g, x_rect.center(), 7.0, theme::text_dim().lerp(theme::text(), xh));
        }

        if remove {
            actions.push(if tile.pinned {
                AppAction::RemoveShortcut(tile.url.clone())
            } else {
                AppAction::HideTopSite(tile.host.clone())
            });
        } else if resp.clicked {
            actions.push(AppAction::Open(tile.url.clone()));
        }
    }

    // Bottom-right hot zone: a pencil fades in and opens Settings > Customize.
    let zone = Rect::ltrb(full.r - HOT_ZONE, full.b - HOT_ZONE, full.r, full.b);
    let hot = ui.input.mouse_in && zone.contains(ui.input.mouse);
    let zid = id_of("customize-zone");
    let fade = ui.anim(zid, hot as u8 as f32, 0.12);
    if fade > 0.01 {
        let btn = Rect::center_size(pt(full.r - 34.0, full.b - 34.0), 36.0, 36.0);
        let bid = id_of("customize-btn");
        let resp = ui.interact(bid, btn);
        let (h, p) = ui.hover_press(bid, &resp);
        ui.g.fill_circle(btn.center(), 18.0, theme::card().mul_alpha(fade));
        ui.g.fill_circle(btn.center(), 18.0, wash(h, p).mul_alpha(fade));
        icons::pencil(&mut ui.g, btn.center(), 18.0, theme::icon().lerp(theme::text(), h).mul_alpha(fade));
        if resp.clicked {
            actions.push(AppAction::OpenCustomize);
        }
    }
    ui.g.pop_clip();
}

/// Minimal New Tab page shown inside Incognito and Tor windows: emblem, title, optional live Tor
/// bootstrap bar while connecting, and a single eye button opening `terse://incognito`.
pub fn render_incognito(
    ui: &mut Ui,
    full: Rect,
    tor_state: Option<&TorState>,
    proxy_label: Option<&str>,
    actions: &mut Vec<AppAction>,
) {
    ui.g.fill_rect(full, 0.0, theme::page());
    ui.g.push_clip(full);

    let cx = full.center().x;
    let cy = (full.t + full.h() * 0.44).round();

    // Emblem
    let badge_c = pt(cx, cy - 28.0);
    ui.g.fill_circle(badge_c, 36.0, theme::accent().mul_alpha(0.14));
    ui.g.stroke_circle(badge_c, 36.0, theme::accent().mul_alpha(0.28), 1.0);
    icons::incognito(&mut ui.g, badge_c, 40.0, theme::accent());

    let title = match tor_state {
        Some(TorState::Downloading { .. } | TorState::Extracting | TorState::Bootstrapping { .. }) => {
            "Connecting to Tor"
        }
        Some(TorState::Failed(_)) => "Tor connection failed",
        Some(TorState::Ready { .. }) => "Tor",
        _ => "Incognito",
    };

    ui.g.text_ex(
        Rect::ltrb(full.l + 24.0, cy + 20.0, full.r - 24.0, cy + 50.0),
        title,
        22.0,
        theme::text(),
        Align::Center,
        true,
        true,
    );

    let mut eye_y = cy + 78.0;
    match tor_state {
        Some(TorState::Downloading { received, total }) => {
            let frac = total
                .filter(|&t| t > 0)
                .map_or(0.2, |t| (*received as f32 / t as f32).clamp(0.02, 1.0));
            let msg = match total {
                Some(t) if *t > 0 => format!(
                    "Downloading Tor ({} / {})",
                    format_bytes(*received),
                    format_bytes(*t)
                ),
                _ => format!("Downloading Tor ({})", format_bytes(*received)),
            };
            draw_progress(ui, cx, cy + 62.0, frac, &msg);
            eye_y = cy + 124.0;
        }
        Some(TorState::Extracting) => {
            draw_progress(ui, cx, cy + 62.0, 0.95, "Verifying & extracting Tor...");
            eye_y = cy + 124.0;
        }
        Some(TorState::Bootstrapping { pct, summary }) => {
            let frac = (*pct as f32 / 100.0).clamp(0.04, 1.0);
            let msg = format!("{pct}% \u{00B7} {summary}");
            draw_progress(ui, cx, cy + 62.0, frac, &msg);
            eye_y = cy + 124.0;
        }
        Some(TorState::Failed(err)) => {
            ui.g.text_ex(
                Rect::ltrb(full.l + 40.0, cy + 56.0, full.r - 40.0, cy + 78.0),
                err,
                12.5,
                theme::danger(),
                Align::Center,
                false,
                true,
            );
            let retry = Rect::center_size(pt(cx, cy + 102.0), 108.0, 32.0);
            if button(ui, id_of("tor-retry"), retry, "Retry Tor", true) {
                actions.push(AppAction::RetryTor);
            }
            eye_y = cy + 148.0;
        }
        Some(TorState::Ready { .. }) => {
            ui.g.text_ex(
                Rect::ltrb(full.l + 24.0, cy + 52.0, full.r - 24.0, cy + 72.0),
                "Routed via Tor",
                12.5,
                theme::accent(),
                Align::Center,
                false,
                true,
            );
            eye_y = cy + 98.0;
        }
        _ => {
            if let Some(proxy) = proxy_label {
                let label = format!("Proxy \u{00B7} {proxy}");
                ui.g.text_ex(
                    Rect::ltrb(full.l + 24.0, cy + 52.0, full.r - 24.0, cy + 72.0),
                    &label,
                    12.5,
                    theme::accent(),
                    Align::Center,
                    false,
                    true,
                );
                eye_y = cy + 98.0;
            }
        }
    }

    // Eye button -> `terse://incognito`
    let eye_c = pt(cx, eye_y);
    let eye_rect = Rect::center_size(eye_c, 38.0, 38.0);
    let eid = id_of("incog-info-eye");
    let resp = ui.interact(eid, eye_rect);
    let (h, p) = ui.hover_press(eid, &resp);
    ui.g.fill_circle(eye_c, 19.0, theme::card());
    if h > 0.0 {
        ui.g.fill_circle(eye_c, 19.0, wash(h, p));
    }
    ui.g.stroke_circle(
        eye_c,
        19.0,
        theme::card_border().lerp(theme::accent().mul_alpha(0.45), h),
        1.0,
    );
    icons::eye(
        &mut ui.g,
        eye_c,
        18.0,
        theme::text_dim().lerp(theme::accent(), h),
    );
    ui.tooltip(eid, eye_rect, "Incognito details");
    if resp.clicked {
        actions.push(AppAction::Open(INCOGNITO_URL.to_string()));
    }

    ui.g.pop_clip();
}

fn draw_progress(ui: &mut Ui, cx: f32, y: f32, frac: f32, label: &str) {
    let w = 260.0;
    let bar = Rect::xywh(cx - w / 2.0, y, w, 5.0);
    ui.g.fill_rect(bar, 2.5, theme::card());
    let fill = Rect::xywh(bar.l, bar.t, (bar.w() * frac).max(8.0), bar.h());
    ui.g.fill_rect(fill, 2.5, theme::accent());
    ui.g.text_ex(
        Rect::ltrb(cx - 240.0, y + 14.0, cx + 240.0, y + 34.0),
        label,
        12.5,
        theme::text_dim(),
        Align::Center,
        false,
        true,
    );
}
