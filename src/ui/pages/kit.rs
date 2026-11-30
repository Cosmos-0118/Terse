//! Pieces shared by the History page and Settings' activity log: the scrolling pane, page
//! header, type-to-search field, filter chips and the warning button.

use std::time::Duration;

use crate::platform::gfx::{Align, Color, Gfx, Pt, Rect, pt};
use crate::ui::widgets::{icon_button, wash};
use crate::ui::{Input, Resp, Ui, icons, id_of, theme};

pub const RADIUS: f32 = 12.0;
pub const TOP_PAD: f32 = 32.0;
pub const CARD_BORDER: Color = Color::rgba(255, 255, 255, 0.06);
pub const SELECTED: Color = Color::rgba(138, 180, 248, 0.14);
/// Amber, for "replaced" rather than "blocked".
pub const WARN: Color = Color::rgb(253, 214, 99);

const CHIP_H: f32 = 32.0;

pub fn panel(ui: &mut Ui, r: Rect) {
    ui.g.fill_rect(r, RADIUS, theme::CARD);
    ui.g.stroke_rect(r, RADIUS, CARD_BORDER, 1.0);
}

/// Left edge and width of the centred content column.
pub fn column(pane: Rect, max: f32) -> (f32, f32) {
    let w = (pane.w() - 64.0).clamp(280.0, max);
    (pane.l + ((pane.w() - w) / 2.0).max(16.0), w)
}

/// A vertically scrolling pane with an overlay scrollbar.
#[derive(Default)]
pub struct Scroll {
    pub offset: f32,
    content_h: f32,
}

impl Scroll {
    /// Paints the page background, clips to `pane` and applies the mouse wheel. The pointer
    /// only reaches widgets while it is over the pane, so rows scrolled up under the toolbar
    /// can't be clicked through it. Pass the returned input to [`Scroll::end`].
    pub fn begin(&mut self, ui: &mut Ui, pane: Rect) -> Input {
        ui.g.fill_rect(pane, 0.0, theme::PAGE);
        ui.g.push_clip(pane);
        let real = ui.input;
        if !pane.contains(ui.input.mouse) {
            ui.input.mouse_in = false;
        }
        let max = (self.content_h - pane.h()).max(0.0);
        self.offset = (self.offset + ui.input.wheel).clamp(0.0, max);
        real
    }

    pub fn end(&mut self, ui: &mut Ui, pane: Rect, content_h: f32, real: Input) {
        self.content_h = content_h;
        let max = (content_h - pane.h()).max(0.0);
        if max > 0.0 {
            let th = (pane.h() * pane.h() / content_h).max(32.0);
            let ty = pane.t + (pane.h() - th) * (self.offset / max);
            ui.g.fill_rect(Rect::xywh(pane.r - 8.0, ty, 4.0, th), 2.0, Color::rgba(255, 255, 255, 0.16));
        }
        ui.g.pop_clip();
        ui.input = real;
    }
}

/// Accent icon, title and one-line description. Returns the y below the header. `reserve` keeps
/// that much room free at the right for controls the caller places.
#[allow(clippy::too_many_arguments)]
pub fn header(
    ui: &mut Ui,
    x: f32,
    w: f32,
    y: f32,
    reserve: f32,
    title: &str,
    subtitle: &str,
    icon: impl FnOnce(&mut Gfx, Pt, Color),
) -> f32 {
    icon(&mut ui.g, pt(x + 14.0, y + 22.0), theme::ACCENT);
    let tx = x + 42.0;
    let tr = (x + w - reserve).max(tx + 80.0);
    ui.g.text_ex(Rect::ltrb(tx, y - 2.0, tr, y + 26.0), title, 24.0, theme::TEXT, Align::Left, true, true);
    ui.g.text_ex(Rect::ltrb(tx, y + 26.0, tr, y + 46.0), subtitle, 13.0, theme::TEXT_DIM, Align::Left, false, true);
    y + 44.0
}

