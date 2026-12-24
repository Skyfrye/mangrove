//! The frame's heap pass on a thread of its own (`LARP_HEAP_PASS_HELPER=1`,
//! off).
//!
//! Once a frame the first list that runs a shader picking buffers from the
//! view heap by index runs the heap pass (`draw::State::heap_buffers`): the
//! views named since the last pass are made and some 6,000 host copies are
//! asked to be refreshed at the list's submission, 1.2 to 1.9 ms on the
//! thread that records the list, 55 to 120 ms at a camera cut. With the
//! switch on that thread hands the pass to the one thread here and goes on
//! recording, as the frame's other lists already do
//! (`LARP_HEAP_PASS_SIBLINGS`).
//!
//! What stands:
//! - One pass a frame, and the overtaken rule: the pass's gate
//!   (`draw::HeapPassGate`) is taken by the recording thread before the
//!   hand-over and goes with the pass.
//! - The list the pass asks its refreshes of is not closed, emptied or moved
//!   before the pass has recorded them: its close and its clearing wait
//!   ([`wait_list`]).
//! - No submission of the title's begins before a pass handed over has
//!   recorded its refreshes ([`wait_for`]), unless `LARP_HEAP_PASS_LISTS`
//!   lets it by.
//! - A pass never waits behind another here: with the helper busy (a camera
//!   cut's long pass) the recording thread runs its pass itself, as with the
//!   switch off, and so takes the busy path it took before.
//!
//! - Who waits for a pass the helper has not begun runs it itself
//!   (`LARP_HEAP_PASS_STEAL=1`, [`steals`]).
//! - A submission none of whose lists picks buffers by an index goes on
//!   beside the pass (`LARP_HEAP_PASS_LISTS=1`, [`by_lists`]).
//!
//! What changes with the switch on: the pass's refreshes stand in the list
//! where the helper pushed them, later than the draw that asked for the
//! pass; every step of a list runs before the list's commands do.

use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

/// A pass handed over: what the helper runs.
type Job = Box<dyn FnOnce() + Send + 'static>;

/// `LARP_HEAP_PASS_HELPER=1`: read once, said once when on.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = asked(std::env::var("LARP_HEAP_PASS_HELPER").ok().as_deref());
        if on {
            tracing::info!(
                "LARP_HEAP_PASS_HELPER=1: the frame's heap pass runs on a thread of its own; the list that asked for it \
                 goes on recording and waits for it at its close, a submission waits for it at its start"
            );
        }
        on
    })
}

/// Whether the variable's value turns the switch on: `1` alone.
fn asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// `LARP_HEAP_PASS_STEAL=1` (off; the study word `st`): a list's close or a
/// submission that waits for a pass the helper has not begun takes it and
/// runs it there and then.
///
/// Why: on a PC whose processors are all busy the helper is woken late, and
/// the list that handed the pass over is often at its close by then (12-23,
/// 8 threads: closes waited 4.1 ms for passes of 3.4). Nothing is run twice
/// or out of its order: the pass is taken under the lock the helper takes
/// it under. It can hold up nobody who did not wait already: what the pass
/// locks, its waiter cannot be holding, or the wait itself would never end.
/// A thread below the helper's priority leaves the pass to it
/// ([`Helper::may_take`]).
fn steals() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = asked(std::env::var("LARP_HEAP_PASS_STEAL").ok().as_deref());
        if on {
            tracing::info!("LARP_HEAP_PASS_STEAL=1: who waits for a heap pass its helper has not begun runs it itself");
        }
        on
    }) || crate::perfprobe::word("st")
}

/// `LARP_HEAP_PASS_LISTS=1` (off; the study word `sb`): a submission waits
/// for the pass only if one of its lists picks buffers from the view heap by
/// an index (`HostList::picks`).
///
/// Why: the pass is handed over while the title's submit thread sends lists
/// recorded earlier, and that submission waited for nearly all of it (12-23:
/// 3.4 to 4.0 ms in two of three frames of a drive, 12.7 ms a frame on a PC
/// with a GTX 1660 Ti). What the pass makes ready, the views of slots written
/// since the last one and its list's refreshes, only lists read that pick by
/// an index: the pass's own list, which waits at its close as well, and the
/// frame's others that found the pass claimed; both are marked before the
/// pass can be seen claimed. For every other submission this is how it was
/// while the pass ran on the thread that records its list.
fn by_lists() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = asked(std::env::var("LARP_HEAP_PASS_LISTS").ok().as_deref());
        if on {
            tracing::info!("LARP_HEAP_PASS_LISTS=1: a submission waits for the heap pass only if a list of it picks buffers by an index");
        }
        on
    }) || crate::perfprobe::word("sb")
}

