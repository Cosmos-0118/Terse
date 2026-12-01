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
/// Crisp downward arrow + tray for downloads.
pub fn download(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let r = s * 0.44;
    let tip_y = c.y + r * 0.34;
    let head = r * 0.52;
    g.line(pt(c.x, c.y - r * 0.88), pt(c.x, tip_y), col, W);
    g.polyline(
        &[
            pt(c.x - head, tip_y - head),
            pt(c.x, tip_y),
            pt(c.x + head, tip_y - head),
        ],
        col,
        W,
    );
    let tray_y = c.y + r * 0.88;
    g.polyline(
        &[
            pt(c.x - r * 0.82, tray_y - r * 0.34),
            pt(c.x - r * 0.82, tray_y),
            pt(c.x + r * 0.82, tray_y),
            pt(c.x + r * 0.82, tray_y - r * 0.34),
        ],
        col,
        W,
    );
}

/// Folder outline (Show in folder / download location).
pub fn folder(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let w = s * 0.92;
    let h = s * 0.72;
    let l = c.x - w * 0.5;
    let r = c.x + w * 0.5;
    let t = c.y - h * 0.5;
    let b = c.y + h * 0.5;
    let tab_r = l + w * 0.40;
    let body_t = t + h * 0.24;
    g.polygon_stroke(
        &[
            pt(l, t),
            pt(tab_r - h * 0.14, t),
            pt(tab_r, body_t),
            pt(r, body_t),
            pt(r, b),
            pt(l, b),
        ],
        col,
        1.45,
    );
}

/// Two vertical bars (Pause).
pub fn pause(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let h = s * 0.68;
    let bw = (s * 0.20).max(2.0);
    let off = s * 0.21;
    g.fill_rect(Rect::center_size(pt(c.x - off, c.y), bw, h), 1.0, col);
    g.fill_rect(Rect::center_size(pt(c.x + off, c.y), bw, h), 1.0, col);
}

/// Right-pointing triangle (Resume).
pub fn play(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let r = s * 0.38;
    g.polygon_fill(
        &[
            pt(c.x - r * 0.62, c.y - r * 0.92),
            pt(c.x + r * 0.95, c.y),
            pt(c.x - r * 0.62, c.y + r * 0.92),
        ],
        col,
    );
}

/// Overlapping sheets (Copy URL).
pub fn copy(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let w = s * 0.58;
    let h = s * 0.68;
    let d = s * 0.16;
    let front = Rect::center_size(pt(c.x + d * 0.65, c.y + d * 0.65), w, h);
    g.stroke_rect(front, 1.8, col, 1.4);
    let bl = front.l - d * 1.4;
    let bt = front.t - d * 1.4;
    g.polyline(
        &[
            pt(front.l, bt + h * 0.72),
            pt(bl, bt + h * 0.72),
            pt(bl, bt),
            pt(bl + w * 0.72, bt),
            pt(bl + w * 0.72, front.t),
        ],
        col,
        1.4,
    );
}

/// Crisp checkmark (Completed / Copied).
pub fn check(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let r = s * 0.42;
    g.polyline(
        &[
            pt(c.x - r * 0.9, c.y + r * 0.05),
            pt(c.x - r * 0.2, c.y + r * 0.72),
            pt(c.x + r * 0.95, c.y - r * 0.68),
        ],
        col,
        W,
    );
}

/// Five-point star (bookmark button / bookmarks page).
pub fn star(g: &mut Gfx, c: Pt, s: f32, col: Color, filled: bool) {
    let outer = s * 0.48;
    let inner = outer * 0.43;
    let mut pts = Vec::with_capacity(10);
    for i in 0..10 {
        let a = -PI / 2.0 + i as f32 * PI / 5.0;
        let r = if i % 2 == 0 { outer } else { inner };
        pts.push(pt(c.x + a.cos() * r, c.y + a.sin() * r));
    }
    if filled {
        g.polygon_fill(&pts, col);
    } else {
        g.polygon_stroke(&pts, col, 1.35);
    }
}

