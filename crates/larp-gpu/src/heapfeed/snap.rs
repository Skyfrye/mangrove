//! `LARP_FEED_SNAPSHOT=1` with `LARP_FEED_PARALLEL=1`: what an announcement
//! reads of the feed's state, shown where it is read with no lock (off by
//! default).
//!
//! With `LARP_FEED_PARALLEL` alone every announcement still takes the gate
//! for reading and the feed's lock to read where the heap is, where its
//! card buffer is mapped and which ranges the card alone writes: two locks
//! whose words all the announcing threads write. Here those facts are one
//! value that does not change once shown ([`Snap`]); a section of the
//! feed's lock takes it away while it runs and shows the facts again as it
//! ends, and an announcement reads it between two writes of a word of its
//! own thread ([`Slot`]). No word is written by two announcing threads.
//!
//! What the gate gave is kept. A reader marks itself under way, then reads
//! what is shown; a section takes away what is shown, then looks at every
//! reader's mark ([`Board::close`]). Both steps are sequentially
//! consistent, so one of the two sees the other: a reader that got the
//! value from before the section is seen under way and waited for, and a
//! reader the section did not see finds nothing shown and goes the gate's
//! way, where it waits for the section's end as before. So no announcement
//! is under way inside a section, every one begun before it is whole, and
//! none reads facts a section has replaced.

use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};

/// What an announcement reads of the feed: never changed once shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Snap {
    /// The heap's title memory `[start, end)`.
    pub(super) start: usize,
    pub(super) end: usize,
    /// Where the card buffer is mapped, and its bytes.
    pub(super) direct: usize,
    pub(super) bytes: u64,
    /// The ranges the card alone writes, sorted and apart.
    pub(super) cards_own: Vec<(usize, usize)>,
}

/// Announcing threads with a slot of their own, at most: a thread beyond
/// them goes the gate's way.
pub(super) const SLOTS: usize = 256;

/// One announcing thread's words, on cache lines of their own.
#[repr(align(128))]
struct Slot<const TALLIES: usize> {
    /// Odd while the thread reads what is shown and copies by it; one more
    /// at each start and each end, so it never holds a value twice.
    state: AtomicU64,
    /// The thread's counts, in place of counts all threads write.
    tally: [AtomicU64; TALLIES],
}

/// The shown value's word, on a cache line of its own: read by every
/// announcement, written only by sections of the feed's lock.
#[repr(align(128))]
struct Shown(AtomicPtr<Snap>);

/// The shown value and the readers' slots.
pub(super) struct Board<const TALLIES: usize> {
    shown: Shown,
    /// Slots given out so far (may pass [`SLOTS`]).
    claimed: AtomicUsize,
    slots: [Slot<TALLIES>; SLOTS],
}

/// A reader under way: what is shown, until dropped.
#[must_use]
pub(super) struct Reading<'a> {
    state: &'a AtomicU64,
    snap: &'a Snap,
}

impl std::ops::Deref for Reading<'_> {
    type Target = Snap;
    fn deref(&self) -> &Snap {
        self.snap
    }
}

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        self.state.fetch_add(1, Ordering::SeqCst);
    }
}

impl<const TALLIES: usize> Board<TALLIES> {
    pub(super) const fn new() -> Board<TALLIES> {
        Board {
            shown: Shown(AtomicPtr::new(std::ptr::null_mut())),
            claimed: AtomicUsize::new(0),
            slots: [const { Slot { state: AtomicU64::new(0), tally: [const { AtomicU64::new(0) }; TALLIES] } }; SLOTS],
        }
    }

    /// A slot for a thread that has none yet, to be used by that thread
    /// alone from now on; none are left after [`SLOTS`].
    pub(super) fn claim(&self) -> Option<usize> {
        // Before the slot's first mark, so a section that does not look at
        // this slot took the shown value away before the mark ([`close`]).
        let slot = self.claimed.fetch_add(1, Ordering::SeqCst);
        (slot < SLOTS).then_some(slot)
    }

