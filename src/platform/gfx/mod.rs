//! Thin Direct2D / DirectWrite canvas. All coordinates are device-independent pixels (DIPs);
//! the render target's DPI is set to the window's so 1 unit == 1 CSS-style pixel.
//!
//! Uses hardware-accelerated Direct2D by default (with automatic software fallback) and
//! non-blocking retained presentation (`IMMEDIATELY | RETAINED_CONTENTS`): DWM handles
//! composited vsync without stalling the UI thread's WebView2 COM callbacks.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::f32::consts::{PI, TAU};
use std::hash::{Hash, Hasher};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F,
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED,
    D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE,
    D2D1_ARC_SIZE_SMALL, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES,
    D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINE_JOIN_ROUND,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_PRESENT_OPTIONS_IMMEDIATELY,
    D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1CreateFactory, ID2D1Bitmap,
    ID2D1Factory, ID2D1HwndRenderTarget, ID2D1PathGeometry, ID2D1SolidColorBrush,
    ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory,
    IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows_core::w;
use windows_numerics::Vector2;

const MAX_CACHED_PATHS: usize = 256;
const MAX_MEASURED: usize = 512;
const MAX_LAYOUTS: usize = 256;
mod types;
pub use types::*;

fn d2d_color(c: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
    }
}

fn d2d_rect(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.l,
        top: r.t,
        right: r.r,
        bottom: r.b,
    }
}

fn d2d_pt(p: Pt) -> Vector2 {
    Vector2 { X: p.x, Y: p.y }
}

// -------------------------------------------------------------------- canvas

const D2DERR_RECREATE_TARGET: i32 = 0x8899000Cu32 as i32;

pub struct Gfx {
    hwnd: HWND,
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
    stroke: ID2D1StrokeStyle,
    rt: Option<ID2D1HwndRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    fonts: HashMap<(u32, u8), IDWriteTextFormat>,
    bitmaps: HashMap<String, ID2D1Bitmap>,
    /// Static shapes (icons) keyed by their points, so they aren't rebuilt as COM geometry
    /// on every frame.
    paths: HashMap<u64, ID2D1PathGeometry>,
    /// Text widths keyed by (text, size, bold).
    measured: HashMap<(String, u32, bool), f32>,
    /// Pre-shaped DirectWrite text layouts keyed by (text, size, flags, w_half_dip, h_half_dip).
    layouts: HashMap<(String, u32, u8, i32, i32), IDWriteTextLayout>,
    /// The render target was (re)created or resized, so its pixels are undefined and the
    /// next frame must repaint everything.
    fresh: bool,
    /// DPI scale (1.0 at 96 dpi).
    pub scale: f32,
    /// Client size in DIPs.
    pub size: (f32, f32),
}