/// Double right chevron (overflow menu on the bookmarks bar).
pub fn chevrons_right(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let h = s * 0.34;
    let d = s * 0.22;
    for ox in [-d, d] {
        g.polyline(
            &[
                pt(c.x + ox - h * 0.5, c.y - h),
                pt(c.x + ox + h * 0.5, c.y),
                pt(c.x + ox - h * 0.5, c.y + h),
            ],
            col,
            1.4,
        );
    }
}

/// Speaker with sound waves (tab playing audio).
pub fn volume_on(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let u = s / 16.0;
    let p = |x: f32, y: f32| pt(c.x + x * u, c.y + y * u);
    g.polygon_fill(
        &[
            p(-6.5, -2.2),
            p(-3.4, -2.2),
            p(0.2, -5.2),
            p(0.2, 5.2),
            p(-3.4, 2.2),
            p(-6.5, 2.2),
        ],
        col,
    );
    let wave_c = p(0.8, 0.0);
    g.polyline(&arc(wave_c, 2.6 * u, -0.75, 0.75, 10), col, 1.35);
    g.polyline(&arc(wave_c, 5.2 * u, -0.82, 0.82, 12), col, 1.35);
}

/// Speaker with a slash (tab muted).
pub fn volume_muted(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let u = s / 16.0;
    let p = |x: f32, y: f32| pt(c.x + x * u, c.y + y * u);
    g.polygon_fill(
        &[
            p(-6.5, -2.2),
            p(-3.4, -2.2),
            p(0.2, -5.2),
            p(0.2, 5.2),
            p(-3.4, 2.2),
            p(-6.5, 2.2),
        ],
        col,
    );
    g.line(p(2.4, -2.4), p(6.6, 2.4), col, 1.45);
    g.line(p(6.6, -2.4), p(2.4, 2.4), col, 1.45);
}

/// File icon tailored to a download category.
pub fn file_category(g: &mut Gfx, c: Pt, s: f32, col: Color, cat: crate::model::downloads::FileCategory) {
    use crate::model::downloads::FileCategory;
    match cat {
        FileCategory::Document => {
            let r = Rect::center_size(c, s * 0.70, s * 0.88);
            g.stroke_rect(r, 2.0, col, 1.45);
            let pad = r.w() * 0.22;
            for frac in [0.33, 0.54, 0.74] {
                let y = r.t + r.h() * frac;
                let end = if frac > 0.7 { r.r - pad * 1.8 } else { r.r - pad };
                g.line(pt(r.l + pad, y), pt(end, y), col, 1.3);
            }
        }
        FileCategory::Image => {
            let r = Rect::center_size(c, s * 0.88, s * 0.74);
            g.stroke_rect(r, 2.2, col, 1.45);
            g.fill_circle(pt(r.l + r.w() * 0.30, r.t + r.h() * 0.34), s * 0.075, col);
            g.polyline(
                &[
                    pt(r.l + r.w() * 0.14, r.b - r.h() * 0.18),
                    pt(r.l + r.w() * 0.44, r.t + r.h() * 0.48),
                    pt(r.l + r.w() * 0.62, r.b - r.h() * 0.32),
                    pt(r.l + r.w() * 0.75, r.t + r.h() * 0.54),
                    pt(r.r - r.w() * 0.12, r.b - r.h() * 0.18),
                ],
                col,
                1.35,
            );
        }
        FileCategory::Media => {
            g.stroke_circle(c, s * 0.44, col, 1.45);
            play(g, pt(c.x + s * 0.03, c.y), s * 0.56, col);
        }
        FileCategory::Archive => {
            let r = Rect::center_size(c, s * 0.84, s * 0.78);
            g.stroke_rect(r, 2.2, col, 1.45);
            let band_y = r.t + r.h() * 0.32;
            g.line(pt(r.l, band_y), pt(r.r, band_y), col, 1.35);
            let latch = Rect::center_size(pt(c.x, r.t + r.h() * 0.58), s * 0.24, s * 0.14);
            g.stroke_rect(latch, 1.0, col, 1.3);
        }
        FileCategory::App => {
            let r = Rect::center_size(c, s * 0.84, s * 0.84);
            g.stroke_rect(r, 2.4, col, 1.45);
            let top = r.t + r.h() * 0.28;
            g.line(pt(r.l, top), pt(r.r, top), col, 1.3);
            g.polyline(
                &[
                    pt(r.l + r.w() * 0.28, r.t + r.h() * 0.52),
                    pt(r.l + r.w() * 0.44, r.t + r.h() * 0.64),
                    pt(r.l + r.w() * 0.28, r.t + r.h() * 0.76),
                ],
                col,
                1.35,
            );
            g.line(
                pt(r.l + r.w() * 0.54, r.t + r.h() * 0.74),
                pt(r.r - r.w() * 0.22, r.t + r.h() * 0.74),
                col,
                1.35,
            );
        }
        FileCategory::Other => {
            let r = Rect::center_size(c, s * 0.70, s * 0.88);
            let fold = r.w() * 0.34;
            g.polygon_stroke(
                &[
                    pt(r.l, r.t),
                    pt(r.r - fold, r.t),
                    pt(r.r, r.t + fold),
                    pt(r.r, r.b),
                    pt(r.l, r.b),
                ],
                col,
                1.45,
            );
            g.polyline(
                &[
                    pt(r.r - fold, r.t),
                    pt(r.r - fold, r.t + fold),
                    pt(r.r, r.t + fold),
                ],
                col,
                1.3,
            );
        }
    }
}

