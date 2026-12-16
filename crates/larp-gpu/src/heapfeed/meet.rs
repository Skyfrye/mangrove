//! `LARP_FEED_MEET=1` with `LARP_FEED_PARALLEL=1`: a count of the
//! announcements that meet while they copy side by side (off by default; a
//! measurement, it slows the announcements it counts).
//!
//! With `LARP_FEED_PARALLEL` the order of two copies of the same bytes is
//! set by the stripes' locks, not by the feed's one lock. The title should
//! never have two threads state the same bytes inside a frame; this counts
//! whether it does:
//!
//! - meetings: announcements whose bytes overlap bytes another thread
//!   announced within the same frame (`crate::frame::current`), by byte
//!   range, whatever stripes they lie in ([`Book`]);
//! - stripe waits: a copy that found its stripe's lock held, told apart by
//!   the range its holder copies: other bytes of the stripe (harmless, the
//!   cost of a stripe being 64 KiB wide), the same bytes (two copies of the
//!   same bytes under way at once), or a holder gone before it was seen.
//!
//! One line every [`EVERY`] frames and one at the process's exit
//! ([`line`]); the first [`SAID_MOST`] meetings are said in full.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use super::{EVENTS, Event};

/// Whether the count is live: set once, where `LARP_FEED_PARALLEL` is read
/// ([`init`]). The one thing an announcement reads of this with it off.
static ON: AtomicBool = AtomicBool::new(false);

pub(super) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// `LARP_FEED_PARALLEL=1` is set: reads `LARP_FEED_MEET` (once: its caller
/// runs once).
pub(super) fn init() {
    if !std::env::var("LARP_FEED_MEET").is_ok_and(|v| v.trim() == "1") {
        return;
    }
    ON.store(true, Ordering::Relaxed);
    tracing::info!(
        "the fed graphics heap's meetings are counted (LARP_FEED_MEET=1; off by default): announcements over bytes \
         another thread announced in the same frame, and waits for a stripe's lock; a line every {EVERY} frames and at \
         the exit. A measurement: announcements are slower with it"
    );
    // SAFETY: registers a function with the host CRT's exit table; it runs
    // before the loader's own (registered earlier), while logging works.
    unsafe { atexit(at_exit) };
}

unsafe extern "C" {
    fn atexit(f: extern "C" fn()) -> i32;
}

extern "C" fn at_exit() {
    end();
}

/// The count's last line, once: at the end of a run (`super::end`), or at
/// the process's exit where a run ends without one.
pub(super) fn end() {
    static SAID: std::sync::Once = std::sync::Once::new();
    if on() {
        SAID.call_once(|| say(true));
    }
}

/// Frames between two lines.
const EVERY: u64 = 600;
/// Meetings said in full, at most, in a run.
const SAID_MOST: u64 = 8;

/// A span's announcer when more than one thread announced it.
const MIXED: u32 = u32::MAX;

/// Spans kept for one piece of the heap in one frame, at most: past it the
/// piece's spans are forgotten (counted, [`FORGOT`]), and meetings with
/// them are missed.
const SPANS_MOST: usize = 1 << 16;

/// The bytes announced in one frame over one piece of the heap, and by
/// whom: spans `[from, to)` of title memory, sorted and apart, each with
/// the thread that announced it ([`MIXED`]: more than one).
pub(super) struct Book {
    frame: u64,
    spans: Vec<(usize, usize, u32)>,
    /// The spans being put in the place of those an announcement covers.
    fresh: Vec<(usize, usize, u32)>,
    /// Times the spans were forgotten for their number ([`SPANS_MOST`]).
    forgot: u64,
}

impl Book {
    pub(super) const fn new() -> Book {
        Book { frame: 0, spans: Vec::new(), fresh: Vec::new(), forgot: 0 }
    }

