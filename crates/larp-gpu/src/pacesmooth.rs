//! The smoothing frame pacer (`LARP_PACE_SMOOTH=1`, off by default).
//!
//! The pacer (`frame::pace_tick`) holds each game tick to the clock of the frame-rate setting (a
//! sixtieth of a second at 60). A frame that costs more than that (a card that holds 31 a second
//! at a setting of 60) is begun at once, so frames reach the screen as the work happens to
//! fall: 28 ms, then 50, then 31. This module gives the pacer a target interval for such runs:
//! a percentile (`LARP_PACE_SMOOTH_PCT`, 60) of what the frames of the last second cost,
//! moved slowly when it falls (a fifth of a second's time constant behind a window of a second, so
//! 0.8 to 1.5 s of steady short frames bring it back) and at half the distance a frame when it
//! rises. A tick then begins no sooner than the target after the one before. It is never below the
//! setting's own interval, and while the frames cost less than that the target is that interval
//! itself and the pacer runs as before.
//!
//! Without variable refresh (the swap chain cannot tear: its presents are held to the fixed
//! refresh), a target above the setting's interval is raised to a whole number of refresh
//! intervals, which is what the screen can show evenly. (`LARP_PACE_SMOOTH_SNAP=0|1` forces it
//! off or on; `LARP_PACE_SMOOTH_HZ` names the refresh rate where the desktop's is not wanted.)
//!
//! What a frame costs. A frame begun on the target waited for it, and its present-to-present
//! time is the target whatever the work was, so it could never show the target too long. Such a
//! frame's cost is the longest of its card time, the title's own CPU time and its time between
//! presents less the hold (`longframe::held_cost`, a few frames after it, when the card's time
//! has landed; smoothing turns the card's timestamps on). Any other frame costs the time between
//! its presents, at once.
//!
//! The percentile. Frames that cost less than the target are held to it, those that cost more
//! still show as they come, so the frame rate becomes the mean of the longer of each cost and
//! the target. On a card-bound run of median 34 ms and 95th percentile 52, the 60th percentile
//! (about 37 ms) evens the short half of the frames for some 12% of the frame rate; the 80th
//! (about 43 ms) costs a fifth, and on a 28/50 ms swing paces at 50 (20 a second). Without
//! variable refresh at 60 Hz any target above 33.3 ms snaps to 50: there it is no help.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// The span of frames the percentile is taken over, microseconds.
const WINDOW_US: u64 = 1_000_000;
/// The least samples in the window before the percentile counts.
const LEAST_SAMPLES: usize = 8;
/// The target never goes above this (15 a second): a loading screen's frames, or a stall, are
/// not what the target follows.
pub(crate) const MOST_US: u32 = 66_667;
/// A falling target closes the distance to its goal with this time constant, microseconds.
const FALL_TAU_US: f64 = 200_000.0;
/// A rising target closes this share of the distance each frame.
const RISE_SHARE: f64 = 0.5;
/// A target within this share of the floor is the floor.
const NEAR_FLOOR: f64 = 1.05;

/// The target interval's arithmetic, apart from the clock and the title.
pub(crate) struct Smoother {
    pct: f64,
    /// Frame costs of the window: when each was seen (microseconds, any origin) and its value.
    samples: VecDeque<(u64, u32)>,
    scratch: Vec<u32>,
    /// The target before snapping, microseconds.
    target: f64,
    last_us: u64,
}

impl Smoother {
    pub(crate) fn new(pct: f64) -> Smoother {
        Smoother { pct: pct.clamp(0.5, 0.99), samples: VecDeque::with_capacity(128), scratch: Vec::with_capacity(128), target: 0.0, last_us: 0 }
    }

    /// A frame of cost `cost_us`, seen at `now_us`.
    pub(crate) fn observe(&mut self, now_us: u64, cost_us: u32) {
        self.samples.push_back((now_us, cost_us.min(MOST_US)));
        self.prune(now_us);
    }

    fn prune(&mut self, now_us: u64) {
        while self.samples.front().is_some_and(|&(t, _)| now_us.saturating_sub(t) > WINDOW_US) {
            self.samples.pop_front();
        }
    }

