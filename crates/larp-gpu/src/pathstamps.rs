//! Study switch `LARP_PATH_STAMPS=1` (off unless set; nothing runs otherwise): when in the frame
//! the title's threads pass the points that hand a frame on, in microseconds after the present
//! before, so the chain that ends the processor's frame can be read off one line a bench stop.
//!
//! The points: the update thread's call of its game tick (`tick_call`, before the layer's pacing),
//! the tick's own start and end (`tick`, `tick_end`), its flip of the frame heaps (`flip`: the
//! render thread has let go of the frame before) and the end of the layer's work there
//! (`flip_done`), the render thread's run of the render phases (`phases`, `phases_end`: only with
//! the layer's recording threads) and its posting of the next frame's token (`token`: it begins a
//! frame), and the submit thread's present (`present`). A bench stop's hold opens a window
//! ([`begin`]) and its end writes the medians and the first events of the hold in order ([`end`]).

use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

#[derive(Clone, Copy)]
pub enum Point {
    TickCall,
    Tick,
    TickEnd,
    Flip,
    FlipDone,
    Phases,
    PhasesEnd,
    Token,
    Present,
    /// Derived: the flip less the last phase's end before it (the render thread's tail and the
    /// update thread's wake).
    FlipAfterPhase,
    /// Derived: the first phase's start after a token, less the token.
    PhaseAfterToken,
}

const NAMES: [&str; 11] =
    ["tick_call", "tick", "tick_end", "flip", "flip_done", "phases", "phases_end", "token", "present", "flip-last_phase_end", "first_phase-token"];
const RAW: usize = 120;

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_PATH_STAMPS").is_ok_and(|v| v.trim() == "1"))
}

static EPOCH: OnceLock<Instant> = OnceLock::new();
static LAST_PRESENT_US: AtomicU64 = AtomicU64::new(0);
static OPEN: AtomicBool = AtomicBool::new(false);

struct Seen {
    offsets: [Vec<u32>; 11],
    raw: Vec<(u8, u32, u64)>,
}
static SEEN: Mutex<Seen> = Mutex::new(Seen { offsets: [const { Vec::new() }; 11], raw: Vec::new() });

fn now_us() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// The calling thread passes `point`.
#[inline]
pub fn mark(point: Point) {
    if matches!(point, Point::Flip) {
        sides_flip();
    }
    if !on() {
        return;
    }
    let now = now_us();
    if OPEN.load(Relaxed) {
        let last = LAST_PRESENT_US.load(Relaxed);
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if last != 0 && now >= last && seen.offsets[point as usize].len() < 100_000 {
            seen.offsets[point as usize].push((now - last) as u32);
        }
        if seen.raw.len() < RAW {
            // SAFETY: no arguments.
            let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
            seen.raw.push((point as u8, thread, now));
        }
    }
    match point {
        Point::Present => LAST_PRESENT_US.store(now, Relaxed),
        Point::Token => TOKEN_US.store(now, Relaxed),
        Point::Flip => {
            let last = LAST_PHASE_END_US.load(Relaxed);
            if last != 0 && now >= last {
                derived(Point::FlipAfterPhase, now - last);
            }
        }
        _ => {}
    }
}

static LAST_PHASE_END_US: AtomicU64 = AtomicU64::new(0);
static TOKEN_US: AtomicU64 = AtomicU64::new(0);

fn derived(point: Point, us: u64) {
    if OPEN.load(Relaxed) && us < 1_000_000 {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        seen.offsets[point as usize].push(us as u32);
    }
}

/// A render phase (on any thread) begins.
#[inline]
pub fn phase_begins() {
    if !on() {
        return;
    }
    let token = TOKEN_US.swap(0, Relaxed);
    if token != 0 {
        derived(Point::PhaseAfterToken, now_us().saturating_sub(token));
    }
}

/// A render phase (on any thread) ends.
#[inline]
pub fn phase_ends() {
    if sides_on() {
        SIDES_PHASE_END_US.fetch_max(now_us(), Relaxed);
    }
    if !on() {
        return;
    }
    LAST_PHASE_END_US.fetch_max(now_us(), Relaxed);
}

/// A bench stop's hold begins.
pub fn begin() {
    if !on() {
        return;
    }
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    seen.offsets.iter_mut().for_each(Vec::clear);
    seen.raw.clear();
    OPEN.store(true, Relaxed);
}

/// The hold of stop `name` ends: one line of the medians (and 10th and 90th hundredths), one of
/// its first events in order (point, thread, ms after the first).
pub fn end(name: &str) {
    if !on() {
        return;
    }
    OPEN.store(false, Relaxed);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let mut line = String::new();
    for (i, v) in seen.offsets.iter_mut().enumerate() {
        if v.is_empty() {
            continue;
        }
        v.sort_unstable();
        let at = |q: usize| v[(v.len() - 1) * q / 100] as f64 / 1000.0;
        line.push_str(&format!(" {} {:.2} [{:.2}-{:.2}] n{};", NAMES[i], at(50), at(10), at(90), v.len()));
    }
    let t0 = seen.raw.first().map_or(0, |r| r.2);
    let raw: String = seen.raw.iter().map(|&(p, t, at)| format!(" {}@{}:{:.2}", NAMES[p as usize], t, (at - t0) as f64 / 1000.0)).collect();
    tracing::warn!("path stamps {name} (ms after the present before: median [10%-90%]):{line}");
    tracing::warn!("path events {name}:{raw}");
}

