//! Toolbar: back / forward / reload, the address bar, ad-block shield, and settings.
//!
//! The address text itself is edited by a native EDIT control the shell positions over
//! `OmniboxState::text_rect`; this module paints the field around it and the idle text.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use crate::app::actions::AppAction;
use crate::model::downloads::DownloadSummary;
use crate::model::omnibox::{self, Security};
use crate::model::settings::SearchEngine;
use crate::model::tab::{
    BOOKMARKS_URL, DOWNLOADS_URL, EDITOR_URL, HISTORY_URL, Page, SETTINGS_URL, Tab,
};
use crate::platform::gfx::{Align, Color, Pt, Rect, pt};
use crate::ui::widgets::{button, icon_button, wash};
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
    /// Full outer address pill rectangle (DIPs), used to anchor the autocomplete dropdown.
    pub bar_rect: Rect,
    /// Set by the controller: begin editing, seeded with this text.
    pub begin: Option<String>,
    /// `begin` restores a tab's unsubmitted draft: caret at the end instead of select-all.
    pub restore: bool,
    /// The shell should stop editing (the tab switched to one without a draft).
    pub end: bool,
    /// The tab whose address the edit control is showing.
    pub tab: u64,
}

pub struct ToolbarData<'a> {
    pub tab: &'a Tab,
    pub adblock_on: bool,
    /// Shields are turned off for this tab's site.
    pub site_trusted: bool,
    /// A popup (`true`) or redirect (`false`) was just blocked and can still be allowed.
    pub notice: Option<bool>,
    /// A site is asking for a permission, e.g. "Allow notifications?".
    pub permission: Option<&'a str>,
    /// Brief status pill in the toolbar (e.g. "Copied URL").
    pub toast: Option<&'a str>,
    pub search_engine: SearchEngine,
    pub downloads: DownloadSummary,
    /// A download finished recently and the user hasn't opened `terse://downloads` yet.
    pub download_done_badge: bool,
    /// Whether the active tab's URL is currently bookmarked.
    pub bookmarked: bool,
    /// True when this window is an Incognito window.
    pub incognito: bool,
    /// True when this Incognito window routes traffic through Tor.
    pub tor_mode: bool,
    /// True while Tor is still downloading/bootstrapping.
    pub tor_connecting: bool,
    /// True when a custom SOCKS5/HTTP proxy is active for this Incognito window.
    pub proxy_active: bool,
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
    ui.g.fill_rect(full, 0.0, theme::toolbar());

    let cy = full.center().y;
    let btn_at = |left: f32, w: f32| Rect::xywh(left, cy - BTN / 2.0, w, BTN);
    let mut x = full.l + PAD;

    let back_rect = btn_at(x, BTN);
    let back = icon_button(ui, id_of("tb-back"), back_rect, tab.can_go_back, |g, c, col| {
        icons::arrow_left(g, c, 14.0, col)
    });
    ui.tooltip(id_of("tb-back"), back_rect, "Back (Alt+←)");
    if back.clicked {
        actions.push(AppAction::Back);
    } else if back.middle_clicked {
        actions.push(AppAction::BackInNewTab);
    }
    x += BTN + BTN_GAP;
    let fwd_rect = btn_at(x, BTN);
    let fwd = icon_button(ui, id_of("tb-fwd"), fwd_rect, tab.can_go_forward, |g, c, col| {
        icons::arrow_right(g, c, 14.0, col)
    });
    ui.tooltip(id_of("tb-fwd"), fwd_rect, "Forward (Alt+→)");
    if fwd.clicked {
        actions.push(AppAction::Forward);
    } else if fwd.middle_clicked {
        actions.push(AppAction::ForwardInNewTab);
    }
    x += BTN + BTN_GAP;
    let loading = tab.loading && is_web;
    let reload_rect = btn_at(x, BTN);
    let reload = icon_button(ui, id_of("tb-reload"), reload_rect, is_web, |g, c, col| {
        if loading {
            icons::close(g, c, 11.0, col);
        } else {
            icons::reload(g, c, 15.0, col);
        }
    });
    ui.tooltip(
        id_of("tb-reload"),
        reload_rect,
        if loading { "Stop" } else { "Reload (Ctrl+R)" },
    );
    if reload.clicked {
        actions.push(if loading {
            AppAction::Stop
        } else {
            AppAction::Reload
        });
    } else if reload.middle_clicked
        || (!is_web && ui.input.mid_released && ui.input.mouse_in && reload_rect.contains(ui.input.mouse))
    {
        actions.push(AppAction::DuplicateTab);
    }
    x += BTN + GAP;

    // Right-hand buttons are anchored to the true right edge so PAD matches on both sides;
    // the address field fills whatever is left in between.
    let gear_left = full.r - PAD - BTN;
    let incog_w = if data.incognito {
        if full.w() >= 520.0 {
            if data.tor_mode {
                if data.tor_connecting { 86.0 } else { 66.0 }
            } else if data.proxy_active {
                84.0
            } else {
                98.0
            }
        } else {
            BTN
        }
    } else {
        BTN
    };
    let incog_left = gear_left - BTN_GAP - incog_w;
    let dl_left = incog_left - BTN_GAP - BTN;
    let shield_w = shield_width(tab.blocked);
    let shield_left = dl_left - BTN_GAP - shield_w;
    let toast = data.toast.filter(|_| full.w() >= 520.0);
    let toast_w = toast.map_or(0.0, |msg| ui.g.measure(msg, 12.0, false) + 34.0);
    let ask = data.permission.filter(|_| toast.is_none() && full.w() >= 760.0);
    let pill = if toast.is_none() && ask.is_none() {
        data.notice.filter(|_| full.w() >= 760.0)
    } else {
        None
    };
    let pill_left = shield_left - GAP - PILL_W;
    let toast_left = shield_left - GAP - toast_w;
    let field_r = if toast.is_some() {
        toast_left - GAP
    } else if pill.is_some() || ask.is_some() {
        pill_left - GAP
    } else {
        shield_left - GAP
    };
    let field = Rect::ltrb(x, cy - FIELD_H / 2.0, field_r.max(x + 120.0), cy + FIELD_H / 2.0);
    address_field(ui, field, omni, &data, actions);

    if let Some(msg) = toast {
        toast_pill(ui, Rect::xywh(toast_left, cy - PILL_H / 2.0, toast_w, PILL_H), msg);
    } else if let Some(question) = ask {
        permission_pill(ui, Rect::xywh(pill_left, cy - PILL_H / 2.0, PILL_W, PILL_H), question, actions);
    } else if let Some(popup) = pill {
        notice_pill(ui, Rect::xywh(pill_left, cy - PILL_H / 2.0, PILL_W, PILL_H), popup, actions);
    }
    shield_button(
        ui,
        btn_at(shield_left, shield_w),
        data.adblock_on,
        data.site_trusted,
        tab.blocked,
        actions,
    );
    downloads_button(
        ui,
        btn_at(dl_left, BTN),
        data.downloads,
        data.download_done_badge,
        tab.page() == Page::Downloads,
        actions,
    );
    let incog_rect = btn_at(incog_left, incog_w);
    if data.incognito {
        let label = if data.tor_mode {
            if data.tor_connecting { "Tor..." } else { "Tor" }
        } else if data.proxy_active {
            "Proxy"
        } else {
            "Incognito"
        };
        incognito_badge(ui, incog_rect, incog_w > BTN + 4.0, label, actions);
    } else {
        let incog_resp = icon_button(ui, id_of("tb-incognito"), incog_rect, true, |g, c, col| {
            icons::incognito(g, c, 17.0, col)
        });
        if incog_resp.clicked {
            actions.push(AppAction::NewIncognitoWindow);
        } else if incog_resp.right_clicked {
            actions.push(AppAction::IncognitoLauncherMenu {
                pos: pt(incog_rect.l, incog_rect.b + 4.0),
            });
        }
        ui.tooltip(
            id_of("tb-incognito"),
            incog_rect,
            "New Incognito window (Ctrl+Shift+N) · Right-click for Tor",
        );
    }
    let gear_rect = btn_at(gear_left, BTN);
    if icon_button(ui, id_of("tb-gear"), gear_rect, true, |g, c, col| {
        icons::gear(g, c, 16.0, col)
    })
    .clicked
    {
        actions.push(AppAction::OpenSettings);
    }
    ui.tooltip(id_of("tb-gear"), gear_rect, "Settings (Ctrl+,)");
    // Bottom hairline + smooth milestone-driven loading progress bar.
    let bottom = full.b - 0.5;
    ui.g.line(pt(full.l, bottom), pt(full.r, bottom), theme::frame(), 1.0);
    if is_web && tab.load.is_visible() {
        let alpha = tab.load.opacity;
        let fill_w = (full.w() * tab.load.value).clamp(2.0, full.w());
        let bar = Rect::ltrb(full.l, full.b - 2.5, full.l + fill_w, full.b);
        let base_l = theme::accent_strong().mul_alpha(alpha);
        let base_r = theme::accent().mul_alpha(alpha);
        let tip = Color::rgba(206, 228, 255, alpha);

        if tab.load.is_active() && fill_w > 24.0 {
            // Subtle traveling sheen with sinusoidal edge fade so the loop has zero seam.
            let phase = (tab.load.elapsed * 0.75).fract();
            let center = phase.clamp(0.04, 0.94);
            let lo = (center - 0.18).max(0.0);
            let hi = (center + 0.18).min(0.98);
            let strength = (phase * std::f32::consts::PI).sin() * 0.52;
            let sheen = Color::rgba(206, 228, 255, alpha);
            let stops = [
                (0.0, base_l),
                (lo, base_l.lerp(base_r, lo)),
                (center, base_l.lerp(base_r, center).lerp(sheen, strength)),
                (hi, base_l.lerp(base_r, hi)),
                (1.0, tip),
            ];
            ui.g.fill_rect_gradient_h(bar, &stops);
        } else {
            let stops = [(0.0, base_l), (0.85, base_r), (1.0, tip)];
            ui.g.fill_rect_gradient_h(bar, &stops);
        }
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
    let editing = omni.editing;
    let show_star = page == Page::Web && !editing && rect.w() >= 160.0;
    let star_rect = show_star.then(|| Rect::center_size(pt(rect.r - 17.0, rect.center().y), 24.0, 24.0));
    let star_id = id_of("tb-star");
    let star_resp = star_rect.map(|r| ui.interact(star_id, r));

    let show_zoom = page == Page::Web && !editing && tab.is_zoomed() && rect.w() >= 210.0;
    let zoom_layout = show_zoom.then(|| {
        let label = format!("{}%", tab.zoom_percent());
        let w = (ui.g.measure(&label, 11.5, false) + 14.0).max(40.0);
        let h = 22.0;
        let right = star_rect.map_or(rect.r - 6.0, |sr| sr.l - 4.0);
        let r = Rect::xywh(right - w, rect.center().y - h / 2.0, w, h);
        (label, r)
    });
    let zoom_id = id_of("tb-zoom");
    let zoom_resp = zoom_layout.as_ref().map(|(_, r)| ui.interact(zoom_id, *r));

    // The padlock (or "Not secure" mark) opens what this site may do.
    let show_site = page == Page::Web && !editing && omnibox::security_of(&tab.url) != Security::Internal;
    let site_rect = Rect::center_size(pt(rect.l + 18.0, rect.center().y), 26.0, 26.0);
    let site_id = id_of("tb-site");
    let site_resp = show_site.then(|| ui.interact(site_id, site_rect));

    let id = id_of("tb-omnibox");
    let resp = ui.interact(id, rect);
    let inner_hovered = zoom_resp.is_some_and(|r| r.hovered)
        || star_resp.is_some_and(|r| r.hovered)
        || site_resp.is_some_and(|r| r.hovered);
    let h = ui.anim(id, ((resp.hovered && !inner_hovered) || editing) as u8 as f32, 0.14);

    ui.g.fill_rect(rect, FIELD_H / 2.0, theme::field().lerp(theme::field_hover(), h));
    if editing {
        ui.g.stroke_rect(rect, FIELD_H / 2.0, theme::accent(), 1.5);
    }
    if resp.clicked && !editing && !inner_hovered {
        actions.push(AppAction::BeginEdit);
    }
    if let Some(sr) = site_resp {
        let sh = ui.anim(site_id, sr.hovered as u8 as f32, 0.12);
        if sh > 0.0 {
            ui.g.fill_rect(site_rect, site_rect.h() / 2.0, wash(sh, 0.0));
        }
        ui.tooltip(site_id, site_rect, "Site information and permissions");
        if sr.clicked || sr.right_clicked {
            actions.push(AppAction::SiteMenu {
                pos: pt(site_rect.l - 4.0, rect.b + 6.0),
            });
        }
    }

    // Site security indicator. Typed text that is parked while the bar is not focused (the
    // window lost focus, or the page was clicked) shows in place of the address.
    let icon_c = pt(rect.l + 18.0, rect.center().y);
    let mut text_left = rect.l + 34.0;
    let parked_draft = tab.draft.as_deref().filter(|d| !editing && !d.trim().is_empty());
    match (page, omnibox::security_of(&tab.url)) {
        _ if parked_draft.is_some() => icons::search(&mut ui.g, icon_c, 14.0, theme::text_dim()),
        (Page::Web, Security::Secure) if !editing => icons::lock(&mut ui.g, icon_c, 12.0, theme::text_dim()),
        (Page::Web, Security::Onion) if !editing => {
            icons::lock(&mut ui.g, icon_c, 12.0, theme::accent());
            let label = "Onion";
            let w = ui.g.measure(label, 12.0, true);
            let x = icon_c.x + 11.0;
            ui.g.text_ex(Rect::ltrb(x, rect.t, x + w + 4.0, rect.b), label, 12.0, theme::accent(), Align::Left, true, true);
            let sep_x = (x + w + 8.0).round() + 0.5;
            ui.g.line(
                pt(sep_x, rect.t + 9.0),
                pt(sep_x, rect.b - 9.0),
                theme::border(),
                1.0,
            );
            text_left = sep_x + 8.0;
        }
        (Page::Web, Security::Insecure) if !editing => {
            icons::info(&mut ui.g, icon_c, 14.0, theme::danger());
            let label = "Not secure";
            let w = ui.g.measure(label, 12.5, false);
            let x = icon_c.x + 12.0;
            ui.g.text(Rect::ltrb(x, rect.t, x + w + 4.0, rect.b), label, 12.5, theme::danger());
            let sep_x = (x + w + 8.0).round() + 0.5;
            ui.g.line(
                pt(sep_x, rect.t + 9.0),
                pt(sep_x, rect.b - 9.0),
                theme::border(),
                1.0,
            );
            text_left = sep_x + 8.0;
        }
        (Page::Settings, _) if !editing => icons::gear(&mut ui.g, icon_c, 13.0, theme::text_dim()),
        (Page::History, _) if !editing => icons::clock(&mut ui.g, icon_c, 14.0, theme::text_dim()),
        (Page::Downloads, _) if !editing => icons::download(&mut ui.g, icon_c, 14.0, theme::text_dim()),
        (Page::Bookmarks, _) if !editing => icons::star(&mut ui.g, icon_c, 14.0, theme::text_dim(), true),
        (Page::Incognito, _) if !editing => icons::incognito(&mut ui.g, icon_c, 14.0, theme::accent()),
        _ => icons::search(&mut ui.g, icon_c, 14.0, theme::text_dim()),
    }

    let text_right = zoom_layout
        .as_ref()
        .map(|(_, r)| r.l - 8.0)
        .or_else(|| star_rect.map(|sr| sr.l - 6.0))
        .unwrap_or(rect.r - 14.0);
    let text_rect = Rect::ltrb(text_left, rect.t, text_right, rect.b);
    omni.bar_rect = rect;
    omni.text_rect = Rect::ltrb(
        text_left,
        rect.center().y - EDIT_H / 2.0,
        rect.r - 14.0,
        rect.center().y + EDIT_H / 2.0,
    );
    if !editing {
        let shown = match page {
            _ if parked_draft.is_some() => parked_draft.unwrap_or_default().to_string(),
            Page::NewTab => String::new(),
            Page::Settings => SETTINGS_URL.to_string(),
            Page::History => HISTORY_URL.to_string(),
            Page::Downloads => DOWNLOADS_URL.to_string(),
            Page::Bookmarks => BOOKMARKS_URL.to_string(),
            Page::Incognito => crate::model::tab::INCOGNITO_URL.to_string(),
            Page::Editor => EDITOR_URL.to_string(),
            Page::Web => omnibox::display_url(&tab.url),
        };
        if shown.is_empty() {
            let hint = format!("Search {} or type a URL", data.search_engine.name());
            ui.g.text_ex(text_rect, &hint, TEXT_SIZE, theme::text_faint(), Align::Left, false, true);
        } else {
            ui.g.text_ex(text_rect, &shown, TEXT_SIZE, theme::text(), Align::Left, false, true);
        }
    }
    if let (Some((label, zrect)), Some(zresp)) = (zoom_layout, zoom_resp) {
        let (zh, zp) = ui.hover_press(zoom_id, &zresp);
        ui.g.fill_rect(zrect, zrect.h() / 2.0, theme::chip().lerp(theme::chip_hover(), zh));
        if zp > 0.0 {
            ui.g.fill_rect(zrect, zrect.h() / 2.0, wash(1.0, zp));
        }
        let col = theme::text_dim().lerp(theme::text(), zh);
        ui.g.text_ex(zrect, &label, 11.5, col, Align::Center, false, true);
        ui.tooltip(zoom_id, zrect, "Reset zoom (Ctrl+0)");
        if zresp.clicked {
            actions.push(AppAction::ResetZoom);
        }
    }
    if let (Some(srect), Some(sresp)) = (star_rect, star_resp) {
        let (sh, sp) = ui.hover_press(star_id, &sresp);
        if sh > 0.0 {
            ui.g.fill_circle(srect.center(), 12.0, wash(sh, sp));
        }
        let col = if data.bookmarked {
            theme::accent()
        } else {
            theme::text_dim().lerp(theme::text(), sh)
        };
        icons::star(&mut ui.g, srect.center(), 14.0, col, data.bookmarked);
        ui.tooltip(
            star_id,
            srect,
            if data.bookmarked {
                "Remove bookmark (Ctrl+D)"
            } else {
                "Bookmark this tab (Ctrl+D)"
            },
        );
        if sresp.clicked {
            actions.push(AppAction::ToggleBookmark);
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

const PILL_W: f32 = 296.0;
const PILL_H: f32 = 28.0;

/// Brief confirmation pill (e.g. "Copied URL") in the toolbar.
fn toast_pill(ui: &mut Ui, rect: Rect, msg: &str) {
    ui.g.fill_rect(rect, rect.h() / 2.0, theme::chip());
    ui.g.stroke_rect(rect, rect.h() / 2.0, theme::border(), 1.0);
    icons::check(&mut ui.g, pt(rect.l + 14.0, rect.center().y), 11.0, theme::accent());
    let text = Rect::ltrb(rect.l + 24.0, rect.t, rect.r - 10.0, rect.b);
    ui.g.text_ex(text, msg, 12.0, theme::text(), Align::Left, false, true);
}

/// "Blocked redirect · Allow once · Trust site": the way back from a false positive.
fn notice_pill(ui: &mut Ui, rect: Rect, popup: bool, actions: &mut Vec<AppAction>) {
    let label = if popup { "Blocked popup" } else { "Blocked redirect" };
    let text = Rect::ltrb(rect.l, rect.t, rect.l + 116.0, rect.b);
    ui.g.text(text, label, 12.0, theme::text_dim());
    let allow = Rect::xywh(rect.l + 116.0, rect.t, 90.0, rect.h());
    if button(ui, id_of("tb-allow"), allow, "Allow once", true) {
        actions.push(AppAction::AllowBlocked);
    }
    let trust = Rect::xywh(allow.r + 6.0, rect.t, 78.0, rect.h());
    if button(ui, id_of("tb-trust"), trust, "Trust site", true) {
        actions.push(AppAction::ToggleSiteTrust);
    }
}

/// "Allow notifications? · Allow · Block": a site asks for something it needs a yes for.
fn permission_pill(ui: &mut Ui, rect: Rect, question: &str, actions: &mut Vec<AppAction>) {
    let label = Rect::ltrb(rect.l, rect.t, rect.l + 150.0, rect.b);
    ui.g.text_ex(label, question, 12.0, theme::text(), Align::Left, false, true);
    let allow = Rect::xywh(rect.l + 154.0, rect.t, 64.0, rect.h());
    if button(ui, id_of("tb-perm-allow"), allow, "Allow", true) {
        actions.push(AppAction::AnswerPermission(true));
    }
    let block = Rect::xywh(allow.r + 6.0, rect.t, 64.0, rect.h());
    if button(ui, id_of("tb-perm-block"), block, "Block", true) {
        actions.push(AppAction::AnswerPermission(false));
    }
}

/// Prominent tinted pill in Incognito/Tor windows; clicking opens the Incognito window menu.
fn incognito_badge(
    ui: &mut Ui,
    rect: Rect,
    show_label: bool,
    label: &str,
    actions: &mut Vec<AppAction>,
) {
    let id = id_of("tb-incognito-badge");
    let resp = ui.interact(id, rect);
    let (h, p) = ui.hover_press(id, &resp);
    let pill = Rect::ltrb(rect.l, rect.t + 3.0, rect.r, rect.b - 3.0);
    let r = pill.h() / 2.0;
    let base = theme::accent().mul_alpha(0.16 + 0.08 * h + 0.06 * p);
    ui.g.fill_rect(pill, r, base);
    ui.g.stroke_rect(pill, r, theme::accent().mul_alpha(0.32), 1.0);
    let fg = theme::accent().lerp(theme::text(), h * 0.25);
    if show_label {
        icons::incognito(&mut ui.g, pt(pill.l + 16.0, pill.center().y), 15.0, fg);
        ui.g.text_ex(
            Rect::ltrb(pill.l + 28.0, pill.t, pill.r - 8.0, pill.b),
            label,
            12.0,
            fg,
            Align::Left,
            true,
            true,
        );
    } else {
        icons::incognito(&mut ui.g, pill.center(), 16.0, fg);
    }
    ui.tooltip(id, rect, "Incognito window menu");
    if resp.clicked || resp.right_clicked {
        actions.push(AppAction::IncognitoMenu {
            pos: pt(pill.l, pill.b + 4.0),
        });
    }
}

fn shield_button(
    ui: &mut Ui,
    rect: Rect,
    on: bool,
    trusted: bool,
    blocked: u64,
    actions: &mut Vec<AppAction>,
) {
    let on = on && !trusted;
    let id = id_of("tb-shield");
    let resp = ui.interact(id, rect);
    let (h, p) = ui.hover_press(id, &resp);
    if h > 0.0 {
        ui.g.fill_rect(rect, BTN / 2.0, wash(h, p));
    }
    let icon_c: Pt = pt(rect.l + BTN / 2.0, rect.center().y);
    if on {
        icons::shield(&mut ui.g, icon_c, 16.0, theme::accent(), true);
    } else {
        let col: Color = theme::icon().lerp(theme::text(), h);
        icons::shield(&mut ui.g, icon_c, 16.0, col, false);
    }
    if blocked > 0 {
        let col = if on { theme::text_dim() } else { theme::text_faint() };
        let r = Rect::ltrb(icon_c.x + 12.0, rect.t, rect.r, rect.b);
        ui.g.text(r, &blocked.to_string(), 12.0, col);
    }
    if resp.clicked {
        // On a trusted site the shield brings protection back for that site only.
        actions.push(if trusted {
            AppAction::ToggleSiteTrust
        } else {
            AppAction::ToggleAdblock
        });
    }
    let tip = if trusted {
        "Shields paused for this site".to_string()
    } else if on && blocked > 0 {
        format!("Shields up · {blocked} blocked")
    } else if on {
        "Shields up".to_string()
    } else {
        "Shields down".to_string()
    };
    ui.tooltip(id, rect, tip);
}
fn downloads_button(
    ui: &mut Ui,
    rect: Rect,
    summary: DownloadSummary,
    done_badge: bool,
    on_page: bool,
    actions: &mut Vec<AppAction>,
) {
    let id = id_of("tb-downloads");
    let resp = ui.interact(id, rect);
    let tip = if summary.transferring {
        let mut parts = vec!["Downloads".to_string()];
        if let Some(p) = summary.progress {
            parts.push(format!("{}%", (p * 100.0).round() as u32));
        } else {
            parts.push(format!("{} active", summary.active));
        }
        if summary.total_speed_bps > 0 {
            parts.push(crate::model::downloads::format_speed(summary.total_speed_bps));
        }
        format!("{} (Ctrl+J)", parts.join(" · "))
    } else if summary.paused > 0 {
        format!("Downloads · {} paused (Ctrl+J)", summary.paused)
    } else {
        "Downloads (Ctrl+J)".to_string()
    };
    ui.tooltip(id, rect, tip);
    let (h, p) = ui.hover_press(id, &resp);
    if h > 0.0 {
        ui.g.fill_rect(rect, BTN / 2.0, wash(h, p));
    }

    let c = rect.center();
    if summary.transferring {
        let r = 12.5;
        ui.g.stroke_circle(c, r, theme::border(), 1.8);
        if let Some(frac) = summary.progress {
            let eased = ui.anim(id_of("tb-dl-prog"), frac.clamp(0.0, 1.0), 0.16);
            let sweep = (TAU * eased).max(0.28);
            ui.g.arc(c, r, -FRAC_PI_2, sweep, theme::accent(), 2.0);
        } else {
            let start = (ui.time * 4.2) as f32 % TAU;
            ui.g.arc(c, r, start, PI * 0.85, theme::accent(), 2.0);
            ui.request_animation();
        }
        icons::download(&mut ui.g, c, 12.5, theme::accent());
    } else if summary.paused > 0 {
        ui.g.stroke_circle(c, 12.5, theme::warn().mul_alpha(0.6), 1.8);
        icons::download(&mut ui.g, c, 12.5, theme::warn());
    } else if done_badge {
        ui.g.stroke_circle(c, 12.5, theme::success().mul_alpha(0.75), 1.8);
        icons::download(&mut ui.g, c, 13.0, theme::success());
    } else {
        let col = if on_page {
            theme::accent()
        } else {
            theme::icon().lerp(theme::text(), h)
        };
        icons::download(&mut ui.g, c, 15.0, col);
    }

    if resp.clicked {
        actions.push(AppAction::OpenDownloads);
    }
}