/// A search box that is always ready for typing: the page has no other text input, so
/// characters the shell collected this frame go straight into `text`. Escape clears it.
pub fn search_field(ui: &mut Ui, id: u64, rect: Rect, text: &mut String, placeholder: &str) {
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
    let r = rect.h() / 2.0;
    ui.g.fill_rect(rect, r, theme::FIELD);
    // Accent only while filtering, so an idle box doesn't read as focused.
    if text.is_empty() {
        ui.g.stroke_rect(rect, r, theme::BORDER, 1.0);
    } else {
        ui.g.stroke_rect(rect, r, theme::ACCENT.mul_alpha(0.8), 1.5);
    }
    icons::search(&mut ui.g, pt(rect.l + 22.0, cy), 15.0, theme::TEXT_DIM);

    let left = rect.l + 42.0;
    let right = rect.r - 44.0;
    let line = Rect::ltrb(left, cy - 12.0, right, cy + 12.0);
    if text.is_empty() {
        ui.g.text_ex(line, placeholder, 14.0, theme::TEXT_FAINT, Align::Left, false, true);
    } else {
        ui.g.text_ex(line, text, 14.0, theme::TEXT, Align::Left, false, true);
    }
    let caret_x = (left + ui.g.measure(text, 14.0, false)).min(right);
    if ((ui.time / 0.5) as u64).is_multiple_of(2) {
        ui.g.line(pt(caret_x + 1.0, cy - 9.0), pt(caret_x + 1.0, cy + 9.0), theme::TEXT, 1.2);
    }
    ui.request_frame_after(Duration::from_millis(500));

    if !text.is_empty() {
        let clear = Rect::xywh(rect.r - 38.0, cy - 14.0, 28.0, 28.0);
        if icon_button(ui, id ^ 0x5, clear, true, |g, c, col| icons::close(g, c, 10.0, col)).clicked {
            text.clear();
        }
    }
}

/// One pill-shaped filter. Returns its rectangle and whether it was clicked.
fn chip(ui: &mut Ui, id: u64, at: Pt, label: &str, on: bool) -> (Rect, bool) {
    let w = ui.g.measure(label, 13.0, true) + 28.0;
    let r = Rect::xywh(at.x, at.y, w, CHIP_H);
    let resp = ui.interact(id, r);
    let (h, p) = ui.hover_press(id, &resp);
    if on {
        ui.g.fill_rect(r, CHIP_H / 2.0, SELECTED);
    } else {
        ui.g.stroke_rect(r, CHIP_H / 2.0, theme::BORDER, 1.0);
        if h > 0.0 {
            ui.g.fill_rect(r, CHIP_H / 2.0, wash(h, p));
        }
    }
    let col = if on { theme::ACCENT } else { theme::TEXT };
    ui.g.text_ex(r, label, 13.0, col, Align::Center, on, false);
    (r, resp.clicked)
}

/// Lays chips out left to right, wrapping at width `w`. Returns the bottom y and the index
/// of the chip clicked this frame.
pub fn chip_row(ui: &mut Ui, tag: &str, x: f32, y: f32, w: f32, items: &[(String, bool)]) -> (f32, Option<usize>) {
    let (mut cx, mut cy) = (x, y);
    let mut clicked = None;
    for (i, (label, on)) in items.iter().enumerate() {
        let cw = ui.g.measure(label, 13.0, true) + 28.0;
        if cx > x && cx + cw > x + w {
            cx = x;
            cy += CHIP_H + 8.0;
        }
        let (r, hit) = chip(ui, id_of((tag, i)), pt(cx, cy), label, *on);
        if hit {
            clicked = Some(i);
        }
        cx = r.r + 8.0;
    }
    (cy + CHIP_H, clicked)
}

/// Rounded button in the warning colour, for destructive confirmations.
pub fn danger_button(ui: &mut Ui, id: u64, rect: Rect, label: &str) -> bool {
    let resp: Resp = ui.interact(id, rect);
    let (h, p) = ui.hover_press(id, &resp);
    ui.g.fill_rect(rect, 8.0, theme::DANGER.mul_alpha(0.16 + 0.10 * h + 0.10 * p));
    ui.g.text_ex(rect, label, 13.0, theme::DANGER, Align::Center, true, true);
    resp.clicked
}