    /// The percentile of the window, never below `floor_us`.
    fn wanted(&mut self, floor_us: u32) -> f64 {
        if self.samples.len() < LEAST_SAMPLES {
            return f64::from(floor_us);
        }
        self.scratch.clear();
        self.scratch.extend(self.samples.iter().map(|&(_, v)| v));
        self.scratch.sort_unstable();
        let at = ((self.scratch.len() - 1) as f64 * self.pct).round() as usize;
        f64::from(self.scratch[at].max(floor_us))
    }

    /// The target interval at `now_us`, microseconds: at least `floor_us` (the setting's), at most
    /// [`MOST_US`] (or the floor), a whole number of `refresh_us` where the display has one
    /// that is fixed and the target is above the floor.
    pub(crate) fn target(&mut self, now_us: u64, floor_us: u32, refresh_us: Option<f64>) -> u32 {
        self.prune(now_us);
        let floor = f64::from(floor_us);
        let want = self.wanted(floor_us).min(f64::from(MOST_US)).max(floor);
        if self.target < floor {
            self.target = floor;
        }
        if want >= self.target {
            self.target += (want - self.target) * RISE_SHARE;
        } else {
            let dt = now_us.saturating_sub(self.last_us).min(1_000_000) as f64;
            self.target = want + (self.target - want) * (-dt / FALL_TAU_US).exp();
        }
        self.last_us = now_us;
        if self.target <= floor * NEAR_FLOOR {
            return floor_us;
        }
        let mut out = self.target;
        if let Some(refresh) = refresh_us.filter(|r| *r > 500.0) {
            out = ((out / refresh) - 0.02).ceil().max(1.0) * refresh;
        }
        (out.min(f64::from(MOST_US).max(floor)).round() as u32).max(floor_us)
    }
}

/// `LARP_PACE_SMOOTH` (off unless set and not `0`).
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_PACE_SMOOTH").is_ok_and(|v| !v.trim().is_empty() && v.trim() != "0");
        if on {
            tracing::info!(
                pct = pct(),
                "frame pacing: smoothing on (LARP_PACE_SMOOTH): a tick begins no sooner than a high percentile of the last second's frame costs after the one before (LARP_PACE_SMOOTH_PCT)"
            );
        }
        on
    })
}

fn pct() -> f64 {
    static P: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *P.get_or_init(|| {
        std::env::var("LARP_PACE_SMOOTH_PCT")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .map_or(0.60, |p| if p > 1.0 { p / 100.0 } else { p })
            .clamp(0.5, 0.99)
    })
}

struct State {
    smoother: Smoother,
    /// When the last game tick began.
    last_begin: Option<Instant>,
    origin: Instant,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut guard = state();
    let s = guard.get_or_insert_with(|| State { smoother: Smoother::new(pct()), last_begin: None, origin: Instant::now() });
    f(s)
}

/// Since the last report: ticks held beyond the clock, ticks paced, the extra wait (microseconds), the target's
/// sum (microseconds, over the ticks), the longest target.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// The extra wait since the last present ([`take_extra_us`]).
static EXTRA_US: AtomicU64 = AtomicU64::new(0);

/// The extra wait the pacer made since the last call, microseconds.
pub(crate) fn take_extra_us() -> u64 {
    EXTRA_US.swap(0, Relaxed)
}

/// A frame cost the title's present showed, at once: see the module's text.
pub(crate) fn observe(cost_us: u32) {
    if !on() {
        return;
    }
    with(|s| {
        let now = s.origin.elapsed().as_micros() as u64;
        s.smoother.observe(now, cost_us);
    });
}

/// The extra wait before the game tick that begins now, behind the clock's own wait `base`
/// (which the caller makes): the time to add to it, zero where smoothing is off or the target
/// is the setting's interval. `floor` is the clock's interval.
pub(crate) fn extra_wait(base: Duration, floor: Duration) -> Duration {
    if !on() {
        return Duration::ZERO;
    }
    let floor_us = floor.as_micros().min(u128::from(MOST_US)) as u32;
    let refresh = refresh_us();
    let (extra, target) = with(|s| {
        let now = Instant::now();
        let t = s.smoother.target(s.origin.elapsed().as_micros() as u64, floor_us, refresh);
        let extra = match s.last_begin {
            Some(last) if t > floor_us => (last + Duration::from_micros(u64::from(t))).saturating_duration_since(now + base).min(Duration::from_micros(u64::from(MOST_US))),
            _ => Duration::ZERO,
        };
        (extra, t)
    });
    COUNTS[1].fetch_add(1, Relaxed);
    COUNTS[3].fetch_add(u64::from(target), Relaxed);
    COUNTS[4].fetch_max(u64::from(target), Relaxed);
    if !extra.is_zero() {
        COUNTS[0].fetch_add(1, Relaxed);
        COUNTS[2].fetch_add(extra.as_micros() as u64, Relaxed);
        EXTRA_US.fetch_add(extra.as_micros() as u64, Relaxed);
    }
    extra
}

