//! The title's cache write-backs as the fed heap copies them: timed, on by
//! default ([`copied`], [`minute`]), and with `LARP_WRITEBACK_OFFTHREAD=1`
//! (off by default) the frame heaps' write-back job's copies made by a
//! copier thread of ours instead of the title's job thread ([`hand_over`]).
//!
//! Why: the job (`sub_142678250`, in the title's job graph after the frame
//! heaps' flip) writes back the start of heaps 1 to 3 and the whole gpupool
//! region, and the hook (`apps/larp` `heap_events::written_back`) copied
//! those bytes into the card buffer on the job's thread, while the update
//! thread waited for the graph (`sub_145098940` in `sub_143D97350`). That is
//! on the frame's chain every frame (12-21 owner dumps: in 2 of 13 frames
//! over 70 ms the copy was the only title job running).
//!
//! Measured (12-21, RTX 5080 GPU upload heap, Ryzen 7 9800X3D, 28 MB, the
//! scratch micro-benchmark `wcbench`): `rep movsb` 0.98 ms (30 GB/s) with the
//! source warm, 1.27 ms (23 GB/s) cold; AVX2 non-temporal or plain stores the
//! same within 3 %; 2, 3, 4 or 6 threads side by side no faster (31 GB/s:
//! the processor's write path is the limit, not the card's); 64 KiB pieces
//! as fast as one copy, 4 KiB non-temporal pieces 1.8x slower. So the copy
//! form stays as it is and one copier thread is the default
//! (`LARP_WRITEBACK_OFFTHREAD_THREADS` for processors that gain from more).
//!
//! The order that keeps the picture: a range handed over is copied by
//! reading title memory when the copier gets to it, through the same
//! announcement as before ([`super::written`], its stripes and claims), so
//! the card buffer never gets bytes older than another announcement already
//! put there; a snapshot taken at the hand-over and written later could
//! put older bytes over newer ones, and would cost a second copy. The
//! ranges must be in the card buffer before any work that reads them runs:
//! every host `ExecuteCommandLists` (`crate::asyncres::execute`, the one
//! road to the card's queues) first waits for every range handed over
//! before it ([`wait`], [`Why::Submission`]), and at the next flip of the
//! frame heaps (`apps/larp` `heap_events::flipping`, before anything of the
//! flip) the update thread waits for them too ([`Why::Flip`]), before the
//! title can move a heap back onto bytes the job wrote back or announce
//! them again. A waiter that finds ranges not yet begun copies them itself
//! rather than wait for the copier. Only with the heap fed directly (a
//! mapped card buffer, no mirror, no check): there the copy is a plain
//! write of the mapping, with no upload memory, no copy queue and no
//! submission lock.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;

use super::Event;

/// `LARP_WRITEBACK_TIMES=0` turns the timing off (on by default: two clock
/// reads and four counts on a thread's own cache line a copy).
fn timed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_WRITEBACK_TIMES").is_ok_and(|v| v.trim() == "0"))
}

/// `LARP_WRITEBACK_OFFTHREAD=1` (off by default).
pub fn offthread() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_WRITEBACK_OFFTHREAD").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "the fed graphics heap: the frame heaps' write-back job's copies are made by {} copier thread(s) of ours, \
                 not on the title's job thread; every submission and the next flip of the frame heaps wait for them \
                 (LARP_WRITEBACK_OFFTHREAD=1; off by default; only with the heap fed directly)",
                threads()
            );
        }
        on
    })
}

/// `LARP_WRITEBACK_OFFTHREAD_THREADS=<n>`: copier threads, 1 to 4 (1 by
/// default: more were no faster on the owner's processor).
fn threads() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("LARP_WRITEBACK_OFFTHREAD_THREADS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1).clamp(1, 4)
    })
}

/// A range handed over is cut into pieces of at most this many bytes, so
/// copier threads and waiters can share it and a feed's section waits for
/// one piece at most.
const PIECE: usize = 4 << 20;

// ---------------------------------------------------------------------------
// The timing.

/// Timed copies, by who copied: every write-back the hook copied on the
/// title's thread; of those, the frame heaps' job's; and our copiers' (or a
/// waiter's) pieces with `LARP_WRITEBACK_OFFTHREAD`.
const TITLE: usize = 0;
const JOB: usize = 1;
const OURS: usize = 2;
const KINDS: usize = 3;
/// Per kind: copies, bytes, nanoseconds, the longest copy's nanoseconds.
const FIELDS: usize = 4;
const SHARDS: usize = 16;