    /// Thread `who` (not [`MIXED`]) announces `[from, to)` in frame
    /// `frame`: the bytes of it that another thread announced in this
    /// frame. A new frame forgets the one before.
    pub(super) fn note(&mut self, frame: u64, who: u32, from: usize, to: usize) -> usize {
        if self.frame != frame {
            self.frame = frame;
            self.spans.clear();
        }
        if from >= to {
            return 0;
        }
        if self.spans.len() >= SPANS_MOST {
            self.spans.clear();
            self.forgot += 1;
        }
        // The spans that reach into `[from, to)`: `[first, last)`.
        let first = self.spans.partition_point(|s| s.1 <= from);
        let mut last = first;
        let (mut met, mut at) = (0, from);
        self.fresh.clear();
        while let Some(&(a, b, by)) = self.spans.get(last).filter(|s| s.0 < to) {
            if a < from {
                self.fresh.push((a, from, by));
            }
            if a > at {
                self.fresh.push((at, a, who));
            }
            let (x, y) = (a.max(from), b.min(to));
            if by == who {
                self.fresh.push((x, y, who));
            } else {
                met += y - x;
                self.fresh.push((x, y, MIXED));
            }
            if b > to {
                self.fresh.push((to, b, by));
            }
            at = y;
            last += 1;
        }
        if at < to {
            self.fresh.push((at, to, who));
        }
        let put = self.fresh.len();
        self.spans.splice(first..last, self.fresh.drain(..));
        // Spans that touch and are of the same announcer are one: among
        // those put in and their two neighbours.
        let (mut at, mut upto) = (first.saturating_sub(1), (first + put + 1).min(self.spans.len()));
        while at + 1 < upto {
            let (before, next) = (self.spans[at], self.spans[at + 1]);
            if before.1 == next.0 && before.2 == next.2 {
                self.spans[at].1 = next.1;
                self.spans.remove(at + 1);
                upto -= 1;
            } else {
                at += 1;
            }
        }
        met
    }
}

/// A piece of the heap with a book of its own, in bytes from the heap's
/// start (a power of two), and the books: more than the largest heap's
/// pieces (174 MB: 166), so no two pieces of it share one. Announcements of
/// different pieces do not wait for each other here.
const PIECE: usize = 1 << 20;
static BOOKS: [Mutex<Book>; 256] = [const { Mutex::new(Book::new()) }; 256];

/// `[from, to)` cut at the pieces' bounds, counted from `start`: each
/// piece's number and its part of the range.
fn pieces(start: usize, from: usize, to: usize) -> impl Iterator<Item = (usize, usize, usize)> {
    let mut at = from;
    std::iter::from_fn(move || {
        if at >= to {
            return None;
        }
        let piece = (at - start) / PIECE;
        let upto = to.min(start + (piece + 1) * PIECE);
        let part = (piece, at, upto);
        at = upto;
        Some(part)
    })
}

/// [`Book::note`] over `books`, for a range that may span pieces.
fn note_in(books: &[Mutex<Book>], frame: u64, who: u32, start: usize, from: usize, to: usize) -> usize {
    pieces(start, from, to)
        .map(|(piece, a, b)| books[piece % books.len()].lock().unwrap_or_else(|e| e.into_inner()).note(frame, who, a, b))
        .sum()
}

/// The counts, since the last line and since the start.
const ANNOUNCED: usize = 0;
/// Announcements that met another thread's bytes of the frame, their bytes
/// that did, and the frames with one.
const MET: usize = 1;
const MET_BYTES: usize = 2;
const MET_FRAMES: usize = 3;
/// Waits for a stripe's lock behind a copy of other bytes, of the same
/// bytes, and behind a holder not seen.
const WAIT_APART: usize = 4;
const WAIT_SAME: usize = 5;
const WAIT_UNSEEN: usize = 6;
/// Meetings by the later announcement's [`Event`].
const BY_EVENT: usize = 7;
const COUNTS: usize = BY_EVENT + EVENTS;
static SINCE: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static ALL: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

fn add(at: usize, n: u64) {
    SINCE[at].fetch_add(n, Ordering::Relaxed);
    ALL[at].fetch_add(n, Ordering::Relaxed);
}

/// The last frame with a meeting, plus one.
static MET_FRAME: AtomicU64 = AtomicU64::new(0);
/// Meetings said in full so far.
static SAID: AtomicU64 = AtomicU64::new(0);

/// The events' names in the lines, by [`Event`]'s number.
const NAMES: [&str; EVENTS] = [
    "cache write-backs",
    "the frame heaps' flip",
    "transient releases",
    "transient kicks",
    "retired transient pages",
    "the material constants",
    "the record pool",
    "views' instance lists",
    "writes of ours",
];

/// This thread's number among the announcers (from 1).
fn me() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    thread_local! {
        static ME: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    ME.with(|me| {
        if me.get() == 0 {
            me.set(NEXT.fetch_add(1, Ordering::Relaxed).min(MIXED - 1));
        }
        me.get()
    })
}