#[derive(Default)]
struct Slots {
    /// The pass handed over and not yet begun: its list, the work.
    queued: Option<(usize, Job)>,
    /// The list of the pass that runs now.
    running: Option<usize>,
    /// Whether the helper's thread was started.
    started: bool,
}

impl Slots {
    fn busy(&self) -> bool {
        self.queued.is_some() || self.running.is_some()
    }

    fn has(&self, list: usize) -> bool {
        self.running == Some(list) || self.queued.as_ref().is_some_and(|q| q.0 == list)
    }
}

/// Places of [`Helper::counts`].
const HANDED: usize = 0;
const INLINE: usize = 1;
const LIST_WAITS: usize = 2;
const LIST_WAIT_US: usize = 3;
const ALL_WAITS: usize = 4;
const ALL_WAIT_US: usize = 5;
const RUN_US: usize = 6;
const TAKEN: usize = 7;
const LET_BY: usize = 8;
const TAKEN_US: usize = 9;

/// One thread that runs one pass at a time.
pub(crate) struct Helper {
    slots: Mutex<Slots>,
    /// A pass was handed over (the helper's thread), or one ended (the
    /// waiters).
    changed: Condvar,
    /// Passes handed over and not ended: 0 is the waiters' way out with no
    /// lock taken, the only one taken with the switch off.
    pending: AtomicUsize,
    /// Passes handed over, passes their own thread ran because the helper
    /// was busy, list waits and their microseconds, submission waits and
    /// theirs, the microseconds in passes, passes their waiters took,
    /// submissions that went on beside a pass, the microseconds in passes
    /// their waiters took. A wait counts the time asleep alone.
    counts: [AtomicU64; 10],
    /// The priority of the helper's thread, once it runs.
    priority: AtomicI32,
}