/// Counts of the threads that share one shard, on cache lines of their own.
#[repr(align(128))]
struct Shard([[AtomicU64; FIELDS]; KINDS]);

static TIMES: [Shard; SHARDS] = [const { Shard([const { [const { AtomicU64::new(0) }; FIELDS] }; KINDS]) }; SHARDS];
static NEXT_SHARD: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static SHARD: usize = NEXT_SHARD.fetch_add(1, Ordering::Relaxed) % SHARDS;
}

/// A copy over this long is said on its own (at most [`LONG_LINES`] a minute).
const LONG_NS: u64 = 2_000_000;
const LONG_LINES: u64 = 10;
/// Long copies said in this minute, and those left unsaid.
static LONG: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The clock for [`copied`]: none without the timing.
#[inline]
pub fn clock() -> Option<Instant> {
    timed().then(Instant::now)
}

/// The hook copied a write-back of `bytes` on the title's thread, begun at
/// `from` ([`clock`]); `job`: the frame heaps' write-back job's.
#[inline]
pub fn copied(from: Option<Instant>, bytes: usize, job: bool) {
    if let Some(from) = from {
        let ns = from.elapsed().as_nanos() as u64;
        count(TITLE, bytes, ns);
        if job {
            count(JOB, bytes, ns);
        }
        if ns > LONG_NS {
            long(ns, bytes, if job { "on a title thread (the frame heaps' write-back job's)" } else { "on a title thread" });
        }
    }
}

fn count(kind: usize, bytes: usize, ns: u64) {
    SHARD.with(|&s| {
        let c = &TIMES[s].0[kind];
        c[0].fetch_add(1, Ordering::Relaxed);
        c[1].fetch_add(bytes as u64, Ordering::Relaxed);
        c[2].fetch_add(ns, Ordering::Relaxed);
        c[3].fetch_max(ns, Ordering::Relaxed);
    });
}

fn long(ns: u64, bytes: usize, by: &str) {
    if LONG[0].fetch_add(1, Ordering::Relaxed) < LONG_LINES {
        tracing::info!(
            "the fed graphics heap: a cache write-back copy took {:.2} ms for {:.2} MB ({:.1} GB/s) {by}",
            ns as f64 / 1e6,
            bytes as f64 / 1e6,
            bytes as f64 / ns.max(1) as f64,
        );
    } else {
        LONG[1].fetch_add(1, Ordering::Relaxed);
    }
}

/// One kind's counts since the last line, taken: copies, bytes,
/// nanoseconds, longest.
fn taken(kind: usize) -> [u64; FIELDS] {
    let mut sum = [0u64; FIELDS];
    for shard in &TIMES {
        let c = &shard.0[kind];
        sum[0] += c[0].swap(0, Ordering::Relaxed);
        sum[1] += c[1].swap(0, Ordering::Relaxed);
        sum[2] += c[2].swap(0, Ordering::Relaxed);
        sum[3] = sum[3].max(c[3].swap(0, Ordering::Relaxed));
    }
    sum
}

/// Copies, MB, ms in all, ms longest, MB/s, in words.
fn words(c: [u64; FIELDS]) -> String {
    format!(
        "{} copies, {:.1} MB, {:.1} ms in all, longest {:.2} ms, {:.0} MB/s",
        c[0],
        c[1] as f64 / 1e6,
        c[2] as f64 / 1e6,
        c[3] as f64 / 1e6,
        if c[2] == 0 { 0.0 } else { c[1] as f64 / 1e6 / (c[2] as f64 / 1e9) },
    )
}

