//! Switches of the processor-time savings in the recording of draws of 12-23, and what they share.
//! Each leaves the picture as it is and is off unless its variable is `1`, `on`, `true` or `yes`
//! ([`crate::perf_flags::opt_in`]), read once; each has a study word (`crate::perfprobe::word`) that
//! turns it on in a running game, and the word `rc` turns all of them on together. Any draw may be
//! recorded with one on and the next with it off: what a saving relies on is written where it is
//! made.
//!
//! - `LARP_TEXTURE_SETTLED`, `ts` ([`TEXTURE_SETTLED`]): a streamed texture's view asks a list for
//!   nothing, so it is looked at once a list, not at every bind of its table (`crate::draw`
//!   `readable`);
//! - `LARP_COUNT_APART`, `ca` ([`COUNT_APART`]): the counts of the report lines added to by every
//!   recording thread at every draw are kept a line of memory apart for each thread ([`Apart`]);
//! - `LARP_WORDS_TOGETHER`, `wt` ([`WORDS_TOGETHER`]): the lists of a draw's tables go to scratch
//!   memory together when the host list is closed, not one by one (`crate::host::HostList`
//!   `put_words`);
//! - `LARP_JOBS_TOGETHER`, `jt` ([`JOBS_TOGETHER`]): so do the jobs of its mesh calls that are drawn
//!   with index data of ours (`crate::meshvs::feed` `OnList::write`), each written once, not twice;
//! - `LARP_RECORDS_AHEAD`, `ra` ([`RECORDS_AHEAD`]): a piece of deferred recording asks the records
//!   of a table into the cache some draws before the draw that reads them (`crate::list::defer`
//!   `ahead`);
//! - `LARP_VIEWS_AHEAD`, `va` ([`VIEWS_AHEAD`]): and then the views those records name (the same);
//! - `LARP_PIPELINES_AHEAD`, `pa` ([`PIPELINES_AHEAD`]): and what a bind reads of a pipeline (the
//!   same, `crate::pipeline::ask`);
//! - `LARP_CONSTANTS_ONCE`, `co` ([`CONSTANTS_ONCE`]): the constants of a table that lie outside the
//!   graphics heap are placed once a list, not at every draw that binds them (`crate::draw`
//!   `ConstantsOnce`).

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

/// One switch: its variable, its study word, and what it does (for the log).
pub(crate) struct Switch {
    var: &'static str,
    word: &'static str,
    label: &'static str,
    start: OnceLock<bool>,
    /// The probe the answer was found for, plus one, twice, and the answer; 0: not found yet.
    kept: AtomicU32,
}

impl Switch {
    const fn new(var: &'static str, word: &'static str, label: &'static str) -> Switch {
        Switch { var, word, label, start: OnceLock::new(), kept: AtomicU32::new(0) }
    }

    /// Whether it is on: by its variable, or by its word (or `rc`) in the current probe. Two loads;
    /// the words are looked up once a probe.
    #[inline]
    pub(crate) fn on(&self) -> bool {
        let probe = crate::perfprobe::epoch().wrapping_add(1) << 1;
        let kept = self.kept.load(Relaxed);
        if kept & !1 == probe { kept & 1 != 0 } else { self.look(probe) }
    }

    #[cold]
    fn look(&self, probe: u32) -> bool {
        let start = *self.start.get_or_init(|| {
            let on = crate::perf_flags::opt_in(std::env::var_os(self.var).as_deref());
            tracing::info!(on, "perf: {} ({}=1; off unless set; study word {}, or rc for all)", self.label, self.var, self.word);
            on
        });
        let on = start || crate::perfprobe::word(self.word) || crate::perfprobe::word("rc");
        // (Words set between the two looks belong to a later probe, which is looked up again.)
        self.kept.store(probe | u32::from(on), Relaxed);
        on
    }
}

pub(crate) static TEXTURE_SETTLED: Switch =
    Switch::new("LARP_TEXTURE_SETTLED", "ts", "streamed textures' views looked at once a list");

pub(crate) static COUNT_APART: Switch =
    Switch::new("LARP_COUNT_APART", "ca", "the report's counts of recording threads kept apart by thread");

pub(crate) static WORDS_TOGETHER: Switch =
    Switch::new("LARP_WORDS_TOGETHER", "wt", "the lists of draws' tables written to scratch memory together");

