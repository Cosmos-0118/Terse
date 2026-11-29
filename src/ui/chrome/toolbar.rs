//! Toolbar: back / forward / reload, the address bar, ad-block shield, and settings.
//!
//! The address text itself is edited by a native EDIT control the shell positions over
//! `OmniboxState::text_rect`; this module paints the field around it and the idle text.

use crate::platform::gfx::{Align, Color, Pt, Rect, pt};
use crate::model::omnibox::{self, Security};
use crate::model::settings::SearchEngine;
use crate::model::tab::{Page, SETTINGS_URL, Tab};
use crate::app::actions::AppAction;
use crate::ui::widgets::{icon_button, wash};
use crate::ui::{Ui, icons, id_of, theme};

pub const HEIGHT: f32 = 46.0;
const FIELD_H: f32 = 34.0;
/// Toolbar buttons match the address field's height so every hover pill lines up.
const BTN: f32 = 34.0;
/// Outer padding at both ends of the toolbar.
const PAD: f32 = 8.0;
/// Space between the address field and its neighbouring buttons.
const GAP: f32 = 8.0;
/// Space between adjacent buttons.
const BTN_GAP: f32 = 2.0;
const TEXT_SIZE: f32 = 14.0;
pub const EDIT_H: f32 = 20.0;

#[derive(Default)]
pub struct OmniboxState {
    /// The native edit control is showing and has focus.
    pub editing: bool,
    /// Where the shell should place the edit control (DIPs). Updated every frame.
    pub text_rect: Rect,
    /// Set by the controller: begin editing, seeded with this text.
    pub begin: Option<String>,
}

pub struct ToolbarData<'a> {
    pub tab: &'a Tab,
    pub adblock_on: bool,
    pub search_engine: SearchEngine,
}

pub fn render(
    ui: &mut Ui,
    full: Rect,
    omni: &mut OmniboxState,
    data: ToolbarData<'_>,
    actions: &mut Vec<AppAction>,
) {
    let tab = data.tab;
    let is_web = tab.page() == Page::Web;
    ui.g.fill_rect(full, 0.0, theme::TOOLBAR);

    let cy = full.center().y;
    let btn_at = |left: f32, w: f32| Rect::xywh(left, cy - BTN / 2.0, w, BTN);
    let mut x = full.l + PAD;

    if icon_button(ui, id_of("tb-back"), btn_at(x, BTN), tab.can_go_back, |g, c, col| {
        icons::arrow_left(g, c, 14.0, col)
    })
    .clicked
    {
        actions.push(AppAction::Back);
    }
    x += BTN + BTN_GAP;
    if icon_button(ui, id_of("tb-fwd"), btn_at(x, BTN), tab.can_go_forward, |g, c, col| {
        icons::arrow_right(g, c, 14.0, col)
    })
    .clicked
    {
        actions.push(AppAction::Forward);
    }
    x += BTN + BTN_GAP;
    let loading = tab.loading && is_web;
    let reload = icon_button(ui, id_of("tb-reload"), btn_at(x, BTN), is_web, |g, c, col| {
        if loading {
            icons::close(g, c, 11.0, col);
        } else {
            icons::reload(g, c, 15.0, col);
        }
    });
    if reload.clicked {
        actions.push(if loading {
            AppAction::Stop
        } else {
            AppAction::Reload
        });
    }
    x += BTN + GAP;

    // Right-hand buttons are anchored to the true right edge so PAD matches on both sides;
    // the address field fills whatever is left in between.
    let gear_left = full.r - PAD - BTN;
    let shield_w = shield_width(tab.blocked);
    let shield_left = gear_left - BTN_GAP - shield_w;
    let field = Rect::ltrb(x, cy - FIELD_H / 2.0, (shield_left - GAP).max(x + 120.0), cy + FIELD_H / 2.0);
    address_field(ui, field, omni, &data, actions);

    shield_button(ui, btn_at(shield_left, shield_w), data.adblock_on, tab.blocked, actions);
    if icon_button(ui, id_of("tb-gear"), btn_at(gear_left, BTN), true, |g, c, col| {
        icons::gear(g, c, 16.0, col)
    })
    .clicked
    {
        actions.push(AppAction::OpenSettings);
    }

    // Bottom hairline + indeterminate progress bar.
    let bottom = full.b - 0.5;
    ui.g.line(pt(full.l, bottom), pt(full.r, bottom), theme::FRAME, 1.0);
    if loading {
        let t = ui.time as f32;
        let w = full.w() * 0.3;
        let bx = full.l - w + ((t * 0.9).fract()) * (full.w() + w);
        let bar = Rect::ltrb(bx.max(full.l), bottom - 2.0, (bx + w).min(full.r), bottom);
        ui.g.fill_rect(bar, 0.0, theme::ACCENT);
        ui.request_animation();
    }
}