/// The minute line's clock: when the timing began, the last line (ms
/// after it), and the flips since.
static BEGAN: OnceLock<Instant> = OnceLock::new();
static LINE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// At each flip of the frame heaps: once a minute, the line of the copies
/// timed since the last.
pub fn minute() {
    if !timed() {
        return;
    }
    let now = BEGAN.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let flips = LINE[1].fetch_add(1, Ordering::Relaxed) + 1;
    let last = LINE[0].load(Ordering::Relaxed);
    if now < last + 60_000 || LINE[0].compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    LINE[1].store(0, Ordering::Relaxed);
    super::same::line();
    let (title, job, ours) = (taken(TITLE), taken(JOB), taken(OURS));
    let unsaid = LONG[1].swap(0, Ordering::Relaxed);
    LONG[0].store(0, Ordering::Relaxed);
    let seconds = (now - last) as f64 / 1e3;
    tracing::info!(
        "the fed graphics heap's cache write-back copies over the last {seconds:.0} s ({flips} frames): on the title's threads \
         {} ({:.2} ms a frame); of them the frame heaps' write-back job's {} ({:.2} ms a frame); copies over 2 ms not said \
         {unsaid}",
        words(title),
        title[2] as f64 / 1e6 / flips as f64,
        words(job),
        job[2] as f64 / 1e6 / flips as f64,
    );
    if offthread() {
        let h: [u64; 4] = std::array::from_fn(|i| HANDED[i].swap(0, Ordering::Relaxed));
        let w: [[u64; 4]; 2] = std::array::from_fn(|k| std::array::from_fn(|i| WAITS[k][i].swap(0, Ordering::Relaxed)));
        let wait = |c: [u64; 4]| {
            format!(
                "{} found copies to wait for ({:.2} ms in all, longest {:.2} ms, {} pieces copied by the waiter)",
                c[0],
                c[1] as f64 / 1e6,
                c[2] as f64 / 1e6,
                c[3]
            )
        };
        tracing::info!(
            "the fed graphics heap's write-back job copies off the title's threads (LARP_WRITEBACK_OFFTHREAD=1) over the \
             last {seconds:.0} s: {} ranges handed over ({:.1} MB, {:.2} MB a frame), {} left on the title's thread (heap \
             not fed directly or no copier); pieces copied off the title's threads {} ({:.2} ms a frame); before a \
             submission {}; at the frame heaps' flip {}",
            h[0],
            h[1] as f64 / 1e6,
            h[1] as f64 / 1e6 / flips as f64,
            h[2],
            words(ours),
            ours[2] as f64 / 1e6 / flips as f64,
            wait(w[Why::Submission as usize]),
            wait(w[Why::Flip as usize]),
        );
    }
}

// ---------------------------------------------------------------------------
// The copier.

/// A piece of a range handed over: its ticket (in the order handed over)
/// and title memory `[address, address + len)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Piece {
    ticket: u64,
    address: usize,
    len: usize,
}

/// The pieces not yet copied, in ticket order, and the tickets being
/// copied.
#[derive(Debug, Default)]
struct Queue {
    next: u64,
    pending: VecDeque<Piece>,
    running: Vec<u64>,
    stop: bool,
}

impl Queue {
    /// Whether a piece handed over before ticket `target` is not yet
    /// copied: `(not begun, being copied)`.
    fn before(&self, target: u64) -> (bool, bool) {
        (self.pending.front().is_some_and(|p| p.ticket < target), self.running.iter().any(|&t| t < target))
    }
}

/// Ranges handed over and the threads that copy them; a wait holds until
/// every piece handed over before it is copied.
struct Copier {
    queue: Mutex<Queue>,
    /// Copier threads wait here for pieces.
    work: Condvar,
    /// Waiters wait here for pieces to be copied.
    done: Condvar,
    /// Pieces not yet copied (pending or being copied): a wait with none
    /// is one load.
    outstanding: AtomicU64,
    piece: usize,
}