// Which side ends the frame, once a minute for every player (`LARP_FRAME_SIDES`, on; `=0` off).
//
// A frame of the processor is two chains side by side: the title's tick on its update thread, and
// the recording of the frame before. The flip waits for both. Where it follows the last recording
// job closely, the drawing side came last and only faster recording helps; where it comes later,
// the title's own logic did, and faster recording shows nothing.

/// The flip follows the last recording job by less than this where the drawing side came last: the
/// render thread's end and the update thread's wake take about 0.8 ms on a fast processor.
const SIDE_US: u64 = 1500;
/// Flips further apart than this are a pause or a loading screen, not a frame.
const SIDE_FRAME_US: u64 = 250_000;
const SIDE_LINE_US: u64 = 60_000_000;

fn sides_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_FRAME_SIDES").map_or(true, |v| v.trim() != "0"))
}

/// The end of the last recording job since the flip before; 0 where none ran.
static SIDES_PHASE_END_US: AtomicU64 = AtomicU64::new(0);

#[derive(Default, Debug, PartialEq)]
struct Sides {
    since_us: u64,
    flip_us: u64,
    frames: u64,
    title_last: u64,
    title_late_us: u64,
    drawing_gap_us: u64,
}

impl Sides {
    /// A flip at `now`, the last recording job over at `phase_end` (0: none since the flip before).
    /// Some: a minute is over, its line.
    fn flip(&mut self, now: u64, phase_end: u64) -> Option<String> {
        let before = std::mem::replace(&mut self.flip_us, now);
        if self.since_us == 0 {
            self.since_us = now;
            return None;
        }
        if phase_end != 0 && phase_end <= now && now.saturating_sub(before) < SIDE_FRAME_US {
            let gap = now - phase_end;
            self.frames += 1;
            if gap >= SIDE_US {
                self.title_last += 1;
                self.title_late_us += gap;
            } else {
                self.drawing_gap_us += gap;
            }
        }
        if now.saturating_sub(self.since_us) < SIDE_LINE_US {
            return None;
        }
        let done = std::mem::replace(self, Sides { since_us: now, flip_us: now, ..Sides::default() });
        if done.frames == 0 {
            return None;
        }
        let mean = |us: u64, n: u64| us as f64 / n.max(1) as f64 / 1000.0;
        let drawing = done.frames - done.title_last;
        Some(format!(
            "the frame's two sides, last {} s (LARP_FRAME_SIDES): {} frames; the title's logic came last in {:.0} % of them, {:.2} ms after \
             the last recording job; the drawing side in {:.0} %, the flip {:.2} ms after it",
            (now - done.since_us) / 1_000_000,
            done.frames,
            100.0 * done.title_last as f64 / done.frames as f64,
            mean(done.title_late_us, done.title_last),
            100.0 * drawing as f64 / done.frames as f64,
            mean(done.drawing_gap_us, drawing),
        ))
    }
}

fn sides_flip() {
    if !sides_on() {
        return;
    }
    static SIDES: Mutex<Option<Sides>> = Mutex::new(None);
    let phase_end = SIDES_PHASE_END_US.swap(0, Relaxed);
    let line = {
        let mut sides = SIDES.lock().unwrap_or_else(|e| e.into_inner());
        sides.get_or_insert_with(Sides::default).flip(now_us().max(1), phase_end)
    };
    if let Some(line) = line {
        tracing::info!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::Sides;

    #[test]
    fn the_minute_line_tells_the_two_sides_apart() {
        let mut s = Sides::default();
        assert_eq!(s.flip(1, 0), None);
        // 3,000 frames of 20 ms: every third has the title's logic 4 ms late, the others the flip
        // 0.5 ms after the last recording job.
        let mut line = None;
        for k in 1..=3000u64 {
            let now = 1 + k * 20_000;
            let gap = if k % 3 == 0 { 4000 } else { 500 };
            line = line.or(s.flip(now, now - gap));
        }
        assert_eq!(
            line.as_deref(),
            Some(
                "the frame's two sides, last 60 s (LARP_FRAME_SIDES): 3000 frames; the title's logic came last in 33 % of them, 4.00 ms \
                 after the last recording job; the drawing side in 67 %, the flip 0.50 ms after it"
            )
        );
        assert_eq!(s.frames, 0);
    }

    #[test]
    fn pauses_and_frames_without_recording_do_not_count() {
        let mut s = Sides::default();
        s.flip(1000, 0);
        s.flip(21_000, 0);
        s.flip(2_000_000, 1_999_000);
        assert_eq!(s.frames, 0);
        s.flip(2_020_000, 2_019_000);
        assert_eq!((s.frames, s.title_last), (1, 0));
        // A minute with nothing counted says nothing.
        let mut empty = Sides::default();
        empty.flip(1, 0);
        assert_eq!(empty.flip(70_000_000, 0), None);
    }
}
