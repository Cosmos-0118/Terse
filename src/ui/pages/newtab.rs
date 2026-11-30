//! New Tab page: optionally, site tiles (typing happens in the address bar).

use crate::app::actions::AppAction;
use crate::engine::favicon::FaviconCache;
use crate::model::tab::INCOGNITO_URL;
use crate::platform::gfx::{Align, Rect, pt};
use crate::ui::widgets::wash;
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

/// Minimal New Tab page shown inside Incognito windows: emblem, title, and a single eye button
/// that opens `terse://incognito` for full details without cluttering the canvas.
pub fn render_incognito(ui: &mut Ui, full: Rect, actions: &mut Vec<AppAction>) {
    ui.g.fill_rect(full, 0.0, theme::page());
    ui.g.push_clip(full);

    let cx = full.center().x;
    let cy = (full.t + full.h() * 0.44).round();

    // Emblem
    let badge_c = pt(cx, cy - 28.0);
    ui.g.fill_circle(badge_c, 36.0, theme::accent().mul_alpha(0.14));
    ui.g.stroke_circle(badge_c, 36.0, theme::accent().mul_alpha(0.28), 1.0);
    icons::incognito(&mut ui.g, badge_c, 40.0, theme::accent());

    // Title
    ui.g.text_ex(
        Rect::ltrb(full.l + 24.0, cy + 20.0, full.r - 24.0, cy + 50.0),
        "Incognito",
        22.0,
        theme::text(),
        Align::Center,
        true,
        true,
    );

    // Eye button -> `terse://incognito`
    let eye_c = pt(cx, cy + 78.0);
    let eye_rect = Rect::center_size(eye_c, 38.0, 38.0);
    let eid = id_of("incog-info-eye");
    let resp = ui.interact(eid, eye_rect);
    let (h, p) = ui.hover_press(eid, &resp);
    ui.g.fill_circle(eye_c, 19.0, theme::card());
    if h > 0.0 {
        ui.g.fill_circle(eye_c, 19.0, wash(h, p));
    }
    ui.g.stroke_circle(eye_c, 19.0, theme::card_border().lerp(theme::accent().mul_alpha(0.45), h), 1.0);
    icons::eye(
        &mut ui.g,
        eye_c,
        18.0,
        theme::text_dim().lerp(theme::accent(), h),
    );
    ui.tooltip(eid, eye_rect, "What Incognito keeps & clears");
    if resp.clicked {
        actions.push(AppAction::Open(INCOGNITO_URL.to_string()));
    }

    ui.g.pop_clip();
}