/// A game tick begins now (after its waits).
pub(crate) fn began() {
    if on() {
        with(|s| s.last_begin = Some(Instant::now()));
    }
}

/// Once per 5 s from the meter: the target now and how often the pacer waited.
pub(crate) fn report() {
    if !on() {
        return;
    }
    let c: [u64; 5] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    if c[1] == 0 {
        return;
    }
    let refresh = refresh_us();
    tracing::info!(
        "pace smoothing (LARP_PACE_SMOOTH, percentile {:.0}): over {} ticks the target averaged {:.1} ms (highest {:.1}); the pacer waited beyond the clock before {} ticks ({:.0}%), {:.1} ms each; {}",
        pct() * 100.0,
        c[1],
        c[3] as f64 / c[1] as f64 / 1e3,
        c[4] as f64 / 1e3,
        c[0],
        c[0] as f64 * 100.0 / c[1] as f64,
        if c[0] > 0 { c[2] as f64 / c[0] as f64 / 1e3 } else { 0.0 },
        match refresh {
            Some(r) => format!("targets above the setting's interval snap to whole refresh intervals of {:.2} ms", r / 1e3),
            None => "the display takes frames as they come (no snapping)".to_owned(),
        }
    );
}

/// The refresh interval to snap to, microseconds: `None` where the display has variable refresh
/// (the swap chain tears) or its rate is not known.
fn refresh_us() -> Option<f64> {
    static CACHE: Mutex<Option<(Instant, Option<f64>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, v)) = *cache
        && at.elapsed() < Duration::from_secs(5)
    {
        return v;
    }
    let snap = match std::env::var("LARP_PACE_SMOOTH_SNAP").ok().as_deref().map(str::trim) {
        Some("0") => false,
        Some("1") => true,
        _ => !crate::host::tearing_allowed(),
    };
    let hz = std::env::var("LARP_PACE_SMOOTH_HZ").ok().and_then(|v| v.trim().parse::<f64>().ok()).or_else(desktop_hz);
    let v = if snap { hz.filter(|h| *h >= 24.0).map(|h| 1e6 / h) } else { None };
    *cache = Some((Instant::now(), v));
    v
}