/// Incognito mark as pixel art: a hat over a pair of glasses.
const INCOGNITO_PX: [&str; 9] = [
    "....#####....",
    "...#######...",
    "...#######...",
    "...#######...",
    "#############",
    ".............",
    ".####...####.",
    ".#..#####..#.",
    ".####...####.",
];
const INCOGNITO_COLS: usize = 13;
/// Delay between successive diagonals of the reveal, and how long each pixel takes to land.
const REVEAL_STAGGER: f32 = 0.022;
const REVEAL_POP: f32 = 0.24;
/// Seconds [`incognito_reveal`] takes from first pixel to last.
pub const INCOGNITO_REVEAL_SECS: f32 =
    (INCOGNITO_COLS + INCOGNITO_PX.len() - 2) as f32 * REVEAL_STAGGER + REVEAL_POP;

/// Cell size and top-left corner of the incognito grid for size `s`, snapped to whole device
/// pixels so every cell stays sharp at any display scale.
fn incognito_grid(g: &Gfx, c: Pt, s: f32) -> (f32, Pt) {
    let scale = g.scale.max(0.5);
    let cell = (s * scale / INCOGNITO_COLS as f32).round().max(1.0) / scale;
    let snap = |v: f32| (v * scale).round() / scale;
    let w = cell * INCOGNITO_COLS as f32;
    let h = cell * INCOGNITO_PX.len() as f32;
    (cell, pt(snap(c.x - w / 2.0), snap(c.y - h / 2.0)))
}

/// Pixel incognito mark (hat and glasses), `s` wide. Each run of pixels is one rectangle.
pub fn incognito(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let (cell, o) = incognito_grid(g, c, s);
    for (row, line) in INCOGNITO_PX.iter().enumerate() {
        let bytes = line.as_bytes();
        let y = o.y + row as f32 * cell;
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] != b'#' {
                i += 1;
                continue;
            }
            let start = i;
            while i < bytes.len() && bytes[i] == b'#' {
                i += 1;
            }
            g.fill_rect(Rect::ltrb(o.x + start as f32 * cell, y, o.x + i as f32 * cell, y + cell), 0.0, col);
        }
    }
}

