//! The layer's side of the bench mode (`LARP_BENCH`, `larp_hle::bench`): the times between
//! presents inside a window the bench opens and closes (one stop's hold), taken where the frame
//! meter counts a present, and labelled captures of a few consecutive presented frames.
//!
//! In bench mode the capture folder is `LARP_CAPTURE` or else `LARP_BENCH_DIR`; the capture
//! folder's `now` file and the power-of-two frames are left out there (timed captures would
//! fall on different stops from run to run and cost the submit thread time inside a hold), so
//! only the bench's own bursts are saved, as `bench-<label>-<i>.png`.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Frames a bench burst saves.
pub const BURST_FRAMES: u64 = 3;

/// `LARP_BENCH` is set (to anything but empty or `0`).
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_BENCH").is_ok_and(|v| !v.trim().is_empty() && v.trim() != "0"))
}

static OPEN: AtomicBool = AtomicBool::new(false);
static TIMES: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Opens a window: from now on each present's time since the one before is kept.
pub fn begin() {
    TIMES.lock().unwrap_or_else(|e| e.into_inner()).clear();
    OPEN.store(true, Ordering::Release);
    // (Nothing with `LARP_DRAINDIET` unset.)
    crate::draindiet::trace::stop_begins();
}

/// What the replay of the drain diet's trace file at `path`, or of every
/// `.trace` file in the folder at `path`, says (`LARP_DRAINDIET_TRACE`):
/// the counts as traced and under each what-if. Reads files and nothing
/// else.
pub fn drain_replay(path: &std::path::Path) -> std::io::Result<String> {
    crate::draindiet::trace::replay_path(path)
}

/// Closes the window and hands its times between presents (microseconds, in order).
pub fn end() -> Vec<u32> {
    OPEN.store(false, Ordering::Release);
    std::mem::take(&mut *TIMES.lock().unwrap_or_else(|e| e.into_inner()))
}

/// When the last present inside an open window was (`clock_us`).
static PRESENT_AT: AtomicU64 = AtomicU64::new(0);

fn clock_us() -> u64 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

/// Microseconds since the last present counted inside a window (`LARP_CPUWALL`'s sampler).
pub fn since_present_us() -> u64 {
    clock_us().saturating_sub(PRESENT_AT.load(Ordering::Relaxed))
}

/// At a counted present: `us` since the present before.
pub(crate) fn presented(us: u32) {
    if OPEN.load(Ordering::Acquire) {
        PRESENT_AT.store(clock_us(), Ordering::Relaxed);
        TIMES.lock().unwrap_or_else(|e| e.into_inner()).push(us);
    }
}

/// The first frame of the current burst (`u64::MAX` none), its length and its label.
static BURST_AT: AtomicU64 = AtomicU64::new(u64::MAX);
static BURST_LEN: AtomicU64 = AtomicU64::new(BURST_FRAMES);
static BURST_LABEL: Mutex<String> = Mutex::new(String::new());

/// Saves the next [`BURST_FRAMES`] presented frames from the next but one present on as
/// `bench-<label>-<i>.png`; returns the first frame's number, `None` without a capture folder.
pub fn burst(label: &str) -> Option<u64> {
    burst_of(label, BURST_FRAMES)
}

/// As [`burst`], of `frames` presented frames (a flight saved whole: `bench-<label>-<i>.png`, `i`
/// from 0, four digits).
pub fn burst_of(label: &str, frames: u64) -> Option<u64> {
    let folder = crate::capture::folder()?;
    // The pictures are saved into it as they are; it may not be there yet.
    let _ = std::fs::create_dir_all(folder);
    let first = crate::queue::presented() + 2;
    *BURST_LABEL.lock().unwrap_or_else(|e| e.into_inner()) = label.to_owned();
    BURST_LEN.store(frames.max(1), Ordering::Release);
    BURST_AT.store(first, Ordering::Release);
    Some(first)
}

/// Frames presented so far.
pub fn presented_frames() -> u64 {
    crate::queue::presented()
}

/// Whether frame `n` is in the current burst.
pub(crate) fn in_burst(n: u64) -> bool {
    let at = BURST_AT.load(Ordering::Acquire);
    at != u64::MAX && n >= at && n - at < BURST_LEN.load(Ordering::Acquire)
}

/// The file name (without `.png`) frame `n` is saved under, if it is in the current burst: the
/// index as it always was in a 3-frame burst, four digits in a longer one (they sort).
pub(crate) fn burst_name(n: u64) -> Option<String> {
    let at = BURST_AT.load(Ordering::Acquire);
    let long = BURST_LEN.load(Ordering::Acquire) > BURST_FRAMES;
    in_burst(n).then(|| name_of(&BURST_LABEL.lock().unwrap_or_else(|e| e.into_inner()), n - at, long))
}

fn name_of(label: &str, i: u64, long: bool) -> String {
    if long { format!("bench-{label}-{i:04}") } else { format!("bench-{label}-{i}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_keeps_times_only_while_open() {
        presented(5);
        begin();
        presented(10);
        presented(20);
        assert_eq!(end(), vec![10, 20]);
        presented(30);
        assert!(end().is_empty());
    }

    #[test]
    fn long_bursts_number_their_frames_to_sort() {
        assert_eq!(name_of("street", 2, false), "bench-street-2");
        assert_eq!(name_of("cap", 7, true), "bench-cap-0007");
    }
}
