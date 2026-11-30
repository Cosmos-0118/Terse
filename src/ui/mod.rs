//! Tiny immediate-mode UI layer over the Direct2D canvas: input state, hit-testing,
//! hover/press animation, and a few shared widgets.

pub mod chrome;
pub mod icons;
pub mod pages;
pub mod theme;
pub mod widgets;

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

use crate::platform::gfx::{Gfx, Pt, Rect};

/// Pointer state for one frame. One-shot flags are cleared by [`Ui::end_frame`].
#[derive(Default, Clone, Copy)]
pub struct Input {
    pub mouse: Pt,
    pub mouse_in: bool,
    pub down: bool,
    pub pressed: bool,
    pub released: bool,
    pub mid_released: bool,
    pub right_released: bool,
    /// Scroll in DIPs (positive scrolls content up / moves toward the end).
    pub wheel: f32,
}

#[derive(Clone, Copy, Default)]
pub struct Resp {
    pub hovered: bool,
    /// Held down (press began on this widget).
    pub down: bool,
    pub just_pressed: bool,
    pub clicked: bool,
    pub middle_clicked: bool,
    pub right_clicked: bool,
}

/// Hover tooltip requested by a widget during the current frame.
#[derive(Clone)]
pub struct Tooltip {
    pub id: u64,
    pub text: String,
    pub anchor: Rect,
}

pub struct Ui {
    pub g: Gfx,
    pub input: Input,
    /// Seconds since start (for spinners and indeterminate bars).
    pub time: f64,
    pub dt: f32,
    pub maximized: bool,
    /// Something is still animating: the shell should schedule another frame soon.
    pub animating: bool,
    /// Shortest delay until a frame is needed even without input.
    pub wake_after: Option<Duration>,
    /// Strip areas that are *not* window-drag area (tabs, buttons), refilled every frame.
    pub caption_blockers: Vec<Rect>,
    /// Hover tooltip for the widget under the pointer, refilled every frame.
    pub tooltip: Option<Tooltip>,
    /// Characters typed this frame while the page (not the address bar) had focus; backspace
    /// is `\u{8}` and Escape `\u{1b}`. Cleared by [`Ui::end_frame`].
    pub typed: String,
    active: Option<u64>,
    /// Animated values with the frame they were last touched; stale ones (closed tabs,
    /// widgets of pages no longer shown) are pruned so the map can't grow without bound.
    anims: HashMap<u64, (f32, u64)>,
    frame: u64,
    start: Instant,
    last: Instant,
}

const ANIM_PRUNE_LEN: usize = 256;
const ANIM_STALE_FRAMES: u64 = 240;

pub fn id_of(v: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

impl Ui {
    pub fn new(g: Gfx) -> Self {
        let now = Instant::now();
        Self {
            g,
            input: Input::default(),
            time: 0.0,
            dt: 0.016,
            maximized: false,
            animating: false,
            wake_after: None,
            caption_blockers: Vec::new(),
            tooltip: None,
            typed: String::new(),
            active: None,
            anims: HashMap::new(),
            frame: 0,
            start: now,
            last: now,
        }
    }

    pub fn begin_frame(&mut self) {
        let now = Instant::now();
        self.dt = now.duration_since(self.last).as_secs_f32().clamp(0.0, 0.05);
        self.last = now;
        self.time = now.duration_since(self.start).as_secs_f64();
        self.animating = false;
        self.wake_after = None;
        self.caption_blockers.clear();
        self.tooltip = None;
        self.frame += 1;
        if self.anims.len() > ANIM_PRUNE_LEN {
            let frame = self.frame;
            self.anims
                .retain(|_, (_, seen)| frame - *seen <= ANIM_STALE_FRAMES);
        }
    }

    pub fn end_frame(&mut self) {
        if self.input.released {
            self.active = None;
        }
        self.input.pressed = false;
        self.input.released = false;
        self.input.mid_released = false;
        self.input.right_released = false;
        self.input.wheel = 0.0;
        self.typed.clear();
    }

    /// Ask for another frame after `d` (like a repaint timer).
    pub fn request_frame_after(&mut self, d: Duration) {
        self.wake_after = Some(self.wake_after.map_or(d, |w| w.min(d)));
    }

    /// Ask for continuous display-refresh frames (spinners, progress bars, drags).
    pub fn request_animation(&mut self) {
        self.animating = true;
    }

    /// Register a hover tooltip anchored to `rect` when the pointer rests inside it.
    pub fn tooltip(&mut self, id: u64, rect: Rect, text: impl Into<String>) {
        let i = self.input;
        if i.mouse_in && !i.down && self.active.is_none() && rect.contains(i.mouse) {
            self.tooltip = Some(Tooltip {
                id,
                text: text.into(),
                anchor: rect,
            });
        }
    }
    pub fn interact(&mut self, id: u64, rect: Rect) -> Resp {
        let i = self.input;
        let inside = i.mouse_in && rect.contains(i.mouse);
        let hovered = inside && self.active.is_none_or(|a| a == id);
        let mut r = Resp {
            hovered,
            ..Resp::default()
        };
        if i.pressed && inside && self.active.is_none() {
            self.active = Some(id);
            r.just_pressed = true;
        }
        if self.active == Some(id) {
            r.down = i.down || i.released;
            if i.released && inside {
                r.clicked = true;
            }
        }
        if i.mid_released && inside {
            r.middle_clicked = true;
        }
        if i.right_released && inside {
            r.right_clicked = true;
        }
        r
    }

    /// Linearly animate a value in 0..=1 toward `target` over `secs`.
    pub fn anim(&mut self, id: u64, target: f32, secs: f32) -> f32 {
        let (v, seen) = self.anims.entry(id).or_insert((target, 0));
        *seen = self.frame;
        let step = self.dt / secs.max(0.001);
        if *v < target {
            *v = (*v + step).min(target);
        } else if *v > target {
            *v = (*v - step).max(target);
        }
        let out = *v;
        if out != target {
            self.animating = true;
        }
        out
    }

    /// Glide a value toward `target` (any range) with exponential easing: fast at first, settling
    /// softly. `rate` is how quickly it closes the gap (per second); frame-rate independent.
    pub fn smooth(&mut self, id: u64, target: f32, rate: f32) -> f32 {
        let (v, seen) = self.anims.entry(id).or_insert((target, 0));
        *seen = self.frame;
        let k = 1.0 - (-rate * self.dt).exp();
        *v += (target - *v) * k;
        if (target - *v).abs() < 0.0005 {
            *v = target;
        }
        let out = *v;
        if out != target {
            self.animating = true;
        }
        out
    }

    /// Smoothed hover and press amounts for a response.
    pub fn hover_press(&mut self, id: u64, r: &Resp) -> (f32, f32) {
        let h = self.anim(id ^ 0x1, (r.hovered || r.down) as u8 as f32, 0.14);
        let p = self.anim(id ^ 0x2, r.down as u8 as f32, 0.07);
        (ease_out(h), p)
    }
}

/// Cubic ease-out over 0..=1.
pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