impl Copier {
    const fn new(piece: usize) -> Self {
        Self {
            queue: Mutex::new(Queue { next: 0, pending: VecDeque::new(), running: Vec::new(), stop: false }),
            work: Condvar::new(),
            done: Condvar::new(),
            outstanding: AtomicU64::new(0),
            piece,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `[address, address + len)` handed over, in pieces; how many.
    fn hand(&self, address: usize, len: usize) -> usize {
        let mut q = self.lock();
        let mut n = 0;
        let mut at = 0;
        while at < len {
            let piece = (len - at).min(self.piece);
            let ticket = q.next;
            q.next += 1;
            q.pending.push_back(Piece { ticket, address: address + at, len: piece });
            at += piece;
            n += 1;
        }
        self.outstanding.fetch_add(n as u64, Ordering::Release);
        drop(q);
        if n > 0 {
            self.work.notify_all();
        }
        n
    }

    /// Piece `ticket` is copied.
    fn finish(&self, ticket: u64) {
        let mut q = self.lock();
        q.running.retain(|&t| t != ticket);
        self.outstanding.fetch_sub(1, Ordering::Release);
        drop(q);
        self.done.notify_all();
    }

    /// A copier thread's loop: each piece as it comes, copied by `copy`;
    /// returns once stopped.
    fn work(&self, copy: impl Fn(&Piece)) {
        loop {
            let piece = {
                let mut q = self.lock();
                loop {
                    if q.stop {
                        return;
                    }
                    if let Some(p) = q.pending.pop_front() {
                        q.running.push(p.ticket);
                        break p;
                    }
                    q = self.work.wait(q).unwrap_or_else(PoisonError::into_inner);
                }
            };
            copy(&piece);
            self.finish(piece.ticket);
        }
    }

    /// Returns once every piece handed over before the call is copied: a
    /// piece not yet begun is copied here by `copy`, one being copied is
    /// waited for. `None` if nothing was outstanding; else the pieces
    /// copied here.
    fn wait(&self, copy: impl Fn(&Piece)) -> Option<u64> {
        if self.outstanding.load(Ordering::Acquire) == 0 {
            return None;
        }
        let mut helped = 0;
        let mut q = self.lock();
        let target = q.next;
        loop {
            match q.before(target) {
                (false, false) => return Some(helped),
                (true, _) => {
                    let Some(p) = q.pending.pop_front() else { continue };
                    q.running.push(p.ticket);
                    drop(q);
                    copy(&p);
                    self.finish(p.ticket);
                    helped += 1;
                    q = self.lock();
                }
                (false, true) => q = self.done.wait(q).unwrap_or_else(PoisonError::into_inner),
            }
        }
    }

    #[cfg(test)]
    fn stop(&self) {
        self.lock().stop = true;
        self.work.notify_all();
    }
}

static COPIER: Copier = Copier::new(PIECE);

/// Copier threads started.
static STARTED: Mutex<usize> = Mutex::new(0);

/// Since the last line: ranges handed over, their bytes, ranges left on
/// the title's thread, their bytes.
static HANDED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Where a wait was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Ahead of a host `ExecuteCommandLists` (`crate::asyncres::execute`).
    Submission = 0,
    /// At the flip of the frame heaps, before anything of it.
    Flip = 1,
}

/// Since the last line, per [`Why`]: waits that found copies outstanding,
/// their nanoseconds, the longest, the pieces the waiters copied.
static WAITS: [[AtomicU64; 4]; 2] = [const { [const { AtomicU64::new(0) }; 4] }; 2];

/// The copy of a piece: the announcement, reading title memory now, then
/// the mapping's write-combined stores drained before the piece counts as
/// copied (the lock that marks it copied follows).
fn copy_piece(p: &Piece) {
    let from = clock();
    let fine = std::panic::catch_unwind(|| super::written(p.address, p.len, Event::WriteBack)).is_ok();
    #[cfg(target_arch = "x86_64")]
    // SAFETY: a store fence, no operands.
    unsafe {
        std::arch::x86_64::_mm_sfence();
    }
    if !fine {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!("the fed graphics heap: a write-back piece's copy off the title's thread panicked (said once)")
        });
    }
    if let Some(from) = from {
        let ns = from.elapsed().as_nanos() as u64;
        count(OURS, p.len, ns);
        if ns > LONG_NS {
            long(ns, p.len, "off the title's threads (a piece of the frame heaps' write-back job's)");
        }
    }
}

/// The copier threads, started once.
fn start() -> bool {
    let mut started = STARTED.lock().unwrap_or_else(PoisonError::into_inner);
    while *started < threads() {
        let built = std::thread::Builder::new().name(format!("mangrove-writeback-{}", *started)).spawn(|| {
            #[cfg(windows)]
            {
                use windows_sys::Win32::System::Threading::{
                    GetCurrentThread, SetThreadInformation, SetThreadPriority, THREAD_POWER_THROTTLING_CURRENT_VERSION,
                    THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_HIGHEST,
                    ThreadPowerThrottling,
                };
                // As the title's job thread that made these copies before,
                // and off EcoQoS: a copier put aside holds up a submission.
                // SAFETY: plain calls on this thread, the structure ours.
                unsafe {
                    let thread = GetCurrentThread();
                    let _ = SetThreadPriority(thread, THREAD_PRIORITY_HIGHEST);
                    let mut throttle = THREAD_POWER_THROTTLING_STATE {
                        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
                        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
                        StateMask: 0,
                    };
                    let _ = SetThreadInformation(
                        thread,
                        ThreadPowerThrottling,
                        std::ptr::addr_of_mut!(throttle).cast(),
                        std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
                    );
                }
            }
            crate::host::frame_thread();
            COPIER.work(copy_piece);
        });
        if built.is_err() {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!("the fed graphics heap: a write-back copier thread could not be made (said once)"));
            break;
        }
        *started += 1;
    }
    *started > 0
}