/// The primary display's refresh rate now.
pub(crate) fn desktop_hz() -> Option<f64> {
    use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    // SAFETY: DEVMODEW is plain data; its size is set as the call asks.
    let mut mode: DEVMODEW = unsafe { std::mem::zeroed() };
    mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
    // SAFETY: a query of the primary display's current mode into `mode`.
    let ok = unsafe { EnumDisplaySettingsW(windows::core::PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool();
    (ok && mode.dmDisplayFrequency > 1).then_some(f64::from(mode.dmDisplayFrequency))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLOOR: u32 = 16_667;

    /// Feeds `frames` costs, each frame taking as long as it costs (at least the floor), from
    /// `t` on; the target after each. Returns the end time.
    fn run(s: &mut Smoother, t: &mut u64, costs: impl Iterator<Item = u32>, refresh: Option<f64>) -> Vec<u32> {
        let mut out = Vec::new();
        for c in costs {
            *t += u64::from(c.max(FLOOR));
            s.observe(*t, c);
            out.push(s.target(*t, FLOOR, refresh));
        }
        out
    }

    #[test]
    fn steady_sixteen_ms_stays_at_the_floor() {
        let mut s = Smoother::new(0.8);
        let mut t = 0;
        let out = run(&mut s, &mut t, std::iter::repeat_n(16_000, 300), None);
        assert!(out.iter().all(|&x| x == FLOOR), "{:?}", &out[..5]);
        // Even with a refresh to snap to: at the floor it is not snapped.
        let out = run(&mut s, &mut t, std::iter::repeat_n(16_000, 100), Some(1e6 / 144.0));
        assert!(out.iter().all(|&x| x == FLOOR));
    }

    #[test]
    fn alternating_28_and_50_settles_near_the_80th_percentile() {
        let mut s = Smoother::new(0.8);
        let mut t = 0;
        let out = run(&mut s, &mut t, (0..300).map(|i| if i % 2 == 0 { 28_000 } else { 50_000 }), None);
        let tail = &out[out.len() - 60..];
        let (lo, hi) = (tail.iter().min().unwrap(), tail.iter().max().unwrap());
        assert!(*lo >= 49_000 && *hi <= 50_100, "{lo} {hi}");
        // A lower percentile is lower: the median of the two is the lower one.
        let mut m = Smoother::new(0.5);
        let mut t = 0;
        let out = run(&mut m, &mut t, (0..300).map(|i| if i % 2 == 0 { 28_000 } else { 50_000 }), None);
        let last = *out.last().unwrap();
        assert!((27_900..=50_100).contains(&last));
    }

    #[test]
    fn a_single_stall_does_not_move_the_target() {
        let mut s = Smoother::new(0.8);
        let mut t = 0;
        run(&mut s, &mut t, std::iter::repeat_n(16_000, 100), None);
        let out = run(&mut s, &mut t, std::iter::once(300_000).chain(std::iter::repeat_n(16_000, 40)), None);
        assert!(out.iter().all(|&x| x == FLOOR), "{:?}", out.iter().max());
    }

    #[test]
    fn rises_within_a_few_frames_of_the_percentile_and_falls_in_about_a_second() {
        let mut s = Smoother::new(0.8);
        let mut t = 0;
        run(&mut s, &mut t, std::iter::repeat_n(30_000, 60), None);
        // The costs jump to 50 ms: the target follows once a fifth of the window is long, then in a few frames.
        let up = run(&mut s, &mut t, std::iter::repeat_n(50_000, 20), None);
        let first_high = up.iter().position(|&x| x > 45_000).expect("it rose");
        assert!(first_high <= 12, "{first_high}");
        // Then steady 16 ms frames: the target holds for about 0.5 s and is down in under 2.
        let mut down = Vec::new();
        let mut since = 0u64;
        let mut held_until = None;
        let mut home = None;
        for _ in 0..400 {
            t += u64::from(FLOOR);
            since += u64::from(FLOOR);
            s.observe(t, 16_000);
            let x = s.target(t, FLOOR, None);
            if x < 45_000 && held_until.is_none() {
                held_until = Some(since);
            }
            if x == FLOOR && home.is_none() {
                home = Some(since);
            }
            down.push(x);
        }
        let (held, home) = (held_until.unwrap(), home.unwrap());
        assert!(held >= 500_000, "left 50 ms after only {held} us");
        assert!(home <= 2_000_000, "home after {home} us");
    }

    #[test]
    fn refresh_snapping_at_144_and_170_hz() {
        let hz144 = 1e6 / 144.0;
        let hz170 = 1e6 / 170.0;
        for (hz, want_28, want_50) in [(hz144, 5.0, 8.0), (hz170, 5.0, 9.0)] {
            for (cost, whole) in [(28_000u32, want_28), (50_000, want_50)] {
                let mut s = Smoother::new(0.8);
                let mut t = 0;
                let out = run(&mut s, &mut t, std::iter::repeat_n(cost, 120), Some(hz));
                let got = f64::from(*out.last().unwrap()) / hz;
                assert!((got - whole).abs() < 0.01, "{cost} at {hz}: {got} refreshes, wanted {whole}");
            }
        }
        // Without snapping the target is the percentile itself.
        let mut s = Smoother::new(0.8);
        let mut t = 0;
        let out = run(&mut s, &mut t, std::iter::repeat_n(28_000, 120), None);
        assert_eq!(*out.last().unwrap(), 28_000);
    }

    #[test]
    fn the_target_is_capped_and_never_below_the_floor() {
        let mut s = Smoother::new(0.8);
        let mut t = 0;
        let out = run(&mut s, &mut t, std::iter::repeat_n(2_000_000, 100), None);
        assert!(out.iter().all(|&x| x <= MOST_US));
        let mut s = Smoother::new(0.8);
        let mut t = 0;
        let out = run(&mut s, &mut t, std::iter::repeat_n(5_000, 100), None);
        assert!(out.iter().all(|&x| x >= FLOOR));
        // A floor above the cap is kept.
        assert_eq!(Smoother::new(0.8).target(0, 80_000, None), 80_000);
    }
}
