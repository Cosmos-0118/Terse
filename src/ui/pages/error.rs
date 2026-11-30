//! Error card shown when WebView2 can't start.

use crate::platform::gfx::{Align, Rect};
use crate::ui::widgets::button;
use crate::ui::{Ui, id_of, theme};

/// Returns true when "Try again" is clicked.
pub fn render(ui: &mut Ui, rect: Rect, err: &str) -> bool {
    let card = Rect::center_size(rect.center(), rect.w().min(520.0), 170.0);
    ui.g.fill_rect(card, 12.0, theme::card());
    ui.g.text(
        Rect::xywh(card.l + 20.0, card.t + 16.0, card.w() - 40.0, 28.0),
        "This page can't be displayed",
        17.0,
        theme::text(),
    );
    ui.g.text_ex(
        Rect::xywh(card.l + 20.0, card.t + 48.0, card.w() - 40.0, 56.0),
        err,
        12.5,
        theme::text_dim(),
        Align::Left,
        false,
        true,
    );
    let btn = Rect::xywh(card.l + 20.0, card.b - 52.0, 110.0, 34.0);
    button(ui, id_of("retry"), btn, "Try again", true)
}