/// The incognito mark assembling itself: pixels pop in along a top-left to bottom-right sweep,
/// each overshooting slightly before settling. `t` is seconds since the reveal began; once it
/// passes [`INCOGNITO_REVEAL_SECS`] this draws exactly what [`incognito`] does.
pub fn incognito_reveal(g: &mut Gfx, c: Pt, s: f32, col: Color, t: f32) {
    if t >= INCOGNITO_REVEAL_SECS {
        return incognito(g, c, s, col);
    }
    let (cell, o) = incognito_grid(g, c, s);
    for (row, line) in INCOGNITO_PX.iter().enumerate() {
        for (x, b) in line.bytes().enumerate() {
            if b != b'#' {
                continue;
            }
            let k = ((t - (row + x) as f32 * REVEAL_STAGGER) / REVEAL_POP).clamp(0.0, 1.0);
            if k <= 0.0 {
                continue;
            }
            // Ease-out-back: grows a touch past full size, then settles.
            let (c1, c3) = (1.4_f32, 2.4_f32);
            let size = (1.0 + c3 * (k - 1.0).powi(3) + c1 * (k - 1.0).powi(2)) * cell;
            let center = pt(o.x + (x as f32 + 0.5) * cell, o.y + (row as f32 + 0.5) * cell);
            let alpha = (k * 2.0).min(1.0);
            g.fill_rect(Rect::center_size(center, size, size), 0.0, col.mul_alpha(alpha));
        }
    }
}

/// Eye glyph (used to open Incognito details).
pub fn eye(g: &mut Gfx, c: Pt, s: f32, col: Color) {
    let w = (s * 0.095).clamp(1.4, 2.0);
    let p = |x: f32, y: f32| pt(c.x + x * s, c.y + y * s);
    let left = p(-0.46, 0.0);
    let right = p(0.46, 0.0);
    let mut upper = vec![left];
    upper.extend(quad(left, p(0.0, -0.46), right, 16));
    g.polyline(&upper, col, w);
    let mut lower = vec![left];
    lower.extend(quad(left, p(0.0, 0.46), right, 16));
    g.polyline(&lower, col, w);
    g.stroke_circle(c, s * 0.16, col, w);
    g.fill_circle(c, s * 0.055, col);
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

static INCOGNITO_ICON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes [`app_icon`] draw the Incognito logo (this process is an Incognito/Tor window).
pub fn set_incognito_icon(on: bool) {
    INCOGNITO_ICON.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Draws the Terse application icon, picking a crisp pre-filtered size for the destination.
pub fn app_icon(g: &mut Gfx, dest: Rect) {
    if INCOGNITO_ICON.load(std::sync::atomic::Ordering::Relaxed) {
        return incognito_app_icon(g, dest);
    }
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

/// The Incognito logo, one pre-rendered image per pixel size. Sizes up to 48 px are a flat
/// redraw of the logo that stays legible on dark chrome; 128 px is the full artwork. The size is
/// chosen from the destination in *device* pixels so small icons are drawn 1:1, never rescaled.
fn incognito_app_icon(g: &mut Gfx, dest: Rect) {
    const SIZES: [(u32, &str, &[u8]); 6] = [
        (16, "terse://incognito-16", include_bytes!("../../assets/icons/icon-incognito-16.png")),
        (20, "terse://incognito-20", include_bytes!("../../assets/icons/icon-incognito-20.png")),
        (24, "terse://incognito-24", include_bytes!("../../assets/icons/icon-incognito-24.png")),
        (32, "terse://incognito-32", include_bytes!("../../assets/icons/icon-incognito-32.png")),
        (48, "terse://incognito-48", include_bytes!("../../assets/icons/icon-incognito-48.png")),
        (128, "terse://incognito-128", include_bytes!("../../assets/icons/icon-incognito-128.png")),
    ];
    static CACHE: [OnceLock<Option<DecodedIcon>>; SIZES.len()] = [const { OnceLock::new() }; SIZES.len()];

    let px = (dest.w() * g.scale).round().max(1.0) as u32;
    let i = SIZES.iter().position(|(n, ..)| *n >= px).unwrap_or(SIZES.len() - 1);
    let (_, key, bytes) = SIZES[i];
    if let Some(icon) = CACHE[i].get_or_init(|| decode_png(bytes)) {
        g.image(key, icon.w, icon.h, &icon.rgba, dest);
    }
}
