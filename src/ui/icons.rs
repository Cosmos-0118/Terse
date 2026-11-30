//! Crisp vector icons drawn straight onto the canvas (no icon font needed).

use std::f32::consts::{PI, TAU};
use std::sync::OnceLock;

use crate::platform::gfx::{Color, Gfx, Pt, Rect, pt};

const W: f32 = 1.6;
/// Window caption glyphs (Windows 11 style: thin strokes).
const CAPTION_W: f32 = 1.0;

fn arc(c: Pt, r: f32, a0: f32, a1: f32, steps: usize) -> Vec<Pt> {
    (0..=steps)
        .map(|i| {
            let a = a0 + (a1 - a0) * i as f32 / steps as f32;
            pt(c.x + a.cos() * r, c.y + a.sin() * r)
        })
        .collect()
}

pub fn arrow_left(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let h = s * 0.5;
    g.line(pt(c.x - h, c.y), pt(c.x + h, c.y), col, W);
    g.polyline(
        &[
            pt(c.x - h + s * 0.42, c.y - s * 0.42),
            pt(c.x - h, c.y),
            pt(c.x - h + s * 0.42, c.y + s * 0.42),
        ],
        col,
        W,
    );
}

pub fn arrow_right(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let h = s * 0.5;
    g.line(pt(c.x - h, c.y), pt(c.x + h, c.y), col, W);
    g.polyline(
        &[
            pt(c.x + h - s * 0.42, c.y - s * 0.42),
            pt(c.x + h, c.y),
            pt(c.x + h - s * 0.42, c.y + s * 0.42),
        ],
        col,
        W,
    );
}

pub fn reload(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let r = s * 0.4;
    // Clockwise ring with the gap at the top-right; the arrowhead points into the gap.
    let tail_a = -PI * 0.12;
    let head_a = tail_a + PI * 1.6;
    g.polyline(&arc(c, r, tail_a, head_a, 32), col, W);

    let at = pt(c.x + head_a.cos() * r, c.y + head_a.sin() * r);
    let tangent = pt(-head_a.sin(), head_a.cos());
    let normal = pt(head_a.cos(), head_a.sin());
    let hs = s * 0.36;
    let p = |t: f32, n: f32| pt(at.x + tangent.x * hs * t + normal.x * hs * n, at.y + tangent.y * hs * t + normal.y * hs * n);
    g.polygon_fill(&[p(0.65, 0.0), p(-0.35, 0.55), p(-0.35, -0.55)], col);
}

pub fn close(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let h = s * 0.5;
    g.line(pt(c.x - h, c.y - h), pt(c.x + h, c.y + h), col, W);
    g.line(pt(c.x + h, c.y - h), pt(c.x - h, c.y + h), col, W);
}

pub fn plus(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let h = s * 0.5;
    g.line(pt(c.x - h, c.y), pt(c.x + h, c.y), col, W);
    g.line(pt(c.x, c.y - h), pt(c.x, c.y + h), col, W);
}

pub fn minimize(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let h = s * 0.5;
    g.line(pt(c.x - h, c.y), pt(c.x + h, c.y), col, CAPTION_W);
}

pub fn maximize(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    g.stroke_rect(Rect::center_size(c, s, s), 1.5, col, CAPTION_W);
}

pub fn restore(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let f = s * 0.78;
    let off = s - f;
    // Front window (bottom-left).
    let front = Rect::xywh(c.x - s * 0.5, c.y - s * 0.5 + off, f, f);
    g.stroke_rect(front, 1.5, col, CAPTION_W);
    // Back window peeking out top-right.
    let (l, t, r, b) = (front.l + off, c.y - s * 0.5, c.x + s * 0.5, front.b - off);
    g.polyline(
        &[pt(l, front.t), pt(l, t), pt(r, t), pt(r, b), pt(front.r, b)],
        col,
        CAPTION_W,
    );
}

pub fn caption_close(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let h = s * 0.5;
    g.line(pt(c.x - h, c.y - h), pt(c.x + h, c.y + h), col, CAPTION_W);
    g.line(pt(c.x + h, c.y - h), pt(c.x - h, c.y + h), col, CAPTION_W);
}

