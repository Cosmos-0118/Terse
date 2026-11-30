//! New Tab page: optionally, site tiles (typing happens in the address bar).

use std::cell::Cell;

use crate::app::actions::AppAction;
use crate::engine::favicon::FaviconCache;
use crate::engine::tor::{TorSession, TorState, TorStep};
use crate::model::downloads::format_bytes;
use crate::model::tab::INCOGNITO_URL;
use crate::platform::gfx::{Align, Color, Rect, pt};
use crate::ui::widgets::{button, wash};
use crate::ui::{Ui, ease_out, icons, id_of, theme};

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

/// Length of the Incognito New Tab entrance: tile, then the pixel mark, then the text.
const INTRO_SECS: f32 = 0.85;
/// Where the pixel mark starts assembling, in seconds into the entrance.
const MARK_DELAY: f32 = 0.12;
/// How long the full bar stays up after Tor connects, before it folds away.
const READY_HOLD: f32 = 1.2;
/// Width of the Tor progress bar (and its caption).
const BAR_W: f32 = 280.0;
const _: () = assert!(MARK_DELAY + icons::INCOGNITO_REVEAL_SECS <= INTRO_SECS);

thread_local! {
    /// Seconds of the entrance played so far (`None` until the page is first shown). Each window
    /// is its own process, so this plays once, when the window opens.
    static INTRO: Cell<Option<f32>> = const { Cell::new(None) };
}

/// Advances the entrance clock by this frame's (clamped) delta, so a slow first frame never
/// skips the animation. Starts finished when Windows animation effects are off.
fn intro_clock(ui: &mut Ui) -> f32 {
    let t = INTRO.with(|c| {
        let t = match c.get() {
            None if crate::platform::animations_enabled() => 0.0,
            None => INTRO_SECS,
            Some(t) => (t + ui.dt).min(INTRO_SECS),
        };
        c.set(Some(t));
        t
    });
    if t < INTRO_SECS {
        ui.request_animation();
    }
    t
}

/// Eased 0..=1 for a segment of the entrance starting at `delay` and lasting `dur`.
fn phase(t: f32, delay: f32, dur: f32) -> f32 {
    ease_out(((t - delay) / dur).clamp(0.0, 1.0))
}

/// Minimal New Tab page shown inside Incognito and Tor windows: emblem, title, the Tor
/// connection checklist while connecting, and a single eye button opening `terse://incognito`.
pub fn render_incognito(
    ui: &mut Ui,
    full: Rect,
    tor: Option<&TorSession>,
    proxy_label: Option<&str>,
    actions: &mut Vec<AppAction>,
) {
    ui.g.fill_rect(full, 0.0, theme::page());
    ui.g.push_clip(full);

    let t = intro_clock(ui);
    let tile_in = phase(t, 0.0, 0.34);
    let title_in = phase(t, 0.30, 0.36);
    let body_in = phase(t, 0.42, 0.40);
    let rise = |a: f32| (1.0 - a) * 8.0;

    let since_ready = tor.and_then(|s| s.ready_at).map(|at| at.elapsed().as_secs_f32());
    let card = tor.is_some_and(|_| since_ready.is_none_or(|s| s < READY_HOLD));
    let cx = full.center().x;
    let cy = (full.t + full.h() * if card { 0.40 } else { 0.44 }).round();
    let cy = ui.smooth(id_of("incog-cy"), cy, 10.0);

    // Emblem: a soft tile the pixel mark assembles on.
    let badge_c = pt(cx, cy - 32.0);
    let side = 80.0 * (0.92 + 0.08 * tile_in);
    let tile = Rect::center_size(badge_c, side, side);
    ui.g.fill_rect(tile, 22.0, theme::accent().mul_alpha(0.12 * tile_in));
    ui.g.stroke_rect(tile, 22.0, theme::accent().mul_alpha(0.26 * tile_in), 1.0);
    icons::incognito_reveal(&mut ui.g, badge_c, 52.0, theme::accent(), t - MARK_DELAY);

    let title = match tor.map(|s| &s.state) {
        Some(TorState::Failed(_)) => "Couldn't connect to Tor",
        Some(TorState::Ready { .. }) => "Incognito with Tor",
        Some(_) => "Connecting to Tor",
        None => "Incognito",
    };
    let ty = cy + 20.0 + rise(title_in);
    ui.g.text_ex(
        Rect::ltrb(full.l + 24.0, ty, full.r - 24.0, ty + 30.0),
        title,
        22.0,
        theme::text().mul_alpha(title_in),
        Align::Center,
        true,
        true,
    );

    let a = body_in;
    let mut y = cy + 62.0 + rise(a);
    match tor {
        Some(s) if card => {
            // Fold the finished bar away at the end of the hold.
            let fade = since_ready.map_or(1.0, |s| 1.0 - phase(s, READY_HOLD - 0.3, 0.3));
            y = tor_progress(ui, full, cx, y + 6.0, s, a * fade, actions) + 14.0;
            if since_ready.is_some() {
                ui.request_animation();
            }
        }
        Some(_) => {
            let a = a * since_ready.map_or(1.0, |s| phase(s, READY_HOLD, 0.3));
            if a < 1.0 {
                ui.request_animation();
            }
            note(ui, full, y, "Routed via the Tor network", theme::accent().mul_alpha(a));
            y += 20.0;
        }
        None => {
            if let Some(proxy) = proxy_label {
                note(ui, full, y, &format!("Proxy \u{00B7} {proxy}"), theme::accent().mul_alpha(a));
                y += 20.0;
            }
        }
    }

    // Eye button -> `terse://incognito`; glides when the content above it changes height.
    let eye_c = pt(cx, ui.smooth(id_of("incog-eye-y"), y + 16.0, 12.0));
    let eye_rect = Rect::center_size(eye_c, 38.0, 38.0);
    let eid = id_of("incog-info-eye");
    let resp = ui.interact(eid, eye_rect);
    let (h, p) = ui.hover_press(eid, &resp);
    ui.g.fill_circle(eye_c, 19.0, theme::card().mul_alpha(a));
    if h > 0.0 {
        ui.g.fill_circle(eye_c, 19.0, wash(h, p).mul_alpha(a));
    }
    ui.g.stroke_circle(
        eye_c,
        19.0,
        theme::card_border().lerp(theme::accent().mul_alpha(0.45), h).mul_alpha(a),
        1.0,
    );
    icons::eye(&mut ui.g, eye_c, 18.0, theme::text_dim().lerp(theme::accent(), h).mul_alpha(a));
    ui.tooltip(eid, eye_rect, "Incognito details");
    if resp.clicked {
        actions.push(AppAction::Open(INCOGNITO_URL.to_string()));
    }

    ui.g.pop_clip();
}