thread_local! {
    /// Whether this is a helper's thread.
    static HELPER_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the calling thread is a helper's: a pass run there shares its
/// list with the thread that records it (`draw::heap_refresh`).
pub(crate) fn on_helper() -> bool {
    HELPER_THREAD.with(|h| h.get())
}

/// The calling thread's priority.
fn priority_here() -> i32 {
    // SAFETY: the calling thread's own handle.
    unsafe {
        windows_sys::Win32::System::Threading::GetThreadPriority(windows_sys::Win32::System::Threading::GetCurrentThread())
    }
}

impl Helper {
    pub(crate) fn new() -> Arc<Helper> {
        Arc::new(Helper {
            slots: Mutex::new(Slots::default()),
            changed: Condvar::new(),
            pending: AtomicUsize::new(0),
            counts: [const { AtomicU64::new(0) }; 10],
            priority: AtomicI32::new(i32::MIN),
        })
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, Slots> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hands `job`, the pass that asks its refreshes of `list` (the list's
    /// address), to the helper: `Ok` once it is taken, and the caller goes
    /// on. `Err(job)` when the helper has a pass already or has no thread:
    /// the caller runs it itself, at once. `start` runs first on the
    /// helper's thread, once.
    pub(crate) fn hand<J: FnOnce() + Send + 'static>(self: &Arc<Self>, list: usize, job: J, start: fn()) -> Result<(), J> {
        let mut slots = self.slots();
        if slots.busy() {
            drop(slots);
            self.counts[INLINE].fetch_add(1, Ordering::Relaxed);
            return Err(job);
        }
        if !slots.started {
            let helper = self.clone();
            // (the recorders' stack: a view's making may make a host copy)
            let spawned = crate::pipeline::worker_builder().name("larp heap pass helper".into()).spawn(move || {
                HELPER_THREAD.with(|h| h.set(true));
                start();
                // `LARP_HELPER_PRIORITY=<n>` (-2 to 2; unset: `start`'s above normal). After
                // `start`: before 12-20 it ran first and `start` set above normal over it, so the
                // tester profile's `=2` did nothing.
                crate::host::thread_priority_from("LARP_HELPER_PRIORITY", "heap pass helper");
                helper.priority.store(priority_here(), Ordering::Relaxed);
                helper.work();
            });
            if let Err(e) = spawned {
                drop(slots);
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::warn!("heap pass helper: no thread ({e}); LARP_HEAP_PASS_HELPER does nothing (said once)")
                });
                self.counts[INLINE].fetch_add(1, Ordering::Relaxed);
                return Err(job);
            }
            slots.started = true;
        }
        slots.queued = Some((list, Box::new(job)));
        self.pending.fetch_add(1, Ordering::Release);
        drop(slots);
        self.counts[HANDED].fetch_add(1, Ordering::Relaxed);
        self.changed.notify_all();
        Ok(())
    }

    fn work(&self) {
        loop {
            let (list, job) = {
                let mut slots = self.slots();
                loop {
                    if let Some(taken) = slots.queued.take() {
                        slots.running = Some(taken.0);
                        break taken;
                    }
                    slots = self.changed.wait(slots).unwrap_or_else(|e| e.into_inner());
                }
            };
            self.run(list, job);
            self.report();
        }
    }

    /// Runs the pass of `list` taken from the slots, whose `running` it is.
    fn run(&self, list: usize, job: Job) {
        let began = std::time::Instant::now();
        // (a pass that panics still lets its waiters go, and the next
        // pass finds a helper)
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
        self.counts[RUN_US].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        {
            let mut slots = self.slots();
            debug_assert_eq!(slots.running, Some(list));
            slots.running = None;
            self.pending.fetch_sub(1, Ordering::Release);
        }
        self.changed.notify_all();
        if ended.is_err() {
            tracing::error!("heap pass helper: a pass panicked; its list goes on without its refreshes");
        }
    }

    /// Returns once no pass handed over for `list` is waiting or running.
    /// With none handed over at all: one atomic load.
    pub(crate) fn wait_list(&self, list: usize) {
        self.wait([LIST_WAITS, LIST_WAIT_US], |slots| slots.has(list), steals);
    }

    /// Returns once no pass handed over is waiting or running. With none:
    /// one atomic load.
    pub(crate) fn wait_all(&self) {
        self.wait([ALL_WAITS, ALL_WAIT_US], Slots::busy, steals);
    }

    /// [`Self::wait_all`], unless `by_lists` and `reads` says that nothing
    /// the caller sends reads what a pass makes ready. `reads` is asked only
    /// while a pass is out.
    fn wait_for(&self, by_lists: impl Fn() -> bool, reads: impl FnOnce() -> bool) {
        if self.pending.load(Ordering::Acquire) == 0 {
            return;
        }
        if by_lists() && !reads() {
            self.counts[LET_BY].fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.wait_all();
    }

    fn wait(&self, [count, micros]: [usize; 2], held: impl Fn(&Slots) -> bool, steals: impl Fn() -> bool) {
        if self.pending.load(Ordering::Acquire) == 0 || on_helper() {
            return;
        }
        let mut asleep = std::time::Duration::ZERO;
        let mut slots = self.slots();
        while held(&slots) {
            // (One at a time: what is held and not begun is the one waited for.)
            if slots.queued.is_some()
                && steals()
                && self.may_take()
                && let Some((list, job)) = slots.queued.take()
            {
                slots.running = Some(list);
                drop(slots);
                let began = std::time::Instant::now();
                // As on the helper: the pass never waits for itself.
                HELPER_THREAD.with(|h| h.set(true));
                self.run(list, job);
                HELPER_THREAD.with(|h| h.set(false));
                self.counts[TAKEN].fetch_add(1, Ordering::Relaxed);
                self.counts[TAKEN_US].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
                self.report();
                slots = self.slots();
                continue;
            }
            let from = std::time::Instant::now();
            slots = self.changed.wait(slots).unwrap_or_else(|e| e.into_inner());
            asleep += from.elapsed();
        }
        drop(slots);
        if !asleep.is_zero() {
            self.counts[count].fetch_add(1, Ordering::Relaxed);
            self.counts[micros].fetch_add(asleep.as_micros() as u64, Ordering::Relaxed);
        }
    }

    /// Whether the calling thread may run a pass in the helper's place: not
    /// below the helper's priority, where the title's job threads could put
    /// it aside in the middle of the pass, with others waiting for it.
    fn may_take(&self) -> bool {
        let helper = self.priority.load(Ordering::Relaxed);
        helper == i32::MIN || priority_here() >= helper
    }

    /// Every 5 s, from whoever ran a pass: the counts since the last line.
    fn report(&self) {
        static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        let Some(then) = *last else {
            *last = Some(now);
            return;
        };
        if now.duration_since(then).as_secs_f64() < 5.0 {
            return;
        }
        *last = Some(now);
        drop(last);
        let [handed, inline, list_waits, list_us, all_waits, all_us, run_us, taken, let_by, taken_us] =
            std::array::from_fn(|i| self.counts[i].swap(0, Ordering::Relaxed) as f64);
        let per = |us: f64, n: f64| if n > 0.0 { us / n / 1e3 } else { 0.0 };
        tracing::info!(
            "heap pass helper: {handed:.0} passes handed over ({:.2} ms each), {inline:.0} run by their own \
             thread (helper busy); the list waited at its close {list_waits:.0} times ({:.2} ms each); a submission \
             waited {all_waits:.0} times ({:.2} ms each); {taken:.0} run by who waited \
             for them; {let_by:.0} submissions went on beside one; those run by who waited took {:.2} ms each",
            per(run_us, handed),
            per(list_us, list_waits),
            per(all_us, all_waits),
            per(taken_us, taken),
        );
    }

    #[cfg(test)]
    fn started(&self) -> bool {
        self.slots().started
    }

    #[cfg(test)]
    fn count(&self, place: usize) -> u64 {
        self.counts[place].load(Ordering::Relaxed)
    }
}

/// The layer's helper, made at the first hand-over.
static HELPER: OnceLock<Arc<Helper>> = OnceLock::new();

/// [`Helper::hand`] on the layer's helper, whose thread is one of the
/// layer's frame threads, above the title's ordinary ones as the pool of
/// deferred recording is (a recording thread waits for it at its close).
pub(crate) fn hand<J: FnOnce() + Send + 'static>(list: usize, job: J) -> Result<(), J> {
    fn start() {
        // SAFETY: the calling thread's own handle.
        unsafe {
            let _ = windows::Win32::System::Threading::SetThreadPriority(
                windows::Win32::System::Threading::GetCurrentThread(),
                windows::Win32::System::Threading::THREAD_PRIORITY_ABOVE_NORMAL,
            );
        }
        crate::host::frame_thread();
    }
    HELPER.get_or_init(Helper::new).hand(list, job, start)
}