pub(crate) static JOBS_TOGETHER: Switch =
    Switch::new("LARP_JOBS_TOGETHER", "jt", "mesh calls' index data jobs written once, with their list's others");

pub(crate) static RECORDS_AHEAD: Switch =
    Switch::new("LARP_RECORDS_AHEAD", "ra", "pieces ask the records of tables into the cache some draws ahead");

pub(crate) static VIEWS_AHEAD: Switch =
    Switch::new("LARP_VIEWS_AHEAD", "va", "pieces ask the views tables name into the cache some draws ahead");

pub(crate) static PIPELINES_AHEAD: Switch =
    Switch::new("LARP_PIPELINES_AHEAD", "pa", "pieces ask what a bind reads of a pipeline into the cache some draws ahead");

pub(crate) static CONSTANTS_ONCE: Switch =
    Switch::new("LARP_CONSTANTS_ONCE", "co", "table constants outside the graphics heap placed once a list");

/// The lines of memory of the `count` values from `at` on asked into the cache. A hint only: nothing
/// is read, and any address will do.
#[inline]
pub(crate) fn ask<T>(at: *const T, count: usize) {
    #[cfg(target_arch = "x86_64")]
    {
        let end = (at as usize).saturating_add(count.saturating_mul(size_of::<T>()));
        let mut line = at as usize & !63;
        while line < end {
            // SAFETY: a prefetch reads nothing and faults on no address.
            unsafe { std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(line as *const i8) };
            line += 64;
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (at, count);
}

/// The places [`Apart`] keeps its counts at: more than the threads that record at once.
const PLACES: usize = 32;

#[repr(align(128))]
struct Place<const N: usize>([AtomicU64; N]);

/// `N` counts for a report line, added to by many threads at once. With [`COUNT_APART`] each thread
/// adds at a place of its own (threads past [`PLACES`] share one again), each on lines of memory of
/// its own: a count all recording threads write is a line that goes from core to core at every
/// draw, and each add waits for it. The report reads all places, so a count made either way is in
/// the next line, once.
pub(crate) struct Apart<const N: usize>([Place<N>; PLACES]);

impl<const N: usize> Apart<N> {
    pub(crate) const fn new() -> Self {
        Apart([const { Place([const { AtomicU64::new(0) }; N]) }; PLACES])
    }

    /// `n` more of count `i`.
    #[inline]
    pub(crate) fn add(&self, i: usize, n: u64) {
        if !COUNT_APART.on() {
            self.0[0].0[i].fetch_add(n, Relaxed);
        } else if n != 0 {
            self.0[place()].0[i].fetch_add(n, Relaxed);
        }
    }

    /// Count `i` since the last take.
    pub(crate) fn take(&self, i: usize) -> u64 {
        self.0.iter().map(|p| p.0[i].swap(0, Relaxed)).sum()
    }

    /// Count `i` since the start (or the last take).
    pub(crate) fn read(&self, i: usize) -> u64 {
        self.0.iter().map(|p| p.0[i].load(Relaxed)).sum()
    }
}

/// The calling thread's place in every [`Apart`], given out in turn.
#[inline]
fn place() -> usize {
    thread_local! {
        /// The place, plus one; 0: none given yet.
        static MINE: Cell<usize> = const { Cell::new(0) };
    }
    #[cold]
    fn first(mine: &Cell<usize>) -> usize {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let at = NEXT.fetch_add(1, Relaxed) as usize % PLACES;
        mine.set(at + 1);
        at
    }
    MINE.with(|mine| match mine.get() {
        0 => first(mine),
        at => at - 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Counts made by many threads, at the common place and at their own, are all in one take, once.
    #[test]
    fn counts_kept_apart_are_all_taken_once() {
        static COUNTS: Apart<3> = Apart::new();
        const THREADS: u64 = 2 * PLACES as u64 + 3;
        std::thread::scope(|s| {
            for _ in 0..THREADS {
                s.spawn(|| {
                    for _ in 0..100 {
                        COUNTS.0[0].0[0].fetch_add(1, Relaxed);
                        COUNTS.0[place()].0[0].fetch_add(1, Relaxed);
                        COUNTS.0[place()].0[2].fetch_add(5, Relaxed);
                    }
                });
            }
        });
        COUNTS.add(1, 7);
        assert_eq!([0, 1, 2].map(|i| COUNTS.read(i)), [200 * THREADS, 7, 500 * THREADS]);
        assert_eq!([0, 1, 2].map(|i| COUNTS.take(i)), [200 * THREADS, 7, 500 * THREADS]);
        assert_eq!([0, 1, 2].map(|i| COUNTS.take(i)), [0; 3]);
    }

    #[test]
    fn a_thread_keeps_its_place_and_places_are_lines_of_their_own() {
        let mine = place();
        assert!(mine < PLACES);
        assert_eq!(place(), mine);
        let other = std::thread::spawn(place).join().unwrap();
        assert!(other < PLACES);
        assert_eq!(std::mem::size_of::<Place<1>>(), 128);
        assert_eq!(std::mem::align_of::<Apart<15>>(), 128);
    }

    /// Before and after of a dozen words put into write-combining memory with locks after each
    /// (`LARP_WORDS_TOGETHER`; upload memory here, the card's own is further away).
    #[test]
    #[ignore = "a timing, not a check"]
    fn timing_of_words_put_one_by_one_and_together() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, PAGE_WRITECOMBINE, VirtualAlloc, VirtualFree,
        };
        const BYTES: usize = 1 << 20;
        const PUTS: usize = 400_000;
        for (kind, protect) in [("cached", PAGE_READWRITE), ("write-combining", PAGE_READWRITE | PAGE_WRITECOMBINE)] {
            // SAFETY: a fresh allocation, let go below.
            let memory = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_RESERVE | MEM_COMMIT, protect) }.cast::<u32>();
            assert!(!memory.is_null());
            let lock = std::sync::Mutex::new(0u64);
            let words = [5u32; 12];
            let between = |k: usize| {
                for _ in 0..3 {
                    *lock.lock().unwrap() += k as u64;
                }
            };
            let from = std::time::Instant::now();
            for i in 0..PUTS {
                // SAFETY: inside the allocation.
                unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), memory.add(i * 64 % (BYTES / 4)), words.len()) };
                between(i);
            }
            let apart = from.elapsed();
            let mut kept: Vec<u32> = Vec::with_capacity(512);
            let from = std::time::Instant::now();
            for i in 0..PUTS {
                kept.extend_from_slice(&words);
                kept.resize(kept.len().next_multiple_of(16), 0);
                if kept.len() == 512 {
                    // SAFETY: as above.
                    unsafe { std::ptr::copy_nonoverlapping(kept.as_ptr(), memory.add(i / 32 * 512 % (BYTES / 4)), 512) };
                    kept.clear();
                }
                between(i);
            }
            let together = from.elapsed();
            let ns = |t: std::time::Duration| t.as_nanos() as f64 / PUTS as f64;
            println!("{kind:16}: {:6.1} ns a put one by one, {:6.1} ns together", ns(apart), ns(together));
            // SAFETY: allocated above.
            assert_ne!(unsafe { VirtualFree(memory.cast(), 0, MEM_RELEASE) }, 0);
        }
    }

    /// Before and after of one count that every recording thread adds to (`--ignored --nocapture`).
    #[test]
    #[ignore = "a timing, not a check"]
    fn timing_of_a_count_all_threads_add_to() {
        static COUNTS: Apart<2> = Apart::new();
        const EACH: u64 = 2_000_000;
        for threads in [1u64, 4, 8, 12] {
            for apart in [false, true] {
                let ns = std::thread::scope(|s| {
                    let runs: Vec<_> = (0..threads)
                        .map(|_| {
                            s.spawn(move || {
                                let at = if apart { place() } else { 0 };
                                let from = std::time::Instant::now();
                                for i in 0..EACH {
                                    COUNTS.0[at].0[0].fetch_add(1, Relaxed);
                                    // (what a draw does between two counts, much shortened)
                                    for k in 0..40u64 {
                                        std::hint::black_box(i ^ k);
                                    }
                                }
                                from.elapsed().as_nanos() as f64 / EACH as f64
                            })
                        })
                        .collect();
                    runs.into_iter().map(|r| r.join().unwrap()).sum::<f64>() / threads as f64
                });
                println!("{threads:2} threads, apart {apart:5}: {ns:6.1} ns a count of thread time");
            }
        }
        assert_eq!(COUNTS.take(0), 2 * EACH * (1 + 4 + 8 + 12));
    }
}
