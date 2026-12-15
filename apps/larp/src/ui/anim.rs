// Ported from Ignition's Animation.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! `Animation.cs`: one ~60 fps timer drives every running animation, so nothing ticks when the launcher is
//! idle. `Fader` eases a 0..1 value (hover, selection); `Slide` eases a control in from an offset.
//! Based on Ignition by zro (MIT).

use std::sync::OnceLock;
use std::time::Instant;

use super::gdip::Color;

static CLOCK: OnceLock<Instant> = OnceLock::new();

/// Milliseconds since the first call.
pub fn now() -> f64 {
    CLOCK.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
}

/// Ease-out cubic: fast at first, settling gently.
pub fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let u = 1.0 - t;
    1.0 - u * u * u
}

/// Ease in and out (the slideshow and the sidebar).
pub fn ease_in_out(t: f32) -> f32 {
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}

pub fn mix(a: Color, b: Color, t: f32) -> Color {
    Color::mix(a, b, t)
}

/// A value that eases toward 0 or 1 and asks for a repaint while it moves.
#[derive(Clone, Debug)]
pub struct Fader {
    pub value: f32,
    from: f32,
    to: f32,
    start: f64,
    ms: f32,
    active: bool,
}

impl Fader {
    pub fn new(ms: f32) -> Fader {
        Fader { value: 0.0, from: 0.0, to: 0.0, start: 0.0, ms, active: false }
    }
    /// Eases toward on (1) or off (0).
    pub fn to(&mut self, on: bool) {
        let target = if on { 1.0 } else { 0.0 };
        if target == self.to && (self.active || self.value == target) {
            return;
        }
        self.from = self.value;
        self.to = target;
        self.start = now();
        self.active = true;
    }
    /// Jumps straight to on or off.
    pub fn set(&mut self, on: bool) {
        self.value = if on { 1.0 } else { 0.0 };
        self.to = self.value;
        self.active = false;
    }
    pub fn active(&self) -> bool {
        self.active
    }
    /// Where a fade ends, at once (a screenshot is taken in one frame).
    pub fn finish(&mut self) {
        if self.active {
            self.value = self.to;
            self.active = false;
        }
    }
    /// One frame; true while it still moves.
    pub fn step(&mut self) -> bool {
        if !self.active {
            return false;
        }
        let t = ((now() - self.start) / self.ms as f64) as f32;
        self.value = self.from + (self.to - self.from) * ease(t);
        if t >= 1.0 {
            self.value = self.to;
            self.active = false;
        }
        true
    }
}

/// `Anim.Slide`: a control eased in from (dx, dy) away to where the layout put it.
#[derive(Clone, Copy, Debug)]
pub struct Slide {
    pub dx: i32,
    pub dy: i32,
    pub start: f64,
    pub ms: f32,
}

impl Slide {
    pub fn new(dx: i32, dy: i32, ms: f32, delay: f32) -> Slide {
        Slide { dx, dy, start: now() + delay as f64, ms }
    }
    /// The current offset, and whether it is still moving.
    pub fn offset(&self) -> ((i32, i32), bool) {
        let t = ((now() - self.start) / self.ms as f64) as f32;
        if t >= 1.0 {
            return ((0, 0), false);
        }
        let e = ease(t);
        (((self.dx as f32 * (1.0 - e)).round() as i32, (self.dy as f32 * (1.0 - e)).round() as i32), true)
    }
}