/// [`Helper::wait_list`] for the list at `list`: at a host list's close and
/// where it is emptied. With the switch off: one load, nothing else.
#[inline]
pub(crate) fn wait_list(list: usize) {
    if let Some(helper) = HELPER.get() {
        helper.wait_list(list);
    }
}

/// Where a submission of the title's begins, before it takes any lock:
/// returns once no pass is out, or with `LARP_HEAP_PASS_LISTS` at once if
/// `reads` (asked only while one is) finds no list among the submission's
/// that reads what a pass makes ready. With the helper off: one load,
/// nothing else.
#[inline]
pub(crate) fn wait_for(reads: impl FnOnce() -> bool) {
    if let Some(helper) = HELPER.get() {
        helper.wait_for(by_lists, reads);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    fn nothing() {}

    #[test]
    fn only_one_turns_the_switch_on() {
        assert!(!asked(None));
        assert!(!asked(Some("")));
        assert!(!asked(Some("0")));
        assert!(!asked(Some("true")));
        assert!(asked(Some("1")));
        assert!(asked(Some(" 1 ")));
    }

    /// The off path: with nothing handed over the waits return at once, no
    /// thread is started and nothing is counted.
    #[test]
    fn with_nothing_handed_over_the_waits_do_nothing() {
        let helper = Helper::new();
        for list in 0..1000 {
            helper.wait_list(list);
            helper.wait_all();
        }
        assert!(!helper.started());
        assert_eq!(helper.pending.load(Ordering::Acquire), 0);
        for place in 0..10 {
            assert_eq!(helper.count(place), 0);
        }
        assert!(!on_helper());
    }

    /// A slow pass (100 ms and more) does not hold the thread that handed
    /// it over: the pass ends only once that thread, having gone on, lets
    /// it (were the thread held, the test would never end). Neither the
    /// list's close nor a submission goes before the pass ended; another
    /// list's close does not wait for it.
    #[test]
    fn a_slow_pass_holds_its_list_and_submissions_not_its_recorder() {
        let helper = Helper::new();
        let release = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let on_its_thread = Arc::new(AtomicBool::new(false));
        let (r, d, o) = (release.clone(), done.clone(), on_its_thread.clone());
        let began = Instant::now();
        let handed = helper.hand(
            7,
            move || {
                o.store(on_helper(), Ordering::Release);
                while !r.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                std::thread::sleep(Duration::from_millis(100));
                d.store(true, Ordering::Release);
            },
            nothing,
        );
        assert!(handed.is_ok());
        // The recording thread is here, the pass not ended.
        assert!(!done.load(Ordering::Acquire));
        // Another list's close does not wait for it.
        helper.wait_list(8);
        assert!(!done.load(Ordering::Acquire), "another list waited for the pass");
        release.store(true, Ordering::Release);
        std::thread::scope(|s| {
            // The submission, from another thread.
            s.spawn(|| {
                helper.wait_all();
                assert!(done.load(Ordering::Acquire), "a submission went before the pass ended");
            });
            // The list's close.
            helper.wait_list(7);
            assert!(done.load(Ordering::Acquire), "the list closed before its pass ended");
        });
        assert!(began.elapsed() >= Duration::from_millis(100));
        assert!(on_its_thread.load(Ordering::Acquire));
        assert_eq!(helper.count(HANDED), 1);
        assert_eq!(helper.count(LIST_WAITS), 1);
        assert_eq!(helper.count(ALL_WAITS), 1);
        assert_eq!(helper.pending.load(Ordering::Acquire), 0);
    }

    /// A pass does not wait behind another: with the helper busy the job
    /// comes back and its own thread runs it.
    #[test]
    fn a_busy_helper_gives_the_pass_back() {
        let helper = Helper::new();
        let release = Arc::new(AtomicBool::new(false));
        let r = release.clone();
        assert!(
            helper
                .hand(
                    1,
                    move || {
                        while !r.load(Ordering::Acquire) {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    },
                    nothing
                )
                .is_ok()
        );
        let ran_here = AtomicBool::new(false);
        let me = std::thread::current().id();
        let second = helper.hand(2, move || assert_eq!(std::thread::current().id(), me), nothing);
        let job = second.err().expect("the busy helper took a second pass");
        job();
        ran_here.store(true, Ordering::Release);
        assert_eq!(helper.count(INLINE), 1);
        // List 2 has no pass with the helper: its close does not wait.
        helper.wait_list(2);
        release.store(true, Ordering::Release);
        helper.wait_all();
        assert!(ran_here.load(Ordering::Acquire));
        // Free again: the next pass is taken.
        assert!(helper.hand(3, || {}, nothing).is_ok());
        helper.wait_list(3);
        assert_eq!(helper.count(HANDED), 2);
    }

    /// `LARP_HEAP_PASS_LISTS`: a submission that reads nothing of a pass goes
    /// on beside it and is counted; one that does waits; with no pass out
    /// nobody is asked; with the switch off every one waits.
    #[test]
    fn a_submission_that_reads_nothing_of_the_pass_goes_on() {
        let helper = Helper::new();
        helper.wait_for(|| panic!("asked with no pass out"), || panic!("asked with no pass out"));
        let release = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let (r, d) = (release.clone(), done.clone());
        assert!(
            helper
                .hand(
                    1,
                    move || {
                        while !r.load(Ordering::Acquire) {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        d.store(true, Ordering::Release);
                    },
                    nothing
                )
                .is_ok()
        );
        helper.wait_for(|| true, || false);
        assert!(!done.load(Ordering::Acquire));
        assert_eq!((helper.count(LET_BY), helper.count(ALL_WAITS)), (1, 0));
        release.store(true, Ordering::Release);
        helper.wait_for(|| true, || true);
        assert!(done.load(Ordering::Acquire));

        let done = Arc::new(AtomicBool::new(false));
        let d = done.clone();
        let mut job: Box<dyn FnOnce() + Send> = Box::new(move || {
            std::thread::sleep(Duration::from_millis(20));
            d.store(true, Ordering::Release);
        });
        while let Err(back) = helper.hand(2, job, nothing) {
            job = back;
        }
        helper.wait_for(|| false, || panic!("the lists are looked at with the switch off"));
        assert!(done.load(Ordering::Acquire));
        assert_eq!(helper.count(LET_BY), 1);
    }

    /// `LARP_HEAP_PASS_STEAL`: a pass the helper has not begun is run by who
    /// waits for it, on that thread, once; one for another list is left to
    /// the helper; a pass that waits inside does not wait for itself.
    #[test]
    fn who_waits_runs_a_pass_not_begun() {
        let helper = Helper::new();
        // (a helper whose thread never comes)
        helper.slots().started = true;
        let ran = Arc::new(AtomicU64::new(0));
        let me = std::thread::current().id();
        for panics in [false, true] {
            let (r, inner) = (ran.clone(), helper.clone());
            let handed = helper.hand(
                5,
                move || {
                    assert_eq!(std::thread::current().id(), me);
                    inner.wait_all();
                    r.fetch_add(1, Ordering::AcqRel);
                    assert!(!panics, "a pass that fails (expected in this test)");
                },
                nothing,
            );
            assert!(handed.is_ok());
            // Another list's close neither waits nor runs it.
            let before = ran.load(Ordering::Acquire);
            helper.wait([LIST_WAITS, LIST_WAIT_US], |s| s.has(6), || true);
            assert_eq!(ran.load(Ordering::Acquire), before);
            if panics {
                helper.wait([ALL_WAITS, ALL_WAIT_US], Slots::busy, || true);
            } else {
                helper.wait([LIST_WAITS, LIST_WAIT_US], |s| s.has(5), || true);
            }
            assert_eq!(ran.load(Ordering::Acquire), before + 1);
            assert!(!on_helper(), "the waiter counts as a helper afterwards");
            assert_eq!(helper.pending.load(Ordering::Acquire), 0);
        }
        assert_eq!(helper.count(TAKEN), 2);
        // Nobody slept: the runs are not counted as waits.
        assert_eq!((helper.count(LIST_WAITS), helper.count(ALL_WAITS)), (0, 0));
        helper.wait_all();
    }

    /// A thread below the helper's priority leaves the pass to it.
    #[test]
    fn a_thread_below_the_helper_does_not_take_its_pass() {
        let helper = Helper::new();
        assert!(helper.may_take(), "no helper's thread yet: nobody to leave it to");
        let here = priority_here();
        helper.priority.store(here, Ordering::Relaxed);
        assert!(helper.may_take());
        helper.priority.store(here + 1, Ordering::Relaxed);
        assert!(!helper.may_take());
        let there = Arc::new(Mutex::new(None));
        let t = there.clone();
        assert!(
            helper
                .hand(3, move || *t.lock().unwrap() = Some(std::thread::current().id()), || ())
                .is_ok()
        );
        // (the helper's thread stores its own priority as it starts)
        helper.wait([LIST_WAITS, LIST_WAIT_US], |s| s.has(3), || true);
        assert!(there.lock().unwrap().is_some());
        assert_eq!(helper.pending.load(Ordering::Acquire), 0);
    }

    /// A pass that panics lets its waiters go and leaves a helper behind.
    #[test]
    fn a_pass_that_panics_lets_its_waiters_go() {
        let helper = Helper::new();
        assert!(helper.hand(1, || panic!("a pass that fails (expected in this test)"), nothing).is_ok());
        helper.wait_list(1);
        helper.wait_all();
        let ran = Arc::new(AtomicBool::new(false));
        let r = ran.clone();
        // (the helper may still be between the end of the first and its wait)
        let mut job: Box<dyn FnOnce() + Send> = Box::new(move || r.store(true, Ordering::Release));
        loop {
            match helper.hand(2, job, nothing) {
                Ok(()) => break,
                Err(back) => job = back,
            }
        }
        helper.wait_list(2);
        assert!(ran.load(Ordering::Acquire));
    }

    /// The helper's own thread never waits for itself.
    #[test]
    fn the_helper_does_not_wait_for_its_own_pass() {
        let helper = Helper::new();
        let inner = helper.clone();
        let done = Arc::new(AtomicBool::new(false));
        let d = done.clone();
        assert!(
            helper
                .hand(
                    4,
                    move || {
                        inner.wait_list(4);
                        inner.wait_all();
                        d.store(true, Ordering::Release);
                    },
                    nothing
                )
                .is_ok()
        );
        helper.wait_list(4);
        assert!(done.load(Ordering::Acquire));
    }
}
