//! A gate on frame generation by the title's own (base) frame rate (`LARP_FG_GATE`, off by
//! default).
//!
//! Generated frames show what the title gave the generator: colour, depth and motion vectors.
//! The title's shadows carry no motion vectors, so a generated frame smears them, and the
//! smear is what the eye sees when the base rate is low (a tester's RTX 4070: "shadow lagging
//! behind, very very noticeable with frame generation", at a base of 35-45 fps; the audit of
//! 12-11 found it is the generator's, not ours: TLAS fresh, no cache). Frame generation at a base
//! under about 40 fps does more harm than good, and the player cannot be expected to know.
//!
//! The gate watches the base rate (one title present is one base frame) and steps the count
//! generated to each frame down one level (4x, 3x, 2x, off) when the rate stays under the
//! threshold for [`Config::down_secs`], and back up one level when it stays at or over
//! [`Config::up_fps`] for [`Config::up_secs`]. Between the two thresholds nothing moves
//! (hysteresis), each move waits [`Config::up_secs`] before an up step, and an up step that a
//! down step undoes within a minute holds the ups for five minutes, so the gate cannot flap. A
//! change of what is asked (the player's setting) takes the gate's state back to the ask.
//!
//! Seconds the title did not present normally (a frame over half a second long, frames without
//! the inputs a generator needs: menus, loading screens, cuts) are left out of the count, so a
//! load or a hitch does not step anything down.
//!
//! `LARP_FG_GATE`: unset, `0` or `off`: no gate; `1` or `on`: the threshold 40 fps; a number
//! from 10: that threshold. `LARP_FG_GATE_SECS`: the seconds under it before a step down (3).
//!
//! The settings menu's line for frame generation says where the gate has the count
//! ([`note`]); the log has one line for each move.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::Instant;

/// What the gate goes by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Config {
    /// A base rate under this is too low for generation, fps.
    pub threshold: f64,
    /// Seconds under it before a step down.
    pub down_secs: f64,
    /// A base rate at or over this lets a step back up, fps.
    pub up_fps: f64,
    /// Seconds at or over it before a step up, and the least between a move and a step up.
    pub up_secs: f64,
    /// A down step this soon after an up step holds the ups ([`HOLD_SECS`]).
    pub flap_secs: f64,
}

/// How long ups are held after a flap.
pub const HOLD_SECS: f64 = 300.0;

impl Config {
    /// The gate at `threshold` fps and `down_secs`: ups at 10 fps over it.
    pub fn at(threshold: f64, down_secs: f64) -> Self {
        Config { threshold, down_secs, up_fps: threshold + 10.0, up_secs: 10.0, flap_secs: 60.0 }
    }
}

/// One move of the gate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Move {
    Down { from: u32, to: u32, fps: f64 },
    Up { from: u32, to: u32, fps: f64 },
}

/// The gate's state: pure, fed one measured stretch at a time ([`Gate::sample`]).
#[derive(Clone, Debug)]
pub struct Gate {
    cfg: Config,
    /// What the player asked for (frames generated to each).
    asked: u32,
    /// What the gate allows now, at most `asked`.
    allowed: u32,
    below: f64,
    above: f64,
    /// Seconds since the last move (or since what was asked changed).
    since: f64,
    clock: f64,
    last_up: Option<f64>,
    up_held_until: f64,
}

impl Gate {
    pub fn new(cfg: Config) -> Self {
        Gate { cfg, asked: 0, allowed: 0, below: 0.0, above: 0.0, since: 0.0, clock: 0.0, last_up: None, up_held_until: 0.0 }
    }

    /// What the gate allows of `asked` now.
    pub fn allowed(&self) -> u32 {
        self.allowed.min(self.asked)
    }

    /// The base rate over the last `dt` seconds was `fps` while `asked` was asked for.
    pub fn sample(&mut self, asked: u32, fps: f64, dt: f64) -> Option<Move> {
        if asked != self.asked {
            // The player's change is the new start.
            *self = Gate { asked, allowed: asked, ..Gate::new(self.cfg) };
            return None;
        }
        if asked == 0 || !fps.is_finite() || !dt.is_finite() || dt <= 0.0 {
            return None;
        }
        self.clock += dt;
        self.since += dt;
        if fps < self.cfg.threshold {
            self.below += dt;
            self.above = 0.0;
        } else {
            self.below = 0.0;
            self.above = if fps >= self.cfg.up_fps { self.above + dt } else { 0.0 };
        }
        if self.allowed > 0 && self.below >= self.cfg.down_secs {
            let from = self.allowed;
            self.allowed -= 1;
            self.below = 0.0;
            self.above = 0.0;
            if self.last_up.is_some_and(|t| self.clock - t < self.cfg.flap_secs) {
                self.up_held_until = self.clock + HOLD_SECS;
            }
            self.since = 0.0;
            return Some(Move::Down { from, to: self.allowed, fps });
        }
        if self.allowed < self.asked
            && self.above >= self.cfg.up_secs
            && self.since >= self.cfg.up_secs
            && self.clock >= self.up_held_until
        {
            let from = self.allowed;
            self.allowed += 1;
            self.above = 0.0;
            self.below = 0.0;
            self.since = 0.0;
            self.last_up = Some(self.clock);
            return Some(Move::Up { from, to: self.allowed, fps });
        }
        None
    }
}

