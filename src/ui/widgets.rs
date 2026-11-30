//! Shared immediate-mode widgets.

use crate::platform::gfx::{Align, Color, Gfx, Pt, Rect, pt};
use crate::ui::{Resp, Ui, theme};

/// Translucent button wash for the given hover / press amounts.
pub fn wash(h: f32, p: f32) -> Color {
    theme::button_hover()
        .lerp(theme::button_press(), p)
        .mul_alpha(h)
}

/// A round, borderless toolbar button that draws its icon with `paint`.
pub fn icon_button(
    ui: &mut Ui,
    id: u64,
    rect: Rect,
    enabled: bool,
    paint: impl FnOnce(&mut Gfx, Pt, Color),
) -> Resp {
    let resp = if enabled {
        ui.interact(id, rect)
    } else {
        Resp::default()
    };
    let (h, p) = ui.hover_press(id, &resp);
    if h > 0.0 {
        ui.g.fill_rect(rect, rect.w() / 2.0, wash(h, p));
    }
    let col = if enabled {
        theme::icon().lerp(theme::text(), h)
    } else {
        theme::text_faint()
    };
    paint(&mut ui.g, rect.center(), col);
    resp
}

/// iOS-style switch at `origin`; returns true when clicked.
pub fn toggle(ui: &mut Ui, id: u64, origin: Pt, on: bool) -> bool {
    let rect = Rect::xywh(origin.x, origin.y, 36.0, 20.0);
    let resp = ui.interact(id, rect);
    let t = ui.anim(id, on as u8 as f32, 0.12);
    let track = theme::toggle_off().lerp(theme::accent_strong(), t);
    ui.g.fill_rect(rect, 10.0, track);
    let x = rect.l + 10.0 + (rect.w() - 20.0) * t;
    ui.g.fill_circle(pt(x, rect.center().y), 7.0, Color::WHITE);
    resp.clicked
}

/// Rounded text button; returns true when clicked.
pub fn button(ui: &mut Ui, id: u64, rect: Rect, label: &str, enabled: bool) -> bool {
    let resp = if enabled {
        ui.interact(id, rect)
    } else {
        Resp::default()
    };
    let (h, p) = ui.hover_press(id, &resp);
    ui.g.fill_rect(rect, 8.0, theme::chip().lerp(theme::chip_hover(), h));
    if p > 0.0 {
        ui.g.fill_rect(rect, 8.0, wash(1.0, p));
    }
    let col = if enabled { theme::text() } else { theme::text_faint() };
    ui.g.text_ex(rect, label, 13.0, col, Align::Center, false, true);
    resp.clicked
}