impl Gfx {
    pub fn new(hwnd: HWND, dpi: u32) -> windows_core::Result<Self> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let stroke = d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    dashStyle: D2D1_DASH_STYLE_SOLID,
                    dashOffset: 0.0,
                },
                None,
            )?;
            let mut g = Self {
                hwnd,
                d2d,
                dw,
                stroke,
                rt: None,
                brush: None,
                fonts: HashMap::new(),
                bitmaps: HashMap::new(),
                paths: HashMap::new(),
                measured: HashMap::new(),
                layouts: HashMap::new(),
                fresh: true,
                scale: dpi as f32 / 96.0,
                size: (0.0, 0.0),
            };
            g.refresh_size();
            Ok(g)
        }
    }

    fn pixel_size(&self) -> (u32, u32) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        ((rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32)
    }

    fn refresh_size(&mut self) {
        let (w, h) = self.pixel_size();
        self.size = (w as f32 / self.scale, h as f32 / self.scale);
    }

    pub fn set_dpi(&mut self, dpi: u32) {
        self.scale = dpi as f32 / 96.0;
        self.rt = None; // recreated at the new DPI
        self.brush = None;
        self.bitmaps.clear();
        self.measured.clear();
        self.layouts.clear();
        self.fresh = true;
        self.refresh_size();
    }

    /// True once after the render target was created or resized (its contents are undefined).
    pub fn take_fresh(&mut self) -> bool {
        std::mem::take(&mut self.fresh)
    }

    pub fn resize(&mut self) {
        let (w, h) = self.pixel_size();
        let failed = self.rt.as_ref().is_some_and(|rt| unsafe {
            rt.Resize(&D2D_SIZE_U {
                width: w,
                height: h,
            })
            .is_err()
        });
        if failed {
            self.rt = None;
            self.brush = None;
            self.bitmaps.clear();
        }
        self.fresh = true;
        self.refresh_size();
    }

    fn ensure_target(&mut self) -> bool {
        if self.rt.is_some() {
            return true;
        }
        let (w, h) = self.pixel_size();
        unsafe {
            let make_props = |rt_type| D2D1_RENDER_TARGET_PROPERTIES {
                r#type: rt_type,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                ..Default::default()
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U {
                    width: w,
                    height: h,
                },
                // Non-blocking present (DWM composites vsync-aligned with no tearing) so `EndDraw`
                // never stalls the UI thread's WebView2 COM callbacks. Contents are NOT retained:
                // keeping them forces a full-surface copy that stalled `EndDraw` for 15-30 ms
                // while WebView2's GPU process was busy. The window clips its children, so every
                // pixel not under a web view (chrome, resize border strips) is repainted each frame.
                presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
            };
            let rt = self
                .d2d
                .CreateHwndRenderTarget(&make_props(D2D1_RENDER_TARGET_TYPE_DEFAULT), &hwnd_props)
                .or_else(|_| {
                    self.d2d.CreateHwndRenderTarget(
                        &make_props(D2D1_RENDER_TARGET_TYPE_SOFTWARE),
                        &hwnd_props,
                    )
                });
            let Ok(rt) = rt else {
                return false;
            };
            let dpi = self.scale * 96.0;
            rt.SetDpi(dpi, dpi);
            let Ok(brush) = rt.CreateSolidColorBrush(&d2d_color(Color::WHITE), None) else {
                return false;
            };
            self.rt = Some(rt);
            self.brush = Some(brush);
        }
        self.fresh = true;
        self.refresh_size();
        true
    }

    /// Start a frame. Returns false if no render target could be made.
    pub fn begin(&mut self) -> bool {
        if !self.ensure_target() {
            return false;
        }
        // Safety net for any missed WM_SIZE: a target smaller or larger than the client area
        // gets stretched on present, which blurs the whole UI.
        let (w, h) = self.pixel_size();
        let cur = unsafe { self.rt.as_ref().unwrap().GetPixelSize() };
        if (cur.width, cur.height) != (w, h) {
            self.resize();
            if !self.ensure_target() {
                return false;
            }
        }
        unsafe {
            self.rt.as_ref().unwrap().BeginDraw();
        }
        true
    }

    pub fn end(&mut self) {
        let Some(rt) = &self.rt else { return };
        let res = unsafe { rt.EndDraw(None, None) };
        if let Err(e) = res
            && e.code().0 == D2DERR_RECREATE_TARGET
        {
            self.rt = None;
            self.brush = None;
            self.bitmaps.clear();
            self.fresh = true;
        }
    }

    fn rt(&self) -> &ID2D1HwndRenderTarget {
        self.rt.as_ref().expect("render target")
    }

    fn brush(&self, c: Color) -> &ID2D1SolidColorBrush {
        let b = self.brush.as_ref().expect("brush");
        unsafe { b.SetColor(&d2d_color(c)) };
        b
    }

    // ---- primitives

    pub fn clear(&mut self, c: Color) {
        unsafe { self.rt().Clear(Some(&d2d_color(c))) };
    }

    pub fn fill_rect(&mut self, r: Rect, radius: f32, c: Color) {
        unsafe {
            if radius <= 0.0 {
                self.rt().FillRectangle(&d2d_rect(r), self.brush(c));
            } else {
                let rr = D2D1_ROUNDED_RECT {
                    rect: d2d_rect(r),
                    radiusX: radius,
                    radiusY: radius,
                };
                self.rt().FillRoundedRectangle(&rr, self.brush(c));
            }
        }
    }

    /// Fill `r` with a horizontal linear gradient from `r.l` to `r.r`.
    pub fn fill_rect_gradient_h(&mut self, r: Rect, stops: &[(f32, Color)]) {
        if r.w() <= 0.0 || r.h() <= 0.0 || stops.is_empty() {
            return;
        }
        let d2d_stops: Vec<D2D1_GRADIENT_STOP> = stops
            .iter()
            .map(|&(position, c)| D2D1_GRADIENT_STOP {
                position,
                color: d2d_color(c),
            })
            .collect();
        unsafe {
            let Ok(coll) = self.rt().CreateGradientStopCollection(
                &d2d_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) else {
                return;
            };
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: d2d_pt(pt(r.l, r.t)),
                endPoint: d2d_pt(pt(r.r, r.t)),
            };
            let Ok(brush) = self.rt().CreateLinearGradientBrush(&props, None, &coll) else {
                return;
            };
            self.rt().FillRectangle(&d2d_rect(r), &brush);
        }
    }

    /// Rect whose top corners are rounded (tab shape); the bottom stays square.
    pub fn fill_rect_top_rounded(&mut self, r: Rect, radius: f32, c: Color) {
        self.fill_rect(r, radius, c);
        self.fill_rect(Rect::ltrb(r.l, r.t + radius, r.r, r.b), 0.0, c);
    }

    /// Border drawn fully inside `r`.
    pub fn stroke_rect(&mut self, r: Rect, radius: f32, c: Color, width: f32) {
        let r = r.shrink(width / 2.0);
        unsafe {
            if radius <= 0.0 {
                self.rt()
                    .DrawRectangle(&d2d_rect(r), self.brush(c), width, &self.stroke);
            } else {
                let rr = D2D1_ROUNDED_RECT {
                    rect: d2d_rect(r),
                    radiusX: radius - width / 2.0,
                    radiusY: radius - width / 2.0,
                };
                self.rt()
                    .DrawRoundedRectangle(&rr, self.brush(c), width, &self.stroke);
            }
        }
    }

    pub fn fill_circle(&mut self, c: Pt, r: f32, col: Color) {
        let e = D2D1_ELLIPSE {
            point: d2d_pt(c),
            radiusX: r,
            radiusY: r,
        };
        unsafe { self.rt().FillEllipse(&e, self.brush(col)) };
    }

    pub fn stroke_circle(&mut self, c: Pt, r: f32, col: Color, width: f32) {
        let e = D2D1_ELLIPSE {
            point: d2d_pt(c),
            radiusX: r,
            radiusY: r,
        };
        unsafe {
            self.rt()
                .DrawEllipse(&e, self.brush(col), width, &self.stroke)
        };
    }

    pub fn line(&mut self, a: Pt, b: Pt, col: Color, width: f32) {
        unsafe {
            self.rt()
                .DrawLine(d2d_pt(a), d2d_pt(b), self.brush(col), width, &self.stroke);
        }
    }

    /// Smooth native circular arc (used by animated spinners without polluting the static path cache).
    pub fn arc(&mut self, c: Pt, r: f32, start: f32, sweep: f32, col: Color, width: f32) {
        let sweep = sweep.clamp(0.01, TAU - 0.01);
        let end = start + sweep;
        let p0 = pt(c.x + start.cos() * r, c.y + start.sin() * r);
        let p1 = pt(c.x + end.cos() * r, c.y + end.sin() * r);
        let seg = D2D1_ARC_SEGMENT {
            point: d2d_pt(p1),
            size: D2D_SIZE_F {
                width: r,
                height: r,
            },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: if sweep > PI {
                D2D1_ARC_SIZE_LARGE
            } else {
                D2D1_ARC_SIZE_SMALL
            },
        };
        unsafe {
            let Ok(geo) = self.d2d.CreatePathGeometry() else {
                return;
            };
            let Ok(sink) = geo.Open() else {
                return;
            };
            sink.BeginFigure(d2d_pt(p0), D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddArc(&seg);
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            if sink.Close().is_ok() {
                self.rt()
                    .DrawGeometry(&geo, self.brush(col), width, &self.stroke);
            }
        }
    }
    fn path(&mut self, pts: &[Pt], filled: bool, closed: bool) -> Option<ID2D1PathGeometry> {
        if pts.len() < 2 {
            return None;
        }
        let mut h = DefaultHasher::new();
        (filled, closed).hash(&mut h);
        for p in pts {
            p.x.to_bits().hash(&mut h);
            p.y.to_bits().hash(&mut h);
        }
        let key = h.finish();
        if let Some(g) = self.paths.get(&key) {
            return Some(g.clone());
        }
        let geo = self.build_path(pts, filled, closed)?;
        // Animated shapes (spinners) produce a new key each frame; keep the cache bounded.
        if self.paths.len() >= MAX_CACHED_PATHS {
            self.paths.clear();
        }
        self.paths.insert(key, geo.clone());
        Some(geo)
    }

    fn build_path(&self, pts: &[Pt], filled: bool, closed: bool) -> Option<ID2D1PathGeometry> {
        unsafe {
            let geo = self.d2d.CreatePathGeometry().ok()?;
            let sink = geo.Open().ok()?;
            sink.BeginFigure(
                d2d_pt(pts[0]),
                if filled {
                    D2D1_FIGURE_BEGIN_FILLED
                } else {
                    D2D1_FIGURE_BEGIN_HOLLOW
                },
            );
            for p in &pts[1..] {
                sink.AddLine(d2d_pt(*p));
            }
            sink.EndFigure(if closed {
                D2D1_FIGURE_END_CLOSED
            } else {
                D2D1_FIGURE_END_OPEN
            });
            sink.Close().ok()?;
            Some(geo)
        }
    }

    pub fn polyline(&mut self, pts: &[Pt], col: Color, width: f32) {
        if let Some(g) = self.path(pts, false, false) {
            unsafe {
                self.rt()
                    .DrawGeometry(&g, self.brush(col), width, &self.stroke)
            };
        }
    }

    pub fn polygon_stroke(&mut self, pts: &[Pt], col: Color, width: f32) {
        if let Some(g) = self.path(pts, false, true) {
            unsafe {
                self.rt()
                    .DrawGeometry(&g, self.brush(col), width, &self.stroke)
            };
        }
    }

    pub fn polygon_fill(&mut self, pts: &[Pt], col: Color) {
        if let Some(g) = self.path(pts, true, true) {
            unsafe { self.rt().FillGeometry(&g, self.brush(col), None) };
        }
    }

    pub fn push_clip(&mut self, r: Rect) {
        unsafe {
            self.rt()
                .PushAxisAlignedClip(&d2d_rect(r), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE)
        };
    }

    pub fn pop_clip(&mut self) {
        unsafe { self.rt().PopAxisAlignedClip() };
    }

    // ---- text

    fn format(&mut self, size: f32, bold: bool, align: Align, ellipsis: bool) -> Option<IDWriteTextFormat> {
        let flags = bold as u8
            | (ellipsis as u8) << 1
            | match align {
                Align::Left => 0,
                Align::Center => 1,
                Align::Right => 2,
            } << 2;
        let key = (size.to_bits(), flags);
        if let Some(f) = self.fonts.get(&key) {
            return Some(f.clone());
        }
        unsafe {
            let fmt = self
                .dw
                .CreateTextFormat(
                    w!("Segoe UI"),
                    None,
                    if bold {
                        DWRITE_FONT_WEIGHT_SEMI_BOLD
                    } else {
                        DWRITE_FONT_WEIGHT_NORMAL
                    },
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-us"),
                )
                .ok()?;
            let _ = fmt.SetTextAlignment(match align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            if ellipsis && let Ok(sign) = self.dw.CreateEllipsisTrimmingSign(&fmt) {
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = fmt.SetTrimming(&trimming, &sign);
            }
            self.fonts.insert(key, fmt.clone());
            Some(fmt)
        }
    }

    /// Draw `s` vertically centred in `r`. `ellipsis` trims overflow with "…".
    pub fn text_ex(&mut self, r: Rect, s: &str, size: f32, col: Color, align: Align, bold: bool, ellipsis: bool) {
        if s.is_empty() || r.w() <= 0.0 || r.h() <= 0.0 {
            return;
        }
        let flags = bold as u8
            | (ellipsis as u8) << 1
            | match align {
                Align::Left => 0,
                Align::Center => 1,
                Align::Right => 2,
            } << 2;
        let w_key = (r.w() * 2.0).round() as i32;
        let h_key = (r.h() * 2.0).round() as i32;
        let key = (s.to_owned(), size.to_bits(), flags, w_key, h_key);
        let layout = if let Some(cached) = self.layouts.get(&key) {
            cached.clone()
        } else {
            let Some(fmt) = self.format(size, bold, align, ellipsis) else {
                return;
            };
            let wide: Vec<u16> = s.encode_utf16().collect();
            let Ok(layout) = (unsafe {
                self.dw
                    .CreateTextLayout(&wide, &fmt, r.w().max(1.0), r.h().max(1.0))
            }) else {
                return;
            };
            if self.layouts.len() >= MAX_LAYOUTS {
                self.layouts.clear();
            }
            self.layouts.insert(key, layout.clone());
            layout
        };
        // Segoe UI's line box sits a little low; nudge so text looks optically centred.
        let origin = pt(r.l, r.t - size * 0.06);
        unsafe {
            self.rt().DrawTextLayout(
                d2d_pt(origin),
                &layout,
                self.brush(col),
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
    }

    pub fn text(&mut self, r: Rect, s: &str, size: f32, col: Color) {
        self.text_ex(r, s, size, col, Align::Left, false, false);
    }

    pub fn text_center(&mut self, r: Rect, s: &str, size: f32, col: Color) {
        self.text_ex(r, s, size, col, Align::Center, false, false);
    }

    /// Draw left-aligned text vertically centred in `r`, making UTF-8 byte ranges in
    /// `highlights` bold via native DirectWrite range styling.
    pub fn text_highlighted(
        &mut self,
        r: Rect,
        s: &str,
        size: f32,
        col: Color,
        highlights: &[(usize, usize)],
        ellipsis: bool,
    ) {
        if s.is_empty() || r.w() <= 0.0 || r.h() <= 0.0 {
            return;
        }
        if highlights.is_empty() {
            self.text_ex(r, s, size, col, Align::Left, false, ellipsis);
            return;
        }
        let Some(fmt) = self.format(size, false, Align::Left, ellipsis) else {
            return;
        };
        let wide: Vec<u16> = s.encode_utf16().collect();
        let Ok(layout) = (unsafe {
            self.dw
                .CreateTextLayout(&wide, &fmt, r.w().max(1.0), r.h().max(1.0))
        }) else {
            return;
        };
        for &(start, end) in highlights {
            let start = start.min(s.len());
            let end = end.min(s.len());
            if start >= end || !s.is_char_boundary(start) || !s.is_char_boundary(end) {
                continue;
            }
            let u16_start = s[..start].encode_utf16().count() as u32;
            let u16_len = s[start..end].encode_utf16().count() as u32;
            if u16_len > 0 {
                unsafe {
                    let _ = layout.SetFontWeight(
                        DWRITE_FONT_WEIGHT_BOLD,
                        DWRITE_TEXT_RANGE {
                            startPosition: u16_start,
                            length: u16_len,
                        },
                    );
                }
            }
        }
        let origin = pt(r.l, r.t - size * 0.06);
        unsafe {
            self.rt().DrawTextLayout(
                d2d_pt(origin),
                &layout,
                self.brush(col),
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
    }

    /// Width of `s` on one line.
    pub fn measure(&mut self, s: &str, size: f32, bold: bool) -> f32 {
        let key = (s.to_owned(), size.to_bits(), bold);
        if let Some(w) = self.measured.get(&key) {
            return *w;
        }
        let Some(fmt) = self.format(size, bold, Align::Left, false) else {
            return 0.0;
        };
        let wide: Vec<u16> = s.encode_utf16().collect();
        let width = unsafe {
            let Ok(layout) = self.dw.CreateTextLayout(&wide, &fmt, 10_000.0, 100.0) else {
                return 0.0;
            };
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = layout.GetMetrics(&mut m);
            m.width
        };
        if self.measured.len() >= MAX_MEASURED {
            self.measured.clear();
        }
        self.measured.insert(key, width);
        width
    }

    // ---- images

    /// Draw a straight-alpha RGBA image, caching the GPU/CPU bitmap under `key`.
    pub fn image(&mut self, key: &str, w: u32, h: u32, rgba: &[u8], dest: Rect) {
        self.image_alpha(key, w, h, rgba, dest, 1.0);
    }

    /// [`Gfx::image`] drawn at `opacity` (0..=1).
    pub fn image_alpha(&mut self, key: &str, w: u32, h: u32, rgba: &[u8], dest: Rect, opacity: f32) {
        if !self.bitmaps.contains_key(key) {
            let mut bgra = Vec::with_capacity(rgba.len());
            for px in rgba.chunks_exact(4) {
                let a = px[3] as u32;
                let pm = |c: u8| ((c as u32 * a + 127) / 255) as u8;
                bgra.extend_from_slice(&[pm(px[2]), pm(px[1]), pm(px[0]), px[3]]);
            }
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            let bmp = unsafe {
                self.rt().CreateBitmap(
                    D2D_SIZE_U {
                        width: w,
                        height: h,
                    },
                    Some(bgra.as_ptr() as *const _),
                    w * 4,
                    &props,
                )
            };
            let Ok(bmp) = bmp else { return };
            self.bitmaps.insert(key.to_string(), bmp);
        }
        if let Some(bmp) = self.bitmaps.get(key) {
            unsafe {
                self.rt().DrawBitmap(
                    bmp,
                    Some(&d2d_rect(dest)),
                    opacity.clamp(0.0, 1.0),
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
        }
    }

    pub fn forget_image(&mut self, key: &str) {
        self.bitmaps.remove(key);
    }
}