/// Counts title presents into stretches of about a second: the rate of each, unless something in
/// it was not normal ([`Meter::spoil`], a frame over half a second long).
#[derive(Clone, Debug, Default)]
pub struct Meter {
    start: Option<f64>,
    last: f64,
    frames: u32,
    spoiled: bool,
}

/// A stretch measured: its rate and length, and whether it was normal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stretch {
    pub fps: f64,
    pub secs: f64,
    pub clean: bool,
}

impl Meter {
    /// A title present at `now` seconds.
    pub fn frame(&mut self, now: f64) -> Option<Stretch> {
        let Some(start) = self.start else {
            *self = Meter { start: Some(now), last: now, frames: 0, spoiled: false };
            return None;
        };
        let step = now - self.last;
        self.last = now;
        if step > 2.0 {
            // A pause: nothing of this stretch counts; it starts again here.
            *self = Meter { start: Some(now), last: now, frames: 0, spoiled: false };
            return None;
        }
        if step > 0.5 {
            self.spoiled = true;
        }
        self.frames += 1;
        let secs = now - start;
        if secs < 1.0 {
            return None;
        }
        let done = Stretch { fps: f64::from(self.frames) / secs, secs, clean: !self.spoiled };
        *self = Meter { start: Some(now), last: now, frames: 0, spoiled: false };
        Some(done)
    }

    /// The present just made had no inputs for a generator (a menu, a loading screen, a cut):
    /// the stretch does not count.
    pub fn spoil(&mut self) {
        self.spoiled = true;
    }
}

struct State {
    gate: Gate,
    meter: Meter,
    /// The base rate of the last clean stretch, for the line.
    fps: f64,
    moved: Option<Move>,
}

/// `LARP_FG_GATE` and `LARP_FG_GATE_SECS`: the config, or `None` (off).
fn config_of(gate: Option<&str>, secs: Option<&str>) -> Option<Config> {
    let threshold = match gate?.trim() {
        t if t.is_empty() || t == "0" || t.eq_ignore_ascii_case("off") => return None,
        t if t == "1" || t.eq_ignore_ascii_case("on") => 40.0,
        t => t.parse::<f64>().ok().filter(|v| v.is_finite() && (10.0..=240.0).contains(v))?,
    };
    let down = secs.and_then(|s| s.trim().parse::<f64>().ok()).filter(|v| v.is_finite() && (0.5..=60.0).contains(v)).unwrap_or(3.0);
    Some(Config::at(threshold, down))
}

fn config() -> Option<Config> {
    static CONFIG: std::sync::OnceLock<Option<Config>> = std::sync::OnceLock::new();
    *CONFIG.get_or_init(|| {
        let c = config_of(std::env::var("LARP_FG_GATE").ok().as_deref(), std::env::var("LARP_FG_GATE_SECS").ok().as_deref());
        if let Some(c) = c {
            tracing::info!(
                threshold = c.threshold,
                down_secs = c.down_secs,
                up_fps = c.up_fps,
                "frame generation gate on (LARP_FG_GATE): a base rate under the threshold steps generation down"
            );
        }
        c
    })
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// The gate's count while it is on and has been fed (`u32::MAX`: no word of its own).
static ALLOWED: AtomicU32 = AtomicU32::new(u32::MAX);

fn seconds() -> f64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// A title present while `asked` frames are asked for to each (the count generation would
/// otherwise take); the count to generate. Without `LARP_FG_GATE`, `asked`.
pub(crate) fn present(asked: u32) -> u32 {
    let Some(cfg) = config() else { return asked };
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let st = guard.get_or_insert_with(|| State { gate: Gate::new(cfg), meter: Meter::default(), fps: 0.0, moved: None });
    if asked != st.gate.asked {
        // A new ask (the start, or the player's change) is taken at once.
        st.gate.sample(asked, 0.0, 0.0);
    }
    if let Some(stretch) = st.meter.frame(seconds()).filter(|s| s.clean) {
        st.fps = stretch.fps;
        if let Some(m) = st.gate.sample(asked, stretch.fps, stretch.secs) {
            st.moved = Some(m);
            match m {
                Move::Down { from, to, fps } => tracing::warn!(
                    from,
                    to,
                    fps,
                    "frame generation gate: base rate {fps:.0} fps is under {:.0} for {:.0} s; generation steps down from {from} to {to} \
                     generated to each frame (shadows smear in generated frames at a low base rate)",
                    cfg.threshold,
                    cfg.down_secs
                ),
                Move::Up { from, to, fps } => tracing::info!(
                    from,
                    to,
                    fps,
                    "frame generation gate: base rate {fps:.0} fps is back over {:.0}; generation steps up from {from} to {to}",
                    cfg.up_fps
                ),
            }
        }
    }
    let allowed = st.gate.allowed();
    ALLOWED.store(allowed, Relaxed);
    allowed.min(asked)
}

/// The present just made had no inputs for a generator: the stretch does not count.
pub(crate) fn spoil() {
    if config().is_none() {
        return;
    }
    if let Some(st) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        st.meter.spoil();
    }
}

