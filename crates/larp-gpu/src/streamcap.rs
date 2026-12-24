//! `LARP_DSTORAGE_FRAME_MS=<n>` (off by default): the DirectStorage workers
//! start no new request once they have run n ms of processor time since the
//! last present. It holds only in the world (loads and menus run free), ends
//! at the next present, and never keeps a read waiting more than 50 ms: a
//! burst is spread over frames, streaming does not fall behind it. (Without
//! those two the drive's reads waited up to 3 s and the title said it could
//! not save.) `0` holds nothing and only counts. `LARP_DSTORAGE_FRAME_AB=<seconds>`: the cap on and off by turns of
//! that length, for a measurement in one start. Frame times and the reads'
//! waits are logged by turn every 30 s.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

struct Settings {
    ms: f64,
    turn_s: u64,
    since: Instant,
    tsc: u64,
}

fn settings() -> Option<&'static Settings> {
    static SETTINGS: OnceLock<Option<Settings>> = OnceLock::new();
    SETTINGS
        .get_or_init(|| {
            let ms: f64 = std::env::var("LARP_DSTORAGE_FRAME_MS").ok()?.trim().parse().ok()?;
            let turn_s = std::env::var("LARP_DSTORAGE_FRAME_AB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
            tracing::info!(ms, turn_s, "dstorage: a frame's processor time for the workers (LARP_DSTORAGE_FRAME_MS)");
            Some(Settings { ms: ms.max(0.0), turn_s, since: Instant::now(), tsc: rdtsc() })
        })
        .as_ref()
}

pub fn on() -> bool {
    settings().is_some()
}

#[link(name = "kernel32")]
unsafe extern "system" {
    safe fn GetCurrentThread() -> windows_sys::Win32::Foundation::HANDLE;
    fn QueryThreadCycleTime(thread: windows_sys::Win32::Foundation::HANDLE, cycles: *mut u64) -> i32;
}

/// The calling thread's cycle count.
pub fn cycles() -> u64 {
    let mut c = 0u64;
    // SAFETY: the pseudo handle of this thread and a local.
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut c) };
    c
}

