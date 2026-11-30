//! New Tab page: optionally, site tiles (typing happens in the address bar).

use std::cell::Cell;
use std::time::{Duration, Instant};

use crate::app::actions::AppAction;
use crate::engine::favicon::FaviconCache;
use crate::engine::tor::{TOR_VERSION, TorSession, TorState, TorStep};
use crate::model::downloads::format_bytes;
use crate::model::tab::INCOGNITO_URL;
use crate::platform::gfx::{Align, Color, Pt, Rect, pt};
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
/// How long the finished Tor checklist stays up after connecting, before it folds away.
const READY_HOLD: f32 = 1.4;
const CARD_W: f32 = 360.0;
const CARD_PAD: f32 = 16.0;
const STEP_H: f32 = 30.0;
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
    let cy = (full.t + full.h() * if card { 0.36 } else { 0.44 }).round();
    let cy = ui.smooth(id_of("incog-cy"), cy, 10.0);

    // Emblem: a soft tile the pixel mark assembles on.
    let badge_c = pt(cx, cy - 32.0);
    let side = 80.0 * (0.92 + 0.08 * tile_in);
    let tile = Rect::center_size(badge_c, side, side);
    ui.g.fill_rect(tile, 22.0, theme::accent().mul_alpha(0.12 * tile_in));
    ui.g.stroke_rect(tile, 22.0, theme::accent().mul_alpha(0.26 * tile_in), 1.0);
    icons::incognito_reveal(&mut ui.g, badge_c, 52.0, theme::accent(), t - MARK_DELAY);

    let title = match tor.map(|s| &s.state) {
        Some(TorState::Failed(_)) => "Tor connection failed",
        Some(TorState::Ready { .. }) => "Tor",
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
            // Fold the finished checklist away at the end of the hold.
            let fade = since_ready.map_or(1.0, |s| 1.0 - phase(s, READY_HOLD - 0.3, 0.3));
            y = tor_card(ui, full, cx, y, s, a * fade, actions) + 12.0;
            if since_ready.is_some() {
                ui.request_animation();
            }
        }
        Some(_) => {
            let a = a * since_ready.map_or(1.0, |s| phase(s, READY_HOLD, 0.3));
            if a < 1.0 {
                ui.request_animation();
            }
            note(ui, full, y, "Routed via Tor", theme::accent().mul_alpha(a));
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

#[derive(Clone, Copy, PartialEq)]
enum StepStatus {
    Done,
    Active,
    Pending,
    Failed,
}

/// Tor's startup as a checklist card (in the spirit of a deployment log): what it is doing, how
/// long it has taken, one smooth bar for the whole startup, a row per phase with a status dot,
/// and Tor's own progress message. Returns the bottom of what it drew.
fn tor_card(ui: &mut Ui, full: Rect, cx: f32, top: f32, s: &TorSession, a: f32, actions: &mut Vec<AppAction>) -> f32 {
    let ready = matches!(s.state, TorState::Ready { .. });
    let failed = matches!(s.state, TorState::Failed(_));
    let status = |step: TorStep| {
        if ready || step < s.step {
            StepStatus::Done
        } else if step > s.step {
            StepStatus::Pending
        } else if failed {
            StepStatus::Failed
        } else {
            StepStatus::Active
        }
    };

    let mut rows: Vec<(String, String, StepStatus)> = Vec::with_capacity(3);
    if s.fetched {
        let meta = match &s.state {
            TorState::Downloading { received, total } => match total {
                Some(t) if *t > 0 => format!("{} / {}", format_bytes(*received), format_bytes(*t)),
                _ => format_bytes(*received),
            },
            _ => String::new(),
        };
        rows.push((format!("Download Tor {TOR_VERSION}"), meta, status(TorStep::Download)));
        let st = status(TorStep::Unpack);
        let meta = if st == StepStatus::Done { "SHA-256 verified" } else { "" };
        rows.push(("Verify and unpack".into(), meta.into(), st));
    } else {
        rows.push(("Tor runtime".into(), "On this device".into(), StepStatus::Done));
    }
    let meta = match &s.state {
        TorState::Bootstrapping { pct, .. } if s.step == TorStep::Connect => format!("{pct}%"),
        _ => String::new(),
    };
    rows.push(("Connect to the Tor network".into(), meta, status(TorStep::Connect)));

    let (headline, detail, detail_col) = match &s.state {
        TorState::Ready { .. } => ("Connected", "Pages in this window now go through Tor".to_string(), theme::text_dim()),
        TorState::Failed(err) => ("Stopped", err.clone(), theme::danger()),
        TorState::Downloading { .. } => ("Downloading", "One-time download, kept on this device".into(), theme::text_dim()),
        TorState::Extracting => ("Verifying", "Checking the pinned SHA-256 digest".into(), theme::text_dim()),
        TorState::Bootstrapping { summary, .. } => {
            let head = if s.step == TorStep::Download { "Starting" } else { "Connecting" };
            (head, summary.clone(), theme::text_dim())
        }
    };
    let accent = if ready {
        theme::success()
    } else if failed {
        theme::danger()
    } else {
        theme::accent()
    };

    // Panel.
    let w = CARD_W.min(full.w() - 48.0);
    let x = cx - w / 2.0;
    let h = CARD_PAD + 20.0 + 12.0 + 4.0 + 10.0 + rows.len() as f32 * STEP_H + 6.0 + 18.0 + CARD_PAD;
    let card = Rect::xywh(x, top, w, h);
    ui.g.fill_rect(card, 12.0, theme::card().mul_alpha(a));
    ui.g.stroke_rect(card, 12.0, theme::card_border().mul_alpha(a), 1.0);
    let (l, r) = (card.l + CARD_PAD, card.r - CARD_PAD);
    let mut y = card.t + CARD_PAD;

    // Headline with a live status dot, elapsed time on the right.
    let dot_c = pt(l + 4.0, y + 10.0);
    if ready || failed {
        ui.g.fill_circle(dot_c, 4.0, accent.mul_alpha(a));
    } else {
        pulse(ui, dot_c, accent, a);
    }
    ui.g.text_ex(Rect::ltrb(l + 16.0, y, r - 60.0, y + 20.0), headline, 13.5, theme::text().mul_alpha(a), Align::Left, true, true);
    let elapsed = s.ready_at.unwrap_or_else(Instant::now).saturating_duration_since(s.started).as_secs();
    if !failed {
        let clock = format!("{}:{:02}", elapsed / 60, elapsed % 60);
        ui.g.text_ex(Rect::ltrb(r - 60.0, y, r, y + 20.0), &clock, 12.5, theme::text_dim().mul_alpha(a), Align::Right, false, false);
    }
    y += 20.0 + 12.0;

    // One bar for the whole startup, gliding between Tor's coarse progress updates.
    let bar = Rect::xywh(l, y, r - l, 4.0);
    ui.g.fill_rect(bar, 2.0, theme::text().mul_alpha(0.08 * a));
    let v = ui.smooth(id_of(("tor-bar", s.started)), s.progress, 5.0);
    let fill = Rect::xywh(bar.l, bar.t, (bar.w() * v).max(4.0), bar.h());
    ui.g.fill_rect(fill, 2.0, accent.mul_alpha(a));
    if !ready && !failed && fill.w() > 24.0 {
        // A soft highlight sweeping along the filled part says "still working" between updates.
        let band = 56.0;
        let k = (ui.time % 1.8 / 1.8) as f32;
        let bx = fill.l - band + (fill.w() + band) * k;
        ui.g.push_clip(fill);
        ui.g.fill_rect_gradient_h(
            Rect::xywh(bx, fill.t, band, fill.h()),
            &[(0.0, Color::WHITE.mul_alpha(0.0)), (0.5, Color::WHITE.mul_alpha(0.45 * a)), (1.0, Color::WHITE.mul_alpha(0.0))],
        );
        ui.g.pop_clip();
    }
    y += 4.0 + 10.0;

    // Checklist.
    for (label, meta, st) in &rows {
        let c = pt(l + 4.0, y + STEP_H / 2.0);
        match st {
            StepStatus::Done => {
                ui.g.fill_circle(c, 7.0, theme::success().mul_alpha(0.16 * a));
                icons::check(&mut ui.g, c, 9.0, theme::success().mul_alpha(a));
            }
            StepStatus::Active => pulse(ui, c, theme::accent(), a),
            StepStatus::Pending => ui.g.stroke_circle(c, 3.5, theme::text_faint().mul_alpha(a), 1.2),
            StepStatus::Failed => {
                ui.g.fill_circle(c, 7.0, theme::danger().mul_alpha(0.16 * a));
                icons::close(&mut ui.g, c, 6.0, theme::danger().mul_alpha(a));
            }
        }
        let text_col = if *st == StepStatus::Pending { theme::text_faint() } else { theme::text() };
        let meta_w = if meta.is_empty() { 0.0 } else { ui.g.measure(meta, 12.0, false) + 12.0 };
        let row = (y, y + STEP_H);
        ui.g.text_ex(Rect::ltrb(l + 16.0, row.0, r - meta_w, row.1), label, 13.0, text_col.mul_alpha(a), Align::Left, false, true);
        if !meta.is_empty() {
            ui.g.text_ex(Rect::ltrb(r - meta_w, row.0, r, row.1), meta, 12.0, theme::text_dim().mul_alpha(a), Align::Right, false, false);
        }
        y += STEP_H;
    }

    // Tor's own words for what it is doing, or why it stopped.
    y += 6.0;
    ui.g.text_ex(Rect::ltrb(l, y, r, y + 18.0), &detail, 12.0, detail_col.mul_alpha(a), Align::Left, false, true);

    if !ready && !failed {
        // The pulse and the clock only need a modest frame rate.
        ui.request_frame_after(Duration::from_millis(33));
    }

    let mut bottom = card.b;
    if failed {
        let retry = Rect::center_size(pt(cx, bottom + 30.0), 108.0, 32.0);
        if button(ui, id_of("tor-retry"), retry, "Retry Tor", true) {
            actions.push(AppAction::RetryTor);
        }
        bottom = retry.b;
    }
    bottom
}

/// Status dot for work in progress: a solid dot with a ring breathing out of it.
fn pulse(ui: &mut Ui, c: Pt, col: Color, a: f32) {
    let k = (ui.time % 1.4 / 1.4) as f32;
    ui.g.fill_circle(c, 3.5 + 5.0 * ease_out(k), col.mul_alpha(0.4 * (1.0 - k) * a));
    ui.g.fill_circle(c, 3.5, col.mul_alpha(a));
}