pub fn lock(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let body = Rect::center_size(pt(c.x, c.y + s * 0.18), s * 0.72, s * 0.52);
    g.fill_rect(body, 2.0, col);
    let r = s * 0.22;
    let top = pt(c.x, body.t);
    let mut shackle = vec![pt(top.x - r, top.y)];
    shackle.extend(arc(pt(top.x, top.y - s * 0.1), r, PI, TAU, 16));
    shackle.push(pt(top.x + r, top.y));
    g.polyline(&shackle, col, 1.5);
}

pub fn info(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    g.stroke_circle(c, s * 0.46, col, 1.4);
    g.line(pt(c.x, c.y - s * 0.02), pt(c.x, c.y + s * 0.24), col, 1.6);
    g.fill_circle(pt(c.x, c.y - s * 0.22), 1.1, col);
}

pub fn search(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let r = s * 0.32;
    let o = pt(c.x - s * 0.08, c.y - s * 0.08);
    g.stroke_circle(o, r, col, W);
    let d = std::f32::consts::FRAC_1_SQRT_2;
    g.line(
        pt(o.x + d * r, o.y + d * r),
        pt(o.x + d * (r + s * 0.32), o.y + d * (r + s * 0.32)),
        col,
        1.9,
    );
}

pub fn clock(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    g.stroke_circle(c, s * 0.44, col, 1.5);
    g.polyline(&[pt(c.x, c.y - s * 0.22), c, pt(c.x + s * 0.17, c.y + s * 0.1)], col, 1.5);
}

/// Quadratic Bezier from `a` to `c` (control `b`), excluding the start point.
fn quad(a: Pt, b: Pt, c: Pt, n: usize) -> impl Iterator<Item = Pt> {
    (1..=n).map(move |i| {
        let t = i as f32 / n as f32;
        let u = 1.0 - t;
        pt(
            u * u * a.x + 2.0 * u * t * b.x + t * t * c.x,
            u * u * a.y + 2.0 * u * t * b.y + t * t * c.y,
        )
    })
}

pub fn shield(g: &mut Gfx, c: Pt, s: f32, col: Color, filled: bool) {
    // Smooth crest: domed top, straight flanks, rounded point.
    let p = |x: f32, y: f32| pt(c.x + x * s, c.y + y * s);
    let mut pts = vec![p(0.0, -0.47)];
    pts.extend(quad(p(0.0, -0.47), p(0.2, -0.34), p(0.4, -0.34), 10));
    pts.push(p(0.4, 0.0));
    pts.extend(quad(p(0.4, 0.0), p(0.4, 0.3), p(0.0, 0.5), 14));
    pts.extend(quad(p(0.0, 0.5), p(-0.4, 0.3), p(-0.4, 0.0), 14));
    pts.push(p(-0.4, -0.34));
    pts.extend(quad(p(-0.4, -0.34), p(-0.2, -0.34), p(0.0, -0.47), 10));
    pts.pop();
    if filled {
        g.polygon_fill(&pts, col);
    } else {
        g.polygon_stroke(&pts, col, 1.5);
    }
}

/// Eight softly rounded teeth around a hub, traced as one smooth outline (no faceting).
pub fn gear(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    const TEETH: f32 = 8.0;
    const N: usize = 160;
    let (r_in, r_out) = (s * 0.35, s * 0.47);
    let pts: Vec<Pt> = (0..N)
        .map(|i| {
            let a = TAU * i as f32 / N as f32;
            let t = 0.5 + 0.5 * (2.4 * (TEETH * a).cos()).tanh();
            let r = r_in + (r_out - r_in) * t;
            pt(c.x + a.cos() * r, c.y + a.sin() * r)
        })
        .collect();
    g.polygon_stroke(&pts, col, 1.5);
    g.stroke_circle(c, s * 0.16, col, 1.5);
}

/// Heartbeat trace (diagnostics).
pub fn activity(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let u = s / 24.0;
    let p = |x: f32, y: f32| pt(c.x + x * u, c.y + y * u);
    let pts = [p(-10.5, 0.5), p(-6.0, 0.5), p(-3.2, -8.5), p(1.2, 9.0), p(3.8, 0.5), p(10.5, 0.5)];
    g.polyline(&pts, col, 1.6);
}

pub fn power(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let r = s * 0.38;
    let top = -PI / 2.0;
    g.polyline(&arc(c, r, top + 0.75, top + TAU - 0.75, 24), col, W);
    g.line(pt(c.x, c.y - s * 0.5), pt(c.x, c.y - s * 0.06), col, W);
}