fn rdtsc() -> u64 {
    // SAFETY: a plain instruction.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// Cycles a millisecond; 0 in the first second.
fn per_ms(s: &Settings) -> f64 {
    let secs = s.since.elapsed().as_secs_f64();
    if secs < 1.0 { 0.0 } else { (rdtsc() - s.tsc) as f64 / secs / 1e3 }
}

/// Cycles the workers ran since the last present.
static USED: AtomicU64 = AtomicU64::new(0);
/// The last present, in microseconds since [`Settings::since`].
static PRESENT_US: AtomicU64 = AtomicU64::new(0);
/// Whether the last frame was the world's (1,000 draws or more).
static IN_WORLD: AtomicU64 = AtomicU64::new(0);
/// The title's draws at the last present.
static DRAWS: AtomicU64 = AtomicU64::new(0);
/// Whether the cap holds now (the turn).
static CAPPED: AtomicU64 = AtomicU64::new(1);

/// Whether a worker is to start nothing now; `oldest` is how long the
/// longest-waiting queued read has waited.
pub fn hold(oldest: std::time::Duration) -> bool {
    let Some(s) = settings() else { return false };
    if s.ms <= 0.0 || CAPPED.load(Relaxed) == 0 || IN_WORLD.load(Relaxed) == 0 || oldest.as_millis() >= 50 {
        return false;
    }
    let budget = s.ms * per_ms(s);
    budget > 0.0
        && USED.load(Relaxed) as f64 >= budget
        && (s.since.elapsed().as_micros() as u64).saturating_sub(PRESENT_US.load(Relaxed)) < 100_000
}

#[derive(Default, Clone, Copy)]
struct Turn {
    reads: u64,
    bytes: u64,
    cycles: u64,
    wait_us: u64,
    wait_max_us: u64,
    waited_100: u64,
}

/// Frame times in steps of half a millisecond, the last step all longer.
const STEPS: usize = 401;

struct Frames {
    turns: [Turn; 2],
    frames: [[u32; STEPS]; 2],
    flipped: Option<Instant>,
    said: Option<Instant>,
}

static BOOK: Mutex<Frames> = Mutex::new(Frames { turns: [Turn { reads: 0, bytes: 0, cycles: 0, wait_us: 0, wait_max_us: 0, waited_100: 0 }; 2], frames: [[0; STEPS]; 2], flipped: None, said: None });

fn book() -> std::sync::MutexGuard<'static, Frames> {
    BOOK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A worker ran `ran` cycles on a read of `bytes` that had waited `wait_us`
/// since it was enqueued.
pub fn read(ran: u64, bytes: u64, wait_us: u64) {
    if settings().is_none() {
        return;
    }
    USED.fetch_add(ran, Relaxed);
    let mut b = book();
    let t = &mut b.turns[CAPPED.load(Relaxed) as usize];
    t.reads += 1;
    t.bytes += bytes;
    t.cycles += ran;
    t.wait_us += wait_us;
    t.wait_max_us = t.wait_max_us.max(wait_us);
    t.waited_100 += u64::from(wait_us >= 100_000);
}

/// A present ended a frame of `us`.
pub(crate) fn frame(us: u32) {
    let Some(s) = settings() else { return };
    USED.store(0, Relaxed);
    let draws = crate::frame::draws();
    IN_WORLD.store(u64::from(draws.saturating_sub(DRAWS.swap(draws, Relaxed)) >= 1000), Relaxed);
    PRESENT_US.store(s.since.elapsed().as_micros() as u64, Relaxed);
    let mut b = book();
    let now = Instant::now();
    let turn = CAPPED.load(Relaxed) as usize;
    // Loads and menus' stalls of a second or more are not frames.
    if us != 0 && us < 1_000_000 {
        b.frames[turn][(us as usize / 500).min(STEPS - 1)] += 1;
    }
    if s.turn_s > 0 && now.duration_since(*b.flipped.get_or_insert(now)).as_secs() >= s.turn_s {
        b.flipped = Some(now);
        CAPPED.fetch_xor(1, Relaxed);
    }
    if now.duration_since(*b.said.get_or_insert(now)).as_secs() < 30 {
        return;
    }
    b.said = Some(now);
    let hz_ms = per_ms(s).max(1.0);
    for (turn, name) in [(1, "capped"), (0, "free")] {
        let f = &b.frames[turn];
        let n: u64 = f.iter().map(|&c| u64::from(c)).sum();
        if n == 0 {
            continue;
        }
        let over = |ms: usize| f[ms * 2..].iter().map(|&c| u64::from(c)).sum::<u64>();
        let at = |q: f64| {
            let want = (n as f64 * q).ceil() as u64;
            let mut seen = 0u64;
            f.iter().position(|&c| {
                seen += u64::from(c);
                seen >= want
            })
            .map_or(0.0, |i| (i + 1) as f64 / 2.0)
        };
        let t = b.turns[turn];
        tracing::info!(
            "dstorage frame cap, {name} turns since the start: {n} frames, p50 {:.1} ms, p99 {:.1} ms, p99.9 {:.1} ms, {} over 40 ms, {} over 50 ms; {} reads, {:.0} MB, {:.2} ms of processor a frame; a read waited {:.2} ms on average, {:.0} ms at most, {} waited 100 ms or more",
            at(0.5),
            at(0.99),
            at(0.999),
            over(40),
            over(50),
            t.reads,
            t.bytes as f64 / 1048576.0,
            t.cycles as f64 / hz_ms / n as f64,
            t.wait_us as f64 / 1e3 / t.reads.max(1) as f64,
            t.wait_max_us as f64 / 1e3,
            t.waited_100,
        );
    }
}