/// The frame heaps' write-back job wrote back `[address, address + len)`:
/// with `LARP_WRITEBACK_OFFTHREAD=1` and the heap fed directly, handed to
/// the copier (true); else false, and the caller copies it as before.
pub fn hand_over(address: usize, len: usize) -> bool {
    if !offthread() {
        return false;
    }
    if len == 0 || !super::fed_directly() || !start() {
        HANDED[2].fetch_add(1, Ordering::Relaxed);
        HANDED[3].fetch_add(len as u64, Ordering::Relaxed);
        return false;
    }
    COPIER.hand(address, len);
    HANDED[0].fetch_add(1, Ordering::Relaxed);
    HANDED[1].fetch_add(len as u64, Ordering::Relaxed);
    true
}

/// Every range handed over so far is in the card buffer when this returns
/// (see the module's words). One load when none is outstanding.
#[inline]
pub fn wait(why: Why) {
    if COPIER.outstanding.load(Ordering::Acquire) == 0 {
        return;
    }
    wait_slow(why);
}

#[cold]
fn wait_slow(why: Why) {
    let from = Instant::now();
    let Some(helped) = COPIER.wait(copy_piece) else { return };
    let ns = from.elapsed().as_nanos() as u64;
    let w = &WAITS[why as usize];
    w[0].fetch_add(1, Ordering::Relaxed);
    w[1].fetch_add(ns, Ordering::Relaxed);
    w[2].fetch_max(ns, Ordering::Relaxed);
    w[3].fetch_add(helped, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    /// A source and a destination of `n` bytes, and a copy of a piece
    /// between them at the piece's offset (addresses are offsets here).
    struct Pair {
        src: Vec<AtomicU64>,
        dst: Vec<AtomicU64>,
    }

    impl Pair {
        fn new(words: usize) -> Arc<Self> {
            Arc::new(Self {
                src: (0..words).map(|i| AtomicU64::new(i as u64 + 1)).collect(),
                dst: (0..words).map(|_| AtomicU64::new(0)).collect(),
            })
        }
        fn copy(&self, p: &Piece) {
            for i in p.address..p.address + p.len {
                self.dst[i].store(self.src[i].load(Ordering::SeqCst), Ordering::SeqCst);
            }
        }
        fn landed(&self, from: usize, to: usize) -> bool {
            (from..to).all(|i| self.dst[i].load(Ordering::SeqCst) == self.src[i].load(Ordering::SeqCst))
        }
    }

    #[test]
    fn a_range_is_cut_into_pieces_in_order_covering_it_once() {
        let c = Copier::new(10);
        assert_eq!(c.hand(100, 25), 3);
        assert_eq!(c.hand(500, 0), 0);
        let q = c.lock();
        let pieces: Vec<Piece> = q.pending.iter().copied().collect();
        assert_eq!(
            pieces,
            [
                Piece { ticket: 0, address: 100, len: 10 },
                Piece { ticket: 1, address: 110, len: 10 },
                Piece { ticket: 2, address: 120, len: 5 },
            ]
        );
        assert_eq!(c.outstanding.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_wait_holds_only_for_pieces_handed_over_before_it() {
        let mut q = Queue::default();
        q.pending.push_back(Piece { ticket: 5, address: 0, len: 1 });
        q.running = vec![3, 6];
        // Ticket 3 is being copied: a wait from before ticket 4 holds.
        assert_eq!(q.before(4), (false, true));
        // From before ticket 3: nothing of it is left.
        assert_eq!(q.before(3), (false, false));
        // From before ticket 7: 5 not begun, 3 and 6 being copied.
        assert_eq!(q.before(7), (true, true));
    }

    #[test]
    fn with_no_copier_the_waiter_copies_every_piece_itself() {
        let c = Copier::new(4);
        let pair = Pair::new(64);
        assert_eq!(c.wait(|p| pair.copy(p)), None, "nothing outstanding: one load");
        c.hand(3, 30);
        assert_eq!(c.wait(|p| pair.copy(p)), Some(8));
        assert!(pair.landed(3, 33));
        assert!(!pair.landed(0, 3) && !pair.landed(33, 64), "nothing outside the range");
        assert_eq!(c.outstanding.load(Ordering::SeqCst), 0);
    }

    /// The bytes a piece carries are those title memory holds when it is
    /// copied, not when it was handed over: a later write before the copy
    /// is what lands, so a copy made late never puts older bytes over
    /// newer ones another announcement put there.
    #[test]
    fn a_piece_carries_the_bytes_of_when_it_is_copied() {
        let c = Copier::new(1 << 20);
        let pair = Pair::new(16);
        c.hand(0, 16);
        pair.src[7].store(999, Ordering::SeqCst);
        // Another announcement of the newer bytes before the late copy.
        pair.dst[7].store(999, Ordering::SeqCst);
        c.wait(|p| pair.copy(p));
        assert_eq!(pair.dst[7].load(Ordering::SeqCst), 999);
        assert!(pair.landed(0, 16));
    }

    /// Copier threads (two, so pieces finish out of order) copy slowly
    /// while ranges keep coming: each wait returns only once everything
    /// handed over before it has landed.
    #[test]
    fn waits_return_only_once_everything_before_them_landed() {
        let c = Arc::new(Copier::new(8));
        let pair = Pair::new(4096);
        let workers: Vec<_> = (0..2)
            .map(|w| {
                let (c, pair) = (c.clone(), pair.clone());
                std::thread::spawn(move || {
                    c.work(|p| {
                        // Uneven: the second worker is slower.
                        std::thread::sleep(Duration::from_micros(50 + 150 * w as u64));
                        pair.copy(p);
                    })
                })
            })
            .collect();
        let mut at = 0;
        for round in 0..40 {
            let len = 8 + (round * 37) % 90;
            c.hand(at, len);
            at += len;
            if round % 3 == 0 {
                c.wait(|p| pair.copy(p));
                assert!(pair.landed(0, at), "round {round}: everything before the wait landed");
            }
        }
        c.wait(|p| pair.copy(p));
        assert!(pair.landed(0, at));
        assert_eq!(c.outstanding.load(Ordering::SeqCst), 0);
        c.stop();
        for w in workers {
            w.join().unwrap();
        }
    }

    /// A piece the copier is in the middle of is waited for, not copied
    /// twice, and the wait ends when it lands.
    #[test]
    fn a_piece_being_copied_is_waited_for() {
        let c = Arc::new(Copier::new(1 << 20));
        let pair = Pair::new(32);
        let release = Arc::new(AtomicBool::new(false));
        let begun = Arc::new(AtomicBool::new(false));
        let copies = Arc::new(AtomicU64::new(0));
        let worker = {
            let (c, pair, release, copies) = (c.clone(), pair.clone(), release.clone(), copies.clone());
            std::thread::spawn(move || {
                c.work(|p| {
                    while !release.load(Ordering::SeqCst) {
                        std::thread::yield_now();
                    }
                    copies.fetch_add(1, Ordering::SeqCst);
                    pair.copy(p);
                })
            })
        };
        c.hand(0, 32);
        // Until the worker holds it.
        while c.lock().running.is_empty() {
            std::thread::yield_now();
        }
        let waiter = {
            let (c, pair, begun) = (c.clone(), pair.clone(), begun.clone());
            std::thread::spawn(move || {
                begun.store(true, Ordering::SeqCst);
                c.wait(|p| pair.copy(p))
            })
        };
        // (on a busy PC a new thread may start later than the sleep ends)
        while !begun.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(20));
        assert!(!waiter.is_finished(), "the wait holds while the piece is being copied");
        release.store(true, Ordering::SeqCst);
        assert_eq!(waiter.join().unwrap().unwrap_or(0), 0, "the waiter copied nothing itself");
        assert!(pair.landed(0, 32));
        assert_eq!(copies.load(Ordering::SeqCst), 1);
        c.stop();
        worker.join().unwrap();
    }

    #[test]
    fn the_timing_sums_by_kind_and_keeps_the_longest() {
        // Its own kind's counts only (other tests may time title copies).
        taken(OURS);
        count(OURS, 1000, 5_000);
        count(OURS, 3000, 9_000);
        let c = taken(OURS);
        assert_eq!(c, [2, 4000, 14_000, 9_000]);
        assert_eq!(taken(OURS), [0, 0, 0, 0]);
        assert!(words(c).contains("2 copies"));
    }
}