    /// How many slots have been given out (may pass [`SLOTS`]).
    pub(super) fn claimed(&self) -> usize {
        self.claimed.load(Ordering::SeqCst)
    }

    /// The thread that owns `slot` begins to read: what is shown, held
    /// until the answer is dropped; nothing if a section of the feed's lock
    /// runs or nothing is to be shown (the caller then goes the gate's
    /// way). Not to be asked again by the thread while it holds an answer.
    pub(super) fn enter(&self, slot: usize) -> Option<Reading<'_>> {
        let state = &self.slots[slot].state;
        // Under way first, then the read: see the module's words.
        state.fetch_add(1, Ordering::SeqCst);
        let shown = self.shown.0.load(Ordering::SeqCst);
        if shown.is_null() {
            state.fetch_add(1, Ordering::SeqCst);
            return None;
        }
        // SAFETY: `shown` was made by `Box::into_raw` in [`Board::show`]
        // and is freed only by the holder of what [`Board::close`]
        // returned. That `close` took it out of the shown word after this
        // thread's mark (it was still there at the load above, which came
        // after the mark), so it finds this slot's state odd or already
        // moved on, and returns only once the state has moved past the
        // value this read runs under: after the answer is dropped.
        Some(Reading { state, snap: unsafe { &*shown } })
    }

    /// A section of the feed's lock begins (one at a time: its caller holds
    /// the feed's lock until after [`Board::show`]): nothing is shown from
    /// now on, and it comes back when no reader that got the value before
    /// is under way. What was shown, now the caller's alone.
    pub(super) fn close(&self) -> Option<Box<Snap>> {
        let old = self.shown.0.swap(std::ptr::null_mut(), Ordering::SeqCst);
        let claimed = self.claimed.load(Ordering::SeqCst).min(SLOTS);
        for slot in &self.slots[..claimed] {
            let seen = slot.state.load(Ordering::SeqCst);
            if seen & 1 == 0 {
                // At rest: its next read comes after the swap above.
                continue;
            }
            // Under way: until that read has ended (the state never holds
            // `seen` again). A read that began after the swap is waited for
            // too, for as long as it finds nothing shown: no time at all.
            let mut turns = 0u32;
            while slot.state.load(Ordering::SeqCst) == seen {
                turns += 1;
                if turns < 128 {
                    std::hint::spin_loop();
                } else {
                    std::thread::yield_now();
                }
            }
        }
        // SAFETY: made by `Box::into_raw` in [`Board::show`], taken out of
        // the shown word by this call alone, and no reader holds it now.
        (!old.is_null()).then(|| unsafe { Box::from_raw(old) })
    }

    /// The section that called [`Board::close`] ends: `snap` is shown
    /// (nothing: every announcement goes the gate's way).
    pub(super) fn show(&self, snap: Option<Box<Snap>>) {
        let old = self.shown.0.swap(snap.map_or(std::ptr::null_mut(), Box::into_raw), Ordering::SeqCst);
        debug_assert!(old.is_null(), "shown twice with no close between");
    }

    /// The thread that owns `slot` counts `n` at `at` of its tally.
    pub(super) fn tally(&self, slot: usize, at: usize, n: u64) {
        self.slots[slot].tally[at].fetch_add(n, Ordering::Relaxed);
    }

    /// Every thread's tally at `at` since it was last taken.
    pub(super) fn taken(&self, at: usize) -> u64 {
        let claimed = self.claimed.load(Ordering::Relaxed).min(SLOTS);
        self.slots[..claimed].iter().map(|s| s.tally[at].swap(0, Ordering::Relaxed)).sum()
    }
}

impl<const TALLIES: usize> Drop for Board<TALLIES> {
    fn drop(&mut self) {
        let shown = *self.shown.0.get_mut();
        if !shown.is_null() {
            // SAFETY: made by `Box::into_raw` in [`Board::show`]; no reader
            // is left (a reader borrows the board).
            drop(unsafe { Box::from_raw(shown) });
        }
    }
}