/// `count` limited by the gate as it stands (read only): for the status line.
pub(crate) fn limit(count: u32) -> u32 {
    count.min(ALLOWED.load(Relaxed))
}

/// For the settings menu: what the gate has done, empty when it is off or has done nothing.
pub fn note() -> String {
    if config().is_none() {
        return String::new();
    }
    let guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(st) = guard.as_ref() else { return String::new() };
    match st.moved {
        Some(Move::Down { from, to, fps }) => {
            let x = |n: u32| if n == 0 { "off".to_owned() } else { format!("{}x", n + 1) };
            format!(" Gate: stepped down from {} to {} at a base of {fps:.0} fps; frame generation under a base of about 40 fps smears shadows.", x(from), x(to))
        }
        Some(Move::Up { to, .. }) => format!(" Gate: back up to {}x.", to + 1),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate() -> Gate {
        Gate::new(Config::at(40.0, 3.0))
    }

    /// Feeds `secs` one-second stretches at `fps`; the moves made.
    fn feed(g: &mut Gate, asked: u32, fps: f64, secs: u32) -> Vec<Move> {
        (0..secs).filter_map(|_| g.sample(asked, fps, 1.0)).collect()
    }

    #[test]
    fn a_base_rate_under_the_threshold_for_three_seconds_steps_down_once() {
        let mut g = gate();
        assert!(g.sample(1, 60.0, 1.0).is_none());
        assert!(feed(&mut g, 1, 36.0, 2).is_empty());
        assert_eq!(g.allowed(), 1);
        assert_eq!(feed(&mut g, 1, 36.0, 1), vec![Move::Down { from: 1, to: 0, fps: 36.0 }]);
        assert_eq!(g.allowed(), 0);
        // Off already: nothing more to step.
        assert!(feed(&mut g, 1, 20.0, 30).is_empty());
    }

    #[test]
    fn short_dips_do_not_count() {
        let mut g = gate();
        g.sample(1, 60.0, 1.0);
        for _ in 0..10 {
            assert!(feed(&mut g, 1, 30.0, 2).is_empty());
            assert!(feed(&mut g, 1, 55.0, 1).is_empty());
        }
        assert_eq!(g.allowed(), 1);
    }

    #[test]
    fn four_times_steps_down_a_level_at_a_time() {
        let mut g = gate();
        g.sample(3, 60.0, 1.0);
        let moves = feed(&mut g, 3, 30.0, 12);
        assert_eq!(
            moves.iter().map(|m| if let Move::Down { to, .. } = m { *to } else { 99 }).collect::<Vec<_>>(),
            vec![2, 1, 0]
        );
    }

    #[test]
    fn between_the_thresholds_nothing_moves() {
        let mut g = gate();
        g.sample(2, 60.0, 1.0);
        feed(&mut g, 2, 30.0, 3); // 2 -> 1
        assert_eq!(g.allowed(), 1);
        // 40..50 is the band: no step up however long.
        assert!(feed(&mut g, 2, 45.0, 120).is_empty());
        assert_eq!(g.allowed(), 1);
        // 50 or more for ten seconds: back up one level, not before.
        assert!(feed(&mut g, 2, 52.0, 9).is_empty());
        assert_eq!(feed(&mut g, 2, 52.0, 1), vec![Move::Up { from: 1, to: 2, fps: 52.0 }]);
        assert_eq!(g.allowed(), 2);
    }

    #[test]
    fn a_dip_in_the_up_count_starts_it_over() {
        let mut g = gate();
        g.sample(1, 60.0, 1.0);
        feed(&mut g, 1, 30.0, 3);
        assert_eq!(g.allowed(), 0);
        assert!(feed(&mut g, 1, 60.0, 9).is_empty());
        assert!(feed(&mut g, 1, 45.0, 1).is_empty());
        assert!(feed(&mut g, 1, 60.0, 9).is_empty());
        assert_eq!(feed(&mut g, 1, 60.0, 1).len(), 1);
    }

    #[test]
    fn a_step_down_that_undoes_a_step_up_holds_the_ups() {
        let mut g = gate();
        g.sample(1, 60.0, 1.0);
        feed(&mut g, 1, 30.0, 3);
        assert_eq!(feed(&mut g, 1, 60.0, 10).len(), 1); // up
        assert_eq!(g.allowed(), 1);
        assert_eq!(feed(&mut g, 1, 30.0, 3).len(), 1); // down within a minute: flap
        assert_eq!(g.allowed(), 0);
        // Ten minutes of good rate: the first 300 s are held, then it may step up.
        let moves = feed(&mut g, 1, 60.0, 290);
        assert!(moves.is_empty(), "{moves:?}");
        assert_eq!(feed(&mut g, 1, 60.0, 30).len(), 1);
    }

    #[test]
    fn a_change_of_the_ask_starts_over() {
        let mut g = gate();
        g.sample(1, 60.0, 1.0);
        feed(&mut g, 1, 30.0, 3);
        assert_eq!(g.allowed(), 0);
        // The player asks for 2x: the gate gives it, and counts again from there.
        assert!(g.sample(2, 30.0, 1.0).is_none());
        assert_eq!(g.allowed(), 2);
        assert!(feed(&mut g, 2, 30.0, 2).is_empty());
        assert_eq!(feed(&mut g, 2, 30.0, 1).len(), 1);
        // Off asked: nothing is allowed whatever the rate.
        g.sample(0, 60.0, 1.0);
        assert_eq!(g.allowed(), 0);
    }

    #[test]
    fn nonsense_samples_are_ignored() {
        let mut g = gate();
        g.sample(1, 60.0, 1.0);
        assert!(g.sample(1, f64::NAN, 1.0).is_none());
        assert!(g.sample(1, 0.0, 0.0).is_none());
        assert!(g.sample(1, 10.0, f64::INFINITY).is_none());
        assert_eq!(g.allowed(), 1);
    }

    #[test]
    fn the_meter_reports_a_second_at_a_time_and_leaves_out_hitches_and_pauses() {
        let mut m = Meter::default();
        let mut t = 0.0;
        let mut got = Vec::new();
        for _ in 0..200 {
            t += 1.0 / 50.0;
            if let Some(s) = m.frame(t) {
                got.push(s);
            }
        }
        assert!(got.len() >= 3);
        assert!(got.iter().all(|s| s.clean && (s.fps - 50.0).abs() < 1.5), "{got:?}");
        // A 0.6 s frame spoils its stretch.
        let mut m = Meter::default();
        m.frame(0.0);
        m.frame(0.3);
        m.frame(0.9);
        let s = m.frame(1.5).expect("a stretch");
        assert!(!s.clean);
        // A frame marked without inputs spoils it too.
        let mut m = Meter::default();
        m.frame(0.0);
        m.frame(0.5);
        m.spoil();
        assert!(!m.frame(1.1).expect("a stretch").clean);
        // A pause over two seconds starts a stretch again.
        let mut m = Meter::default();
        m.frame(0.0);
        m.frame(0.5);
        assert!(m.frame(5.0).is_none());
        assert!(m.frame(5.4).is_none());
        assert!(m.frame(5.8).is_none());
        assert!(m.frame(6.1).expect("a stretch").clean);
    }

    #[test]
    fn the_switch_is_off_by_default_and_takes_a_threshold() {
        assert_eq!(config_of(None, None), None);
        assert_eq!(config_of(Some("0"), None), None);
        assert_eq!(config_of(Some("off"), None), None);
        assert_eq!(config_of(Some("1"), None), Some(Config::at(40.0, 3.0)));
        assert_eq!(config_of(Some("on"), Some("5")), Some(Config::at(40.0, 5.0)));
        assert_eq!(config_of(Some("45"), None), Some(Config::at(45.0, 3.0)));
        assert_eq!(config_of(Some("45"), Some("junk")), Some(Config::at(45.0, 3.0)));
        // A number that is no sensible threshold is no gate.
        assert_eq!(config_of(Some("5"), None), None);
        assert_eq!(config_of(Some("fast"), None), None);
        assert_eq!(Config::at(40.0, 3.0).up_fps, 50.0);
    }
}