/// One centred line of accent text under the title (proxy in use, routed via Tor).
fn note(ui: &mut Ui, full: Rect, y: f32, text: &str, col: Color) {
    ui.g.text_ex(
        Rect::ltrb(full.l + 24.0, y - 10.0, full.r - 24.0, y + 10.0),
        text,
        12.5,
        col,
        Align::Center,
        false,
        true,
    );
}

/// Tor's startup, kept quiet: one slim bar for the whole startup and a single caption under it
/// (what Tor is doing, how far along). On failure, the reason and a retry button instead.
/// Returns the bottom of what it drew.
fn tor_progress(ui: &mut Ui, full: Rect, cx: f32, top: f32, s: &TorSession, a: f32, actions: &mut Vec<AppAction>) -> f32 {
    if let TorState::Failed(err) = &s.state {
        ui.g.text_ex(
            Rect::ltrb(full.l + 32.0, top - 4.0, full.r - 32.0, top + 14.0),
            err,
            12.5,
            theme::text_dim().mul_alpha(a),
            Align::Center,
            false,
            true,
        );
        let retry = Rect::center_size(pt(cx, top + 44.0), 104.0, 32.0);
        if button(ui, id_of("tor-retry"), retry, "Try again", true) {
            actions.push(AppAction::RetryTor);
        }
        return retry.b;
    }

    let ready = matches!(s.state, TorState::Ready { .. });
    let w = BAR_W.min(full.w() - 48.0);
    let (l, r) = (cx - w / 2.0, cx + w / 2.0);

    // The bar glides between Tor's coarse updates and tints green once connected.
    let bar = Rect::xywh(l, top, w, 3.0);
    ui.g.fill_rect(bar, 1.5, theme::text().mul_alpha(0.08 * a));
    let v = ui.smooth(id_of(("tor-bar", s.started)), if ready { 1.0 } else { s.progress }, 5.0);
    let col = theme::accent().lerp(theme::success(), ui.smooth(id_of(("tor-ok", s.started)), ready as u8 as f32, 8.0));
    ui.g.fill_rect(Rect::xywh(l, bar.t, (w * v).max(3.0), bar.h()), 1.5, col.mul_alpha(a));

    // Caption: status glyph and what Tor is doing on the left, percent on the right.
    let caption = match &s.state {
        TorState::Ready { .. } => "Connected".to_string(),
        TorState::Downloading { received, .. } => format!("Downloading Tor \u{00B7} {}", format_bytes(*received)),
        TorState::Extracting => "Verifying download".into(),
        TorState::Bootstrapping { summary, .. } if s.step == TorStep::Connect => summary.clone(),
        TorState::Bootstrapping { .. } | TorState::Failed(_) => "Starting Tor".into(),
    };
    let (y0, y1) = (bar.b + 10.0, bar.b + 28.0);
    let ic = pt(l + 6.0, (y0 + y1) / 2.0);
    if ready {
        icons::check(&mut ui.g, ic, 10.0, theme::success().mul_alpha(a));
    } else {
        icons::spinner(&mut ui.g, ic, 12.0, theme::text_dim().mul_alpha(a), ui.time);
        ui.request_animation();
    }
    let pct = format!("{}%", (v * 100.0).round() as u32);
    ui.g.text_ex(Rect::ltrb(l + 18.0, y0, r - 44.0, y1), &caption, 12.5, theme::text_dim().mul_alpha(a), Align::Left, false, true);
    ui.g.text_ex(Rect::ltrb(r - 44.0, y0, r, y1), &pct, 12.0, theme::text_faint().mul_alpha(a), Align::Right, false, false);
    y1
}