/// Whether announcements read the shown value: set once, where
/// `LARP_FEED_PARALLEL` is read ([`init`]).
static ON: AtomicBool = AtomicBool::new(false);

pub(super) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// `LARP_FEED_PARALLEL=1` is set: reads `LARP_FEED_SNAPSHOT` (once: its
/// caller runs once, before the feed's lock is first taken with the gate).
pub(super) fn init() {
    if !std::env::var("LARP_FEED_SNAPSHOT").is_ok_and(|v| v.trim() == "1") {
        return;
    }
    ON.store(true, Ordering::SeqCst);
    tracing::info!(
        "the fed graphics heap: announcements read where the heap is and the card's own ranges with no lock \
         (LARP_FEED_SNAPSHOT=1; off by default: under the feed's lock, behind the gate)"
    );
}

/// This thread's slot of `board` (the feed's one board), claimed at its
/// first announcement; none if none were left.
pub(super) fn slot<const TALLIES: usize>(board: &Board<TALLIES>) -> Option<usize> {
    const UNASKED: usize = usize::MAX;
    const NONE_LEFT: usize = usize::MAX - 1;
    thread_local! {
        static MINE: std::cell::Cell<usize> = const { std::cell::Cell::new(UNASKED) };
    }
    MINE.with(|mine| {
        if mine.get() == UNASKED {
            mine.set(board.claim().unwrap_or(NONE_LEFT));
        }
        (mine.get() != NONE_LEFT).then(|| mine.get())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::Ordering::SeqCst;

    type TestBoard = Board<4>;

    fn snap(of: usize) -> Snap {
        // Every field follows from `of`, so a value put together from two
        // of them is told ([`whole`]).
        Snap {
            start: of,
            end: of + 0x1000,
            direct: of ^ 0x5555,
            bytes: of as u64 * 3,
            cards_own: (0..of % 7 + 1).map(|i| (of + i, of + i + 1)).collect(),
        }
    }

    fn whole(s: &Snap) -> bool {
        *s == snap(s.start)
    }

    #[test]
    fn nothing_is_read_until_shown_and_none_after_a_close() {
        let board = Box::new(TestBoard::new());
        let slot = board.claim().unwrap();
        assert!(board.enter(slot).is_none());
        assert_eq!(board.slots[slot].state.load(SeqCst), 2, "at rest again");
        assert!(board.close().is_none());
        board.show(Some(Box::new(snap(9))));
        {
            let read = board.enter(slot).unwrap();
            assert_eq!(*read, snap(9));
            assert_eq!(board.slots[slot].state.load(SeqCst) & 1, 1, "under way while held");
        }
        assert_eq!(board.slots[slot].state.load(SeqCst) & 1, 0);
        assert_eq!(board.close().as_deref(), Some(&snap(9)));
        assert!(board.enter(slot).is_none());
        board.show(None);
        assert!(board.enter(slot).is_none());
    }

    #[test]
    fn slots_run_out() {
        let board = Box::new(TestBoard::new());
        for want in 0..SLOTS {
            assert_eq!(board.claim(), Some(want));
        }
        assert_eq!(board.claim(), None);
        assert_eq!(board.claim(), None);
        // A section looks at no more slots than there are.
        assert!(board.close().is_none());
        board.show(None);
    }

    #[test]
    fn tallies_are_summed_and_taken() {
        let board = Box::new(TestBoard::new());
        let (a, b) = (board.claim().unwrap(), board.claim().unwrap());
        board.tally(a, 1, 5);
        board.tally(b, 1, 7);
        board.tally(b, 3, 1);
        assert_eq!((board.taken(1), board.taken(3), board.taken(0)), (12, 1, 0));
        assert_eq!(board.taken(1), 0);
    }

    #[test]
    fn a_close_waits_for_a_reader_under_way() {
        let board = Box::new(TestBoard::new());
        board.show(Some(Box::new(snap(3))));
        let (held, done) = (AtomicBool::new(false), AtomicBool::new(false));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let slot = board.claim().unwrap();
                let read = board.enter(slot).unwrap();
                held.store(true, SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(100));
                assert!(whole(&read), "still whole while a close waits");
                done.store(true, SeqCst);
                drop(read);
            });
            while !held.load(SeqCst) {
                std::thread::yield_now();
            }
            let old = board.close();
            assert!(done.load(SeqCst), "the close came back while a reader held the value");
            assert_eq!(old.as_deref(), Some(&snap(3)));
            board.show(None);
        });
    }

    /// Many readers against sections that replace the value: a reader never
    /// holds a value while a section runs, never a replaced one, never one
    /// put together from two, and the sections never wait for ever.
    #[test]
    fn many_threads_never_read_inside_a_section_or_a_replaced_value() {
        const READERS: usize = 12;
        const WRITERS: usize = 3;
        const SECTIONS: usize = 4000;
        let board = Box::new(TestBoard::new());
        // The feed's lock: the sections' turn, and the value that is true.
        let feed = Mutex::new(1usize);
        // What is true now (0 while a section runs).
        let truth = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let (read, missed) = (AtomicU64::new(0), AtomicU64::new(0));
        {
            let now = feed.lock().unwrap();
            assert!(board.close().is_none());
            board.show(Some(Box::new(snap(*now))));
            truth.store(*now, SeqCst);
        }
        std::thread::scope(|scope| {
            for reader in 0..READERS {
                let (board, truth, stop, read, missed) = (&board, &truth, &stop, &read, &missed);
                scope.spawn(move || {
                    let slot = board.claim().unwrap();
                    let mut turn = reader;
                    while !stop.load(SeqCst) {
                        turn += 1;
                        let Some(s) = board.enter(slot) else {
                            missed.fetch_add(1, SeqCst);
                            // The gate's way would wait for the section here.
                            std::thread::yield_now();
                            continue;
                        };
                        assert!(whole(&s), "a value put together from two: {:?}", *s);
                        assert_eq!(truth.load(SeqCst), s.start, "a replaced value, or one read inside a section");
                        // Some readers hold it for a while, as a long copy does.
                        match turn % 16 {
                            0 => std::thread::yield_now(),
                            1 => std::thread::sleep(std::time::Duration::from_micros(50)),
                            _ => {}
                        }
                        assert!(whole(&s));
                        assert_eq!(truth.load(SeqCst), s.start, "a section ran while a reader held the value");
                        board.tally(slot, 0, 1);
                        read.fetch_add(1, SeqCst);
                    }
                });
            }
            let writers: Vec<_> = (0..WRITERS)
                .map(|writer| {
                    let (board, truth, feed) = (&board, &truth, &feed);
                    scope.spawn(move || {
                        for section in 0..SECTIONS {
                            let mut now = feed.lock().unwrap();
                            let old = board.close();
                            truth.store(0, SeqCst);
                            assert_eq!(old.as_deref(), Some(&snap(*now)), "what was shown is what the last section showed");
                            // Every third section changes nothing and shows
                            // the same value again, as most sections do.
                            let next = if (section + writer) % 3 == 0 {
                                old
                            } else {
                                drop(old);
                                *now += 1;
                                Some(Box::new(snap(*now)))
                            };
                            truth.store(*now, SeqCst);
                            board.show(next);
                            drop(now);
                            if section % 64 == 0 {
                                std::thread::yield_now();
                            }
                        }
                    })
                })
                .collect();
            for writer in writers {
                writer.join().unwrap();
            }
            stop.store(true, SeqCst);
        });
        let read = read.load(SeqCst);
        assert!(read > 0, "no reader ever read the value");
        assert_eq!(board.taken(0), read);
        assert_eq!(*feed.lock().unwrap(), 1 + WRITERS * SECTIONS - (0..WRITERS).map(|w| (0..SECTIONS).filter(|s| (s + w) % 3 == 0).count()).sum::<usize>());
        let _ = missed;
    }
}