/// Outline with colour dots (Appearance).
pub fn palette(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    g.stroke_circle(c, s * 0.46, col, 1.4);
    for (dx, dy) in [(-0.2, -0.14), (0.04, -0.24), (0.22, -0.04), (-0.12, 0.18)] {
        g.fill_circle(pt(c.x + dx * s, c.y + dy * s), 1.5, col);
    }
}

/// Pencil (Customize / edit).
pub fn pencil(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let u = s / 24.0;
    let p = |x: f32, y: f32| pt(c.x + x * u, c.y + y * u);
    let outline = [p(-9.0, 9.0), p(-7.8, 3.2), p(1.4, -6.0), p(6.0, -1.4), p(-3.2, 7.8), p(-9.0, 9.0)];
    g.polyline(&outline, col, W);
    g.line(p(-7.8, 3.2), p(-3.2, 7.8), col, W);
}

/// Four tiles (New Tab page shortcuts).
pub fn grid(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let k = s * 0.36;
    let off = k / 2.0 + s * 0.05;
    for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let tile = Rect::center_size(pt(c.x + dx * off, c.y + dy * off), k, k);
        g.stroke_rect(tile, 2.0, col, 1.4);
    }
}

pub fn keyboard(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let body = Rect::center_size(c, s * 0.96, s * 0.64);
    g.stroke_rect(body, 2.5, col, 1.4);
    let k = s * 0.09;
    for row in 0..2 {
        for i in 0..4 {
            let x = body.l + body.w() * (0.2 + 0.2 * i as f32);
            let y = body.t + body.h() * (0.3 + 0.2 * row as f32);
            g.fill_rect(Rect::center_size(pt(x, y), k, k), 0.5, col);
        }
    }
    let y = body.t + body.h() * 0.74;
    g.line(pt(body.l + body.w() * 0.3, y), pt(body.r - body.w() * 0.3, y), col, 1.4);
}

/// Indeterminate spinner for loading tabs.
pub fn spinner(g: &mut Gfx, c: Pt, s: f32, col: Color, time: f64) {
    let r = s * 0.42;
    let phase = (time * 1.15) as f32;
    let breathe = (phase * TAU).sin() * 0.5 + 0.5;
    let start = (time * 4.8) as f32 % TAU;
    let sweep = PI * (0.45 + breathe * 1.05);
    g.arc(c, r, start, sweep, col, 1.9);
}

/// Letter avatar used when a site has no favicon.
pub fn letter_badge(g: &mut Gfx, c: Pt, s: f32, label: &str) {
    let letter = label
        .chars()
        .find(|ch| ch.is_alphanumeric())
        .map(|ch| ch.to_uppercase().to_string())
        .unwrap_or_else(|| "•".to_string());
    let hue = label
        .bytes()
        .fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32))
        % 360;
    g.fill_circle(c, s * 0.5, Color::hsv(hue as f32, 0.45, 0.55));
    g.text_center(Rect::center_size(c, s * 2.0, s * 1.2), &letter, s * 0.58, Color::WHITE);
}


struct DecodedIcon {
    w: u32,
    h: u32,
    rgba: Vec<u8>,
}

fn decode_png(bytes: &[u8]) -> Option<DecodedIcon> {
    let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .ok()?
        .into_rgba8();
    Some(DecodedIcon {
        w: img.width(),
        h: img.height(),
        rgba: img.into_raw(),
    })
}

/// Draws the Terse application icon, picking a crisp pre-filtered size for the destination.
pub fn app_icon(g: &mut Gfx, dest: Rect) {
    static SMALL: OnceLock<Option<DecodedIcon>> = OnceLock::new();
    static LARGE: OnceLock<Option<DecodedIcon>> = OnceLock::new();

    let (key, slot, bytes): (&str, &OnceLock<Option<DecodedIcon>>, &[u8]) = if dest.w() <= 24.0 {
        (
            "terse://app-icon-32",
            &SMALL,
            include_bytes!("../../assets/icons/icon-32.png"),
        )
    } else {
        (
            "terse://app-icon-128",
            &LARGE,
            include_bytes!("../../assets/icons/icon-128.png"),
        )
    };

    if let Some(icon) = slot.get_or_init(|| decode_png(bytes)) {
        g.image(key, icon.w, icon.h, &icon.rgba, dest);
    }
}
