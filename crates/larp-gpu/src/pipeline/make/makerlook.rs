//! What a thread of the title's that waits for a pipeline waits for: the worker that makes it
//! running, or that worker standing without a processor (weak PCs, 12-23: 5 of 41 long frames of
//! an 8-thread tester were such waits, 33 to 135 ms each, and no log said which of the two).
//!
//! Counted for every wait of 5 ms or more: the wait, the part in which the worker that makes the
//! pipeline used a processor (its cycles over the time stamp counter's), and the part before any
//! worker had it. Said once a minute with the other pipeline lines.
//!
//! `LARP_PIPELINE_WAIT_PRIORITY=1` or `2` (off by default): the worker a thread really stands for
//! goes to that priority, not to normal as [`super::make`]'s boost of a first ask gives, also when
//! it took the pipeline after the ask; at its next pipeline it sets its own again.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryThreadCycleTime(thread: windows_sys::Win32::Foundation::HANDLE, cycles: *mut u64) -> i32;
}

/// Waits of 5 ms or more; those with no worker found; their µs in all, before a worker had the
/// pipeline, with that worker running, with it standing; the longest standing part of one.
static LOOKED: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
/// Workers raised by `LARP_PIPELINE_WAIT_PRIORITY`.
static RAISED: AtomicU64 = AtomicU64::new(0);

/// How often a wait looks for the worker until it has found one.
const LOOK_EVERY: Duration = Duration::from_millis(2);
/// Shorter waits are not counted.
const LEAST: Duration = Duration::from_millis(5);

fn raise_to() -> i32 {
    static TO: OnceLock<i32> = OnceLock::new();
    *TO.get_or_init(|| {
        let to = parse(std::env::var("LARP_PIPELINE_WAIT_PRIORITY").ok().as_deref());
        if to > 0 {
            tracing::info!(to, "LARP_PIPELINE_WAIT_PRIORITY: a worker a thread of the title's stands for goes to this priority");
        }
        to
    })
}

fn parse(v: Option<&str>) -> i32 {
    v.and_then(|v| v.trim().parse::<i32>().ok()).unwrap_or(0).clamp(0, 2)
}

/// One wait being looked at.
pub(super) struct Look {
    began: Instant,
    /// The worker's handle, its cycles and the counter when it was found, and the wait until then.
    worker: Option<(usize, u64, u64, Duration)>,
}

fn cycles_of(handle: usize) -> u64 {
    let mut c = 0u64;
    // SAFETY: a worker's own real handle, never closed, and a local.
    unsafe { QueryThreadCycleTime(handle as _, &mut c) };
    c
}

fn tsc() -> u64 {
    // SAFETY: every x86-64 processor has the counter.
    #[allow(unused_unsafe)]
    unsafe {
        core::arch::x86_64::_rdtsc()
    }
}

impl Look {
    pub(super) fn new() -> Look {
        Look { began: Instant::now(), worker: None }
    }

    /// Before each sleep, with no lock held: asks `maker` for the worker's handle until there is
    /// one, and raises it if asked to.
    pub(super) fn find(&mut self, maker: impl FnOnce() -> Option<usize>) {
        if self.worker.is_some() {
            return;
        }
        let Some(handle) = maker() else { return };
        self.worker = Some((handle, cycles_of(handle), tsc(), self.began.elapsed()));
        if raise_to() > 0 {
            // SAFETY: as in `cycles_of`.
            unsafe { windows_sys::Win32::System::Threading::SetThreadPriority(handle as _, raise_to()) };
            RAISED.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The longest the next sleep may be: `most`, or less while no worker is found.
    pub(super) fn sleep(&self, most: Duration) -> Duration {
        if self.worker.is_some() { most } else { most.min(LOOK_EVERY) }
    }

    /// The wait is over.
    pub(super) fn end(self) {
        let waited = self.began.elapsed();
        if waited < LEAST {
            return;
        }
        let us = |d: Duration| d.as_micros() as u64;
        LOOKED[0].fetch_add(1, Ordering::Relaxed);
        LOOKED[2].fetch_add(us(waited), Ordering::Relaxed);
        let Some((handle, cycles, then, before)) = self.worker else {
            LOOKED[1].fetch_add(1, Ordering::Relaxed);
            LOOKED[3].fetch_add(us(waited), Ordering::Relaxed);
            return;
        };
        let with = us(waited.saturating_sub(before));
        let ran = ran_of(with, cycles_of(handle).saturating_sub(cycles), tsc().saturating_sub(then));
        LOOKED[3].fetch_add(us(before), Ordering::Relaxed);
        LOOKED[4].fetch_add(ran, Ordering::Relaxed);
        LOOKED[5].fetch_add(with - ran, Ordering::Relaxed);
        LOOKED[6].fetch_max(with - ran, Ordering::Relaxed);
    }
}

/// The part of `us` in which a thread that used `cycles` of the counter's `span` ran.
fn ran_of(us: u64, cycles: u64, span: u64) -> u64 {
    ((us as f64 * cycles as f64 / span.max(1) as f64) as u64).min(us)
}

/// Said once a minute, if there was such a wait.
pub(super) fn say() {
    let n = |i: usize| LOOKED[i].load(Ordering::Relaxed);
    if n(0) == 0 {
        return;
    }
    let ms = |i: usize| n(i) / 1000;
    tracing::info!(
        "pipelines: waits of 5 ms or more for a worker's pipeline since the start: {} ({} without a worker), {} ms in all: \
         {} ms before a worker had it, {} ms with that worker running, {} ms with it standing (for a processor, a lock or the \
         driver's own threads), the longest standing {} ms; {} workers raised (LARP_PIPELINE_WAIT_PRIORITY)",
        n(0),
        n(1),
        ms(2),
        ms(3),
        ms(4),
        ms(5),
        ms(6),
        RAISED.load(Ordering::Relaxed)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_running_part_is_the_share_of_the_counter() {
        assert_eq!(ran_of(1000, 50, 100), 500);
        assert_eq!(ran_of(1000, 0, 100), 0);
        // A processor above the counter's rate: never more than the wait.
        assert_eq!(ran_of(1000, 130, 100), 1000);
        assert_eq!(ran_of(1000, 0, 0), 0);
    }

    #[test]
    fn the_priority_is_off_unless_asked_for() {
        assert_eq!(parse(None), 0);
        assert_eq!(parse(Some("2")), 2);
        assert_eq!(parse(Some("15")), 2);
        assert_eq!(parse(Some("-1")), 0);
        assert_eq!(parse(Some("x")), 0);
    }

    #[test]
    fn a_wait_looks_often_only_until_it_has_its_worker() {
        let mut look = Look::new();
        assert_eq!(look.sleep(Duration::from_secs(1)), LOOK_EVERY);
        assert_eq!(look.sleep(Duration::from_micros(10)), Duration::from_micros(10));
        look.find(|| None);
        assert!(look.worker.is_none());
        look.worker = Some((0, 0, 0, Duration::ZERO));
        look.find(|| panic!("asked again"));
        assert_eq!(look.sleep(Duration::from_secs(1)), Duration::from_secs(1));
    }
}