fn address_field(
    ui: &mut Ui,
    rect: Rect,
    omni: &mut OmniboxState,
    data: &ToolbarData<'_>,
    actions: &mut Vec<AppAction>,
) {
    let tab = data.tab;
    let page = tab.page();
    let id = id_of("tb-omnibox");
    let resp = ui.interact(id, rect);
    let editing = omni.editing;
    let h = ui.anim(id, (resp.hovered || editing) as u8 as f32, 0.14);

    ui.g.fill_rect(rect, FIELD_H / 2.0, theme::FIELD.lerp(theme::FIELD_HOVER, h));
    if editing {
        ui.g.stroke_rect(rect, FIELD_H / 2.0, theme::ACCENT, 1.5);
    }
    if resp.clicked && !editing {
        actions.push(AppAction::BeginEdit);
    }

    // Site security indicator.
    let icon_c = pt(rect.l + 18.0, rect.center().y);
    let mut text_left = rect.l + 34.0;
    match (page, omnibox::security_of(&tab.url)) {
        (Page::Web, Security::Secure) if !editing => icons::lock(&mut ui.g, icon_c, 12.0, theme::TEXT_DIM),
        (Page::Web, Security::Insecure) if !editing => {
            icons::info(&mut ui.g, icon_c, 14.0, theme::DANGER);
            let label = "Not secure";
            let w = ui.g.measure(label, 12.5, false);
            let x = icon_c.x + 12.0;
            ui.g.text(Rect::ltrb(x, rect.t, x + w + 4.0, rect.b), label, 12.5, theme::DANGER);
            let sep_x = (x + w + 8.0).round() + 0.5;
            ui.g.line(
                pt(sep_x, rect.t + 9.0),
                pt(sep_x, rect.b - 9.0),
                theme::BORDER,
                1.0,
            );
            text_left = sep_x + 8.0;
        }
        (Page::Settings, _) if !editing => icons::gear(&mut ui.g, icon_c, 13.0, theme::TEXT_DIM),
        _ => icons::search(&mut ui.g, icon_c, 14.0, theme::TEXT_DIM),
    }

    let text_rect = Rect::ltrb(text_left, rect.t, rect.r - 14.0, rect.b);
    omni.text_rect = Rect::ltrb(
        text_left,
        rect.center().y - EDIT_H / 2.0,
        rect.r - 14.0,
        rect.center().y + EDIT_H / 2.0,
    );
    if !editing {
        let shown = match page {
            Page::NewTab => String::new(),
            Page::Settings => SETTINGS_URL.to_string(),
            Page::Web => omnibox::display_url(&tab.url),
        };
        if shown.is_empty() {
            let hint = format!("Search {} or type a URL", data.search_engine.name());
            ui.g.text_ex(text_rect, &hint, TEXT_SIZE, theme::TEXT_FAINT, Align::Left, false, true);
        } else {
            ui.g.text_ex(text_rect, &shown, TEXT_SIZE, theme::TEXT, Align::Left, false, true);
        }
    }
}

fn shield_width(blocked: u64) -> f32 {
    if blocked > 0 {
        BTN + 8.0 * blocked.to_string().len() as f32 + 4.0
    } else {
        BTN
    }
}

fn shield_button(ui: &mut Ui, rect: Rect, on: bool, blocked: u64, actions: &mut Vec<AppAction>) {
    let id = id_of("tb-shield");
    let resp = ui.interact(id, rect);
    let (h, p) = ui.hover_press(id, &resp);
    if h > 0.0 {
        ui.g.fill_rect(rect, BTN / 2.0, wash(h, p));
    }
    let icon_c: Pt = pt(rect.l + BTN / 2.0, rect.center().y);
    if on {
        icons::shield(&mut ui.g, icon_c, 16.0, theme::ACCENT, true);
    } else {
        let col: Color = theme::ICON.lerp(theme::TEXT, h);
        icons::shield(&mut ui.g, icon_c, 16.0, col, false);
    }
    if blocked > 0 {
        let col = if on { theme::TEXT_DIM } else { theme::TEXT_FAINT };
        let r = Rect::ltrb(icon_c.x + 12.0, rect.t, rect.r, rect.b);
        ui.g.text(r, &blocked.to_string(), 12.0, col);
    }
    if resp.clicked {
        actions.push(AppAction::ToggleAdblock);
    }
}