/// An announcement `event` copies `[from, to)` of the heap that starts at
/// `start` side by side with others: counted, and held against what other
/// threads announced in this frame.
pub(super) fn announced(start: usize, from: usize, to: usize, event: Event) {
    let (frame, who) = (crate::frame::current(), me());
    add(ANNOUNCED, 1);
    let met = note_in(&BOOKS, frame, who, start, from, to);
    if met == 0 {
        return;
    }
    add(MET, 1);
    add(MET_BYTES, met as u64);
    add(BY_EVENT + event as usize, 1);
    if MET_FRAME.swap(frame + 1, Ordering::Relaxed) != frame + 1 {
        add(MET_FRAMES, 1);
    }
    if SAID.fetch_add(1, Ordering::Relaxed) < SAID_MOST {
        tracing::info!(
            "the fed graphics heap's meetings (LARP_FEED_MEET=1): in frame {frame}, announcer {who} states {:#x} bytes at \
             {from:#x} ({:#x} from the heap's start) at {}, {met:#x} of them announced by another thread in this frame \
             (the first {SAID_MOST} are said)",
            to - from,
            from - start,
            NAMES[event as usize],
        );
    }
}

/// What the holder of each stripe's lock copies: the range's ends from the
/// heap's start, plus one (0: no holder has said), `from` in the high half.
static HOLDERS: [AtomicU64; super::STRIPE_LOCKS] = [const { AtomicU64::new(0) }; super::STRIPE_LOCKS];

fn pack(from: usize, to: usize) -> u64 {
    let half = |v: usize| (v as u64).min(u64::from(u32::MAX) - 1) + 1;
    half(from) << 32 | half(to)
}

/// How a wait behind the holder that said `held` ([`pack`]) counts for a
/// copy of `[from, to)`.
fn wait_kind(held: u64, from: usize, to: usize) -> usize {
    if held == 0 {
        return WAIT_UNSEEN;
    }
    let mine = pack(from, to);
    let (a, b) = (held >> 32, held & 0xffff_ffff);
    let (x, y) = (mine >> 32, mine & 0xffff_ffff);
    if a < y && x < b { WAIT_SAME } else { WAIT_APART }
}

/// The lock of stripe `slot` for a copy of the range `[from, to)` (from the
/// heap's start; the whole range the announcement copies in one go, not
/// its part in this stripe): a wait for it is counted by what its holder
/// copies.
pub(super) fn lock(stripe: &'static Mutex<()>, slot: usize, from: usize, to: usize) -> std::sync::MutexGuard<'static, ()> {
    match stripe.try_lock() {
        Ok(held) => held,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            add(wait_kind(HOLDERS[slot].load(Ordering::Relaxed), from, to), 1);
            stripe.lock().unwrap_or_else(|e| e.into_inner())
        }
    }
}

/// The holder of stripe `slot`'s lock says what it copies, until dropped.
/// Made after the lock is taken and dropped before it is let go.
#[must_use]
pub(super) struct Held(usize);

impl Held {
    pub(super) fn copying(slot: usize, from: usize, to: usize) -> Held {
        HOLDERS[slot].store(pack(from, to), Ordering::Relaxed);
        Held(slot)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        HOLDERS[self.0].store(0, Ordering::Relaxed);
    }
}

/// The frame of the last line.
static LINE_FRAME: AtomicU64 = AtomicU64::new(0);

/// Behind the frame line: the count's line, once [`EVERY`] frames passed.
pub(super) fn line() {
    if on() {
        say(false);
    }
}

