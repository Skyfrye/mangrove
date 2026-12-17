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
