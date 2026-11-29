//! New Tab page: a plain search box (focuses the address bar) and, optionally, site tiles.

use crate::app::actions::AppAction;
use crate::engine::favicon::FaviconCache;
use crate::model::settings::SearchEngine;
use crate::platform::gfx::{Align, Rect, pt};
use crate::ui::widgets::wash;
use crate::ui::{Ui, icons, id_of, theme};

const TILE_W: f32 = 112.0;
const TILE_H: f32 = 104.0;
const ROW_GAP: f32 = 8.0;
const MAX_PER_ROW: usize = 5;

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
    engine: SearchEngine,
    tiles: &[Tile],
    favicons: &mut FaviconCache,
    actions: &mut Vec<AppAction>,
) {
    ui.g.fill_rect(full, 0.0, theme::PAGE);
    ui.g.push_clip(full);

    let box_w = (full.w() - 64.0).clamp(280.0, 600.0);
    let cx = full.center().x;
    let box_h = 48.0;
    let box_top = full.t + (full.h() * 0.30).clamp(56.0, 260.0);

    // Search box: clicking it moves typing to the address bar.
    let box_rect = Rect::xywh(cx - box_w / 2.0, box_top, box_w, box_h);
    let id = id_of("ntp-search");
    let resp = ui.interact(id, box_rect);
    let h = ui.anim(id, resp.hovered as u8 as f32, 0.14);
    ui.g.fill_rect(box_rect, box_h / 2.0, theme::CARD.lerp(theme::FIELD_HOVER, h));
    ui.g.stroke_rect(box_rect, box_h / 2.0, theme::BORDER, 1.0);
    icons::search(&mut ui.g, pt(box_rect.l + 26.0, box_rect.center().y), 17.0, theme::TEXT_DIM);
    let hint = format!("Search with {} or enter address", engine.name());
    ui.g.text_ex(
        Rect::ltrb(box_rect.l + 48.0, box_rect.t, box_rect.r - 20.0, box_rect.b),
        &hint,
        16.0,
        theme::TEXT_FAINT,
        Align::Left,
        false,
        true,
    );
    if resp.clicked {
        actions.push(AppAction::BeginEdit);
    }

    let per_row = ((box_w / TILE_W) as usize).clamp(1, MAX_PER_ROW);
    let grid_top = box_rect.b + 40.0;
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
        ui.g.fill_circle(icon_c, 22.0, theme::CARD);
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
            theme::TEXT_DIM.lerp(theme::TEXT, h),
            Align::Center,
            false,
            true,
        );

        // Drawn last so it stays above the tile wash, with its own hover/press state.
        if let Some((xh, xp)) = x_state {
            ui.g.fill_circle(x_rect.center(), 10.0, wash(xh.max(0.5), xp));
            icons::close(&mut ui.g, x_rect.center(), 7.0, theme::TEXT_DIM.lerp(theme::TEXT, xh));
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
    ui.g.pop_clip();
}