fn say(exit: bool) {
    let frame = crate::frame::current();
    let last = LINE_FRAME.load(Ordering::Relaxed);
    let frames = frame.saturating_sub(last);
    if !exit && frames < EVERY {
        return;
    }
    if LINE_FRAME.compare_exchange(last, frame, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let since = SINCE.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
    let all = ALL.each_ref().map(|c| c.load(Ordering::Relaxed));
    let forgot: u64 = BOOKS.iter().map(|b| b.lock().unwrap_or_else(|e| e.into_inner()).forgot).sum();
    let by = |c: &[u64; COUNTS]| {
        let by: Vec<String> = (0..EVENTS).filter(|&e| c[BY_EVENT + e] > 0).map(|e| format!("{} {}", NAMES[e], c[BY_EVENT + e])).collect();
        if by.is_empty() { "none".to_owned() } else { by.join(", ") }
    };
    let per = |v: u64| v as f64 / frames.max(1) as f64;
    tracing::info!(
        "the fed graphics heap's meetings (LARP_FEED_MEET=1){}, per frame over the last {frames} frames: {:.1} announcements \
         copied side by side, {:.3} of them over bytes another thread announced in the same frame ({:.1} bytes; {} of the \
         frames had one; by the later announcement: {}); waits for a stripe's lock: {:.2} behind a copy of other bytes, \
         {:.3} behind a copy of the same bytes, {:.3} behind a holder not seen. Since the start, {frame} frames: {} \
         announcements, {} meetings ({} bytes) in {} frames (by the later announcement: {}); stripe waits {} behind other \
         bytes, {} behind the same bytes, {} behind a holder not seen; books forgotten for their size {forgot}",
        if exit { " at the exit" } else { "" },
        per(since[ANNOUNCED]),
        per(since[MET]),
        per(since[MET_BYTES]),
        since[MET_FRAMES],
        by(&since),
        per(since[WAIT_APART]),
        per(since[WAIT_SAME]),
        per(since[WAIT_UNSEEN]),
        all[ANNOUNCED],
        all[MET],
        all[MET_BYTES],
        all[MET_FRAMES],
        by(&all),
        all[WAIT_APART],
        all[WAIT_SAME],
        all[WAIT_UNSEEN],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The spans are sorted, apart, none empty, and no two that touch are
    /// of the same announcer.
    fn sound(book: &Book) {
        for s in &book.spans {
            assert!(s.0 < s.1, "an empty span: {:?}", book.spans);
        }
        for w in book.spans.windows(2) {
            assert!(w[0].1 <= w[1].0, "spans out of order or over each other: {:?}", book.spans);
            assert!(w[0].1 < w[1].0 || w[0].2 != w[1].2, "two spans that should be one: {:?}", book.spans);
        }
    }

    #[test]
    fn ranges_apart_do_not_meet() {
        let mut book = Book::new();
        assert_eq!(book.note(1, 1, 100, 200), 0);
        assert_eq!(book.note(1, 2, 200, 300), 0, "touching is not overlapping");
        assert_eq!(book.note(1, 3, 0, 100), 0);
        assert_eq!(book.note(1, 2, 1000, 1001), 0);
        sound(&book);
        assert_eq!(book.spans, [(0, 100, 3), (100, 200, 1), (200, 300, 2), (1000, 1001, 2)]);
    }

    #[test]
    fn a_thread_does_not_meet_itself() {
        let mut book = Book::new();
        assert_eq!(book.note(1, 7, 100, 200), 0);
        assert_eq!(book.note(1, 7, 150, 250), 0);
        assert_eq!(book.note(1, 7, 100, 200), 0);
        assert_eq!(book.note(1, 7, 0, 400), 0);
        sound(&book);
        assert_eq!(book.spans, [(0, 400, 7)]);
    }

    #[test]
    fn another_threads_bytes_meet_by_the_bytes_shared() {
        let mut book = Book::new();
        assert_eq!(book.note(1, 1, 100, 200), 0);
        assert_eq!(book.note(1, 2, 150, 260), 50);
        sound(&book);
        assert_eq!(book.spans, [(100, 150, 1), (150, 200, MIXED), (200, 260, 2)]);
        // Inside one span, and over several with gaps between.
        assert_eq!(book.note(1, 2, 110, 120), 10);
        assert_eq!(book.note(1, 3, 0, 1000), 160);
        sound(&book);
        assert_eq!(book.spans, [(0, 100, 3), (100, 260, MIXED), (260, 1000, 3)]);
    }

    #[test]
    fn bytes_two_threads_announced_meet_whoever_comes_again() {
        let mut book = Book::new();
        assert_eq!(book.note(1, 1, 0, 64), 0);
        assert_eq!(book.note(1, 2, 0, 64), 64);
        // The second thread again: the first thread's announcement is
        // still another thread's of this frame.
        assert_eq!(book.note(1, 2, 0, 64), 64);
        assert_eq!(book.note(1, 1, 32, 64), 32);
        sound(&book);
    }

    #[test]
    fn a_new_frame_forgets_the_one_before() {
        let mut book = Book::new();
        assert_eq!(book.note(4, 1, 0, 64), 0);
        assert_eq!(book.note(5, 2, 0, 64), 0);
        assert_eq!(book.note(5, 1, 0, 64), 64);
        assert_eq!(book.note(6, 1, 0, 0), 0);
        assert!(book.spans.is_empty());
    }

    #[test]
    fn many_spans_are_forgotten_and_counted() {
        let mut book = Book::new();
        for i in 0..SPANS_MOST {
            // Apart, so none joins its neighbour.
            assert_eq!(book.note(1, 1, 2 * i, 2 * i + 1), 0);
        }
        assert_eq!(book.forgot, 0);
        assert_eq!(book.note(1, 2, 0, 1), 0, "forgotten with the rest");
        assert_eq!((book.forgot, book.spans.len()), (1, 1));
    }

    /// Against a plain model: for every byte, the threads that announced it
    /// in the frame.
    #[test]
    fn agrees_with_a_model_byte_by_byte() {
        const BYTES: usize = 384;
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = |below: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % below
        };
        for round in 0..200 {
            let mut book = Book::new();
            let mut model = vec![0u8; BYTES];
            let mut frame = 1;
            for _ in 0..300 {
                if next(40) == 0 {
                    frame += 1;
                    model.fill(0);
                }
                let who = 1 + next(4) as u32;
                let from = next(BYTES);
                let most = if next(4) == 0 { BYTES } else { 24 };
                let to = (from + next(most)).min(BYTES);
                let bit = 1u8 << who;
                let want = model[from..to].iter().filter(|&&m| m & !bit != 0).count();
                assert_eq!(book.note(frame, who, from, to), want, "round {round}: {who} over {from}..{to}");
                model[from..to].iter_mut().for_each(|m| *m |= bit);
                sound(&book);
                // The book holds the model's bytes, by announcer.
                let mut held = vec![0u32; BYTES];
                for &(a, b, by) in &book.spans {
                    held[a..b].fill(by);
                }
                for (at, (&h, &m)) in held.iter().zip(&model).enumerate() {
                    let want = match m.count_ones() {
                        0 => 0,
                        1 => m.trailing_zeros(),
                        _ => MIXED,
                    };
                    assert_eq!(h, want, "round {round}: byte {at}");
                }
            }
        }
    }

    #[test]
    fn a_range_is_cut_at_the_pieces_bounds() {
        let start = 0x1000;
        assert_eq!(pieces(start, start + 5, start + 5).count(), 0);
        assert_eq!(pieces(start, start + 5, start + 9).collect::<Vec<_>>(), [(0, start + 5, start + 9)]);
        assert_eq!(
            pieces(start, start + PIECE - 1, start + 3 * PIECE + 2).collect::<Vec<_>>(),
            [
                (0, start + PIECE - 1, start + PIECE),
                (1, start + PIECE, start + 2 * PIECE),
                (2, start + 2 * PIECE, start + 3 * PIECE),
                (3, start + 3 * PIECE, start + 3 * PIECE + 2),
            ]
        );
    }

    #[test]
    fn a_meeting_is_found_across_pieces_and_shared_books() {
        // Two books for four pieces: pieces 0 and 2 share one, and stay
        // apart by their addresses.
        let books = [const { Mutex::new(Book::new()) }; 2];
        let start = 0x40_0000;
        assert_eq!(note_in(&books, 1, 1, start, start + PIECE - 16, start + PIECE + 16), 0);
        assert_eq!(note_in(&books, 1, 1, start, start + 2 * PIECE, start + 2 * PIECE + 64), 0);
        assert_eq!(note_in(&books, 1, 2, start, start + PIECE - 8, start + PIECE + 8), 16);
        assert_eq!(note_in(&books, 1, 2, start, start, start + 4 * PIECE), 16 + 16 + 64);
        assert_eq!(note_in(&books, 2, 3, start, start, start + 4 * PIECE), 0);
    }

    #[test]
    fn a_wait_is_told_by_what_its_holder_copies() {
        assert_eq!(wait_kind(0, 0, 10), WAIT_UNSEEN);
        assert_eq!(wait_kind(pack(0, 10), 10, 20), WAIT_APART);
        assert_eq!(wait_kind(pack(10, 20), 0, 10), WAIT_APART);
        assert_eq!(wait_kind(pack(0, 10), 9, 20), WAIT_SAME);
        assert_eq!(wait_kind(pack(0, 1), 0, 1), WAIT_SAME, "a range from the heap's first byte is a holder seen");
        assert_eq!(wait_kind(pack(100, 200), 120, 130), WAIT_SAME);
    }

    #[test]
    fn a_held_stripe_is_cleared_when_let_go() {
        let slot = HOLDERS.len() - 1;
        {
            let _held = Held::copying(slot, 3, 9);
            assert_eq!(HOLDERS[slot].load(Ordering::Relaxed), pack(3, 9));
        }
        assert_eq!(HOLDERS[slot].load(Ordering::Relaxed), 0);
    }
}
