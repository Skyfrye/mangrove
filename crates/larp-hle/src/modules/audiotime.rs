//! Audio command timing (`LARP_AUDIO_TIMING=1`, off) and the processor
//! count the audio thread pools are sized by (`LARP_AUDIO_LOGICAL_CAP=<n>`).
//!
//! After larp-more-better v0.5.0 `crates/larp-hle/src/modules/apu/workers.rs`
//! (cbcdac2, GPL-3.0-or-later): the same pool sizing cap and the same
//! per-window figures (jobs, longest wait in the queue, longest work, waits
//! and works of 5 ms or more), written over our decoder and DSP paths. The
//! pools themselves (`super::apu::workers`, `super::dsp::workers`, behind
//! `LARP_AUDIO_ASYNC=1`) were already ours. Kept for deciding whether the
//! threaded path should be on by default: a tester log with this on says
//! whether an Opus packet or a convolution block waited or ran long enough
//! to be heard (a 1024-frame block lasts 21.3 ms at 48 kHz).
//!
//! Without the threads (the default) "queue" is the time the title's thread
//! waited for the connection's lock and "work" the command itself, both on
//! the title's audio thread.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// `LARP_AUDIO_TIMING=1`.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !cfg!(test) && std::env::var("LARP_AUDIO_TIMING").is_ok_and(|v| v.trim() == "1"))
}

/// The logical processors the audio pools are sized by: the host's, or
/// fewer with `LARP_AUDIO_LOGICAL_CAP=<n>` (n > 0).
pub(crate) fn logical() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        let host = larp_gpu::cpus::logical();
        let cap = std::env::var("LARP_AUDIO_LOGICAL_CAP").ok();
        let n = capped(host, cap.as_deref());
        if cap.is_some() {
            tracing::info!(host, logical = n, "audio: thread pools sized for {n} logical processors (LARP_AUDIO_LOGICAL_CAP)");
        }
        n
    })
}

fn capped(host: usize, cap: Option<&str>) -> usize {
    match cap.and_then(|s| s.trim().parse::<usize>().ok()).filter(|&n| n > 0) {
        Some(n) => host.min(n),
        None => host,
    }
}

/// When the command was queued, if timing is on.
pub(crate) fn stamp() -> Option<Instant> {
    on().then(Instant::now)
}

#[derive(Clone, Copy)]
pub(crate) enum Path {
    /// An Opus command, run where it is queued.
    Opus,
    /// An Opus command on a decoder thread.
    OpusThread,
    /// A DSP block, run where it is submitted.
    Dsp,
    /// A DSP block on a DSP thread.
    DspThread,
}

const PATHS: [&str; 4] = ["opus", "opus-thread", "dsp", "dsp-thread"];
const INTERVAL: Duration = Duration::from_secs(5);
const REPORTS: u64 = 120;
const SLOW_US: u64 = 5_000;

#[derive(Default)]
struct Window {
    jobs: AtomicU64,
    max_queue_us: AtomicU64,
    max_work_us: AtomicU64,
    slow_queue: AtomicU64,
    slow_work: AtomicU64,
}

static WINDOWS: [Window; 4] = [const {
    Window {
        jobs: AtomicU64::new(0),
        max_queue_us: AtomicU64::new(0),
        max_work_us: AtomicU64::new(0),
        slow_queue: AtomicU64::new(0),
        slow_work: AtomicU64::new(0),
    }
}; 4];

/// Counts one command: queued at `sent`, started at `start`, done now.
pub(crate) fn record(path: Path, sent: Option<Instant>, start: Instant) {
    let Some(sent) = sent else { return };
    reporter();
    let done = Instant::now();
    let queue = start.saturating_duration_since(sent).as_micros() as u64;
    let work = done.saturating_duration_since(start).as_micros() as u64;
    let w = &WINDOWS[path as usize];
    w.jobs.fetch_add(1, Relaxed);
    w.max_queue_us.fetch_max(queue, Relaxed);
    w.max_work_us.fetch_max(work, Relaxed);
    w.slow_queue.fetch_add(u64::from(queue >= SLOW_US), Relaxed);
    w.slow_work.fetch_add(u64::from(work >= SLOW_US), Relaxed);
}

/// The thread that says each window's figures, every 5 s (at most 120 times).
fn reporter() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let started = std::thread::Builder::new().name("larp-audio-timing".into()).spawn(|| {
            for _ in 0..REPORTS {
                std::thread::sleep(INTERVAL);
                for (name, w) in PATHS.iter().zip(&WINDOWS) {
                    let jobs = w.jobs.swap(0, Relaxed);
                    if jobs == 0 {
                        continue;
                    }
                    tracing::info!(
                        path = *name,
                        jobs,
                        max_queue_us = w.max_queue_us.swap(0, Relaxed),
                        max_work_us = w.max_work_us.swap(0, Relaxed),
                        queue_ge_5ms = w.slow_queue.swap(0, Relaxed),
                        work_ge_5ms = w.slow_work.swap(0, Relaxed),
                        "audio timing: the last 5 s (LARP_AUDIO_TIMING=1)"
                    );
                }
            }
        });
        if let Err(e) = started {
            tracing::warn!(error = %e, "audio timing: no reporter thread");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cap_only_lowers_and_ignores_nonsense() {
        assert_eq!(capped(16, None), 16);
        assert_eq!(capped(16, Some(" 8 ")), 8);
        assert_eq!(capped(8, Some("16")), 8);
        for bad in ["", "0", "-1", "x"] {
            assert_eq!(capped(16, Some(bad)), 16);
        }
    }

    #[test]
    fn pool_sizes_with_the_cap_match_theirs() {
        // larp-more-better's table: Opus logical/4 in 1..=4, DSP logical/8 in 1..=2.
        for (logical, apu, dsp) in [(1, 1, 1), (7, 1, 1), (8, 2, 1), (12, 3, 1), (16, 4, 2), (64, 4, 2)] {
            assert_eq!(super::super::apu::threads_for(logical, 4, 4), apu);
            assert_eq!(super::super::apu::threads_for(logical, 8, 2), dsp);
        }
    }
}
