//! `LARP_GC_WRITEBACK_GATHER=1` with `LARP_GC_WRITEBACK_FAST=1` (off by
//! default; the study words `gw` and `nogw`): the copies of several draw
//! record builds of one thread are made together, on that thread.
//!
//! Why: a build's three copies are some 500 bytes, and what surrounds them
//! costs more than they do: the shown facts entered and left, a claim
//! written in three words and compared with every other thread's (whose
//! cache lines the other builders have just written), the wait for the
//! write-combined lines to leave the processor at the claim's end, and a
//! dozen counts, each an instruction that holds a cache line. Measured while
//! driving (12-23, 2,700 builds a frame): 3.3 ms of processor time a frame,
//! 0.3 of it the copies. Eight builds at a time pay that once.
//!
//! Why it is right: a build's bytes have to be in the card buffer before a
//! list that reads them runs, not when the build returns. The ranges a
//! thread keeps ([`Kept`]) are copied when its next build finds no room for
//! its own, and by whoever submits, ahead of the lists ([`drain`], at every
//! host submission and at the frame heaps' flip, as with
//! `LARP_GC_WRITEBACK_DEFER`). The build returned before the title recorded
//! a list that names it, let alone submitted it, so the submitting thread
//! sees the range kept. A thread that copies its own keeps the lock of its
//! ranges until the bytes have left the processor, so a submission that
//! comes meanwhile waits for them. The bytes are read from title memory at
//! the copy, inside the claim that keeps other copies of them out, as every
//! announcement reads them: of two copies of the same bytes the later one
//! still holds the later bytes. The flip's drain comes before the title
//! hands the memory out again.
//!
//! `LARP_GC_WRITEBACK_DEFER` left every copy to the submitting thread, which
//! found 8,700 ranges cold and paid for each as for an announcement of its
//! own: 2.3 ms there, and a longer frame. Here a submission finds what the
//! builders' last few builds left, and copies it the same cheap way.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use super::{Event, SHOWN, claims, mirror, snap};

/// Whether builds' copies are gathered from now on.
pub fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| {
        let on = std::env::var("LARP_GC_WRITEBACK_GATHER").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "the fed graphics heap: a thread's draw record builds are copied some eight at a time, the rest ahead of each \
                 submission (LARP_GC_WRITEBACK_GATHER=1; off by default)"
            );
        }
        on
    });
    if on { !crate::perfprobe::word("nogw") } else { crate::perfprobe::word("gw") }
}

/// Ranges a thread keeps, at most: eight builds of three.
const MOST: usize = 24;

/// Ranges `[a, b)`, in the order they were announced.
struct Ranges {
    ranges: [(usize, usize); MOST],
    n: usize,
    /// How many builds they are of.
    builds: u64,
    /// Whether the thread's bit of [`Keeping::bits`] was set since the last
    /// look at its ranges ([`Keeping::look`]).
    said: bool,
}

impl Ranges {
    /// Gives all of them to `copy`, with the builds they are of; none are
    /// kept after it.
    fn hand(&mut self, copy: impl Fn(&mut [(usize, usize)], u64)) {
        let n = std::mem::take(&mut self.n);
        copy(&mut self.ranges[..n], std::mem::take(&mut self.builds));
    }
}

/// What one thread keeps, on cache lines of its own.
#[repr(align(128))]
struct Kept(Mutex<Ranges>);

/// What `SLOTS` threads keep (by a thread's slot of the shown facts).
struct Keeping<const SLOTS: usize, const WORDS: usize> {
    kept: [Kept; SLOTS],
    /// The slots whose threads kept something since the last look, a bit
    /// each: a look visits those and reads no other thread's lines.
    bits: [AtomicU64; WORDS],
    /// Held by a look, from the bits it takes to the last copy: another look
    /// finds the bits gone only once the bytes are in the card buffer.
    looking: Mutex<()>,
}

impl<const SLOTS: usize, const WORDS: usize> Keeping<SLOTS, WORDS> {
    const fn new() -> Self {
        Keeping {
            kept: [const { Kept(Mutex::new(Ranges { ranges: [(0, 0); MOST], n: 0, builds: 0, said: false })) }; SLOTS],
            bits: [const { AtomicU64::new(0) }; WORDS],
            looking: Mutex::new(()),
        }
    }

    /// The ranges (address, length) of one build, [`MOST`] at most, kept for
    /// the thread that owns `slot`; what it kept before goes to `copy` first
    /// if there is no room.
    fn keep(&self, slot: usize, ranges: impl ExactSizeIterator<Item = (usize, usize)>, copy: impl Fn(&mut [(usize, usize)], u64)) {
        let mut kept = self.kept[slot].0.lock().unwrap_or_else(PoisonError::into_inner);
        if kept.n + ranges.len() > MOST {
            kept.hand(copy);
        }
        for (address, len) in ranges.filter(|r| r.1 != 0) {
            let n = kept.n;
            kept.ranges[n] = (address, address.saturating_add(len));
            kept.n += 1;
        }
        kept.builds += 1;
        // (Before the build returns, so before a list that names it is
        // submitted: that submission finds the bit, or a look under way that
        // took it, which waits for the lock held here.)
        if !std::mem::replace(&mut kept.said, true) {
            self.bits[slot / 64].fetch_or(1 << (slot % 64), Ordering::AcqRel);
        }
    }

    /// Every range kept before goes to `copy`, or has been copied, when this
    /// returns.
    fn look(&self, copy: impl Fn(&mut [(usize, usize)], u64)) {
        let _one = self.looking.lock().unwrap_or_else(PoisonError::into_inner);
        for (at, word) in self.bits.iter().enumerate() {
            if word.load(Ordering::Acquire) == 0 {
                continue;
            }
            let mut bits = word.swap(0, Ordering::AcqRel);
            while bits != 0 {
                let slot = at * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let mut kept = self.kept[slot].0.lock().unwrap_or_else(PoisonError::into_inner);
                kept.said = false;
                kept.hand(&copy);
            }
        }
    }
}

static KEEPING: Keeping<{ snap::SLOTS }, { snap::SLOTS.div_ceil(64) }> = Keeping::new();

/// Set before the first range is kept: until then a submission looks at
/// nothing.
static EVER: AtomicBool = AtomicBool::new(false);

/// The announcements `ranges` of one build that has returned: kept, or
/// copied now where that cannot be ([`super::written_batch`]).
pub fn gather(ranges: &[(usize, usize, Event)]) {
    // (Only once the heap's copy is one the processor writes in place: an
    // announcement that has to make upload memory is not made under the lock
    // a submission waits for.)
    if ranges.len() <= MOST
        && super::claims_go()
        && (super::fed_directly() || mirror::made())
        && let Some(slot) = snap::slot(&SHOWN)
    {
        if !EVER.load(Ordering::Relaxed) {
            EVER.store(true, Ordering::SeqCst);
        }
        KEEPING.keep(slot, ranges.iter().map(|&(address, len, _)| (address, len)), copy);
        return;
    }
    super::written_batch(ranges);
}

/// Every range kept so far is in the card buffer when this returns.
pub fn drain() {
    if EVER.load(Ordering::Relaxed) {
        KEEPING.look(copy);
    }
}

/// The ranges `ranges` of `builds` builds into the card buffer.
fn copy(ranges: &mut [(usize, usize)], mut builds: u64) {
    ranges.sort_unstable();
    let mut rest = &ranges[..];
    while !rest.is_empty() {
        let mut spans = [(0, 0); claims::MOST];
        let (taken, used) = near(rest, &mut spans);
        let (group, after) = rest.split_at(taken);
        if !super::written_near(group, &spans[..used], std::mem::take(&mut builds)) {
            // (Another copy meets a span, or the card owns some of it: each
            // few by themselves, under their stripes' locks at worst.)
            for few in group.chunks(claims::MOST) {
                let mut each = [(0, 0, Event::WriteBack); claims::MOST];
                for (to, &(a, b)) in each.iter_mut().zip(few) {
                    *to = (a, b - a, Event::WriteBack);
                }
                super::written_batch(&each[..few.len()]);
            }
        }
        rest = after;
    }
}

/// The widest gap between two ranges claimed as one span: a thread's builds
/// take their blocks from the title's frame heaps one behind the other, the
/// few bytes between them being theirs too.
const GAP: usize = 4096;

/// The first ranges of `ranges` (sorted) that lie in as many spans as
/// `spans` has room for: how many ranges, how many spans.
fn near(ranges: &[(usize, usize)], spans: &mut [(usize, usize); claims::MOST]) -> (usize, usize) {
    let mut used = 0;
    for (i, &(a, b)) in ranges.iter().enumerate() {
        if used > 0 {
            let last = &mut spans[used - 1];
            let end = last.1.max(b);
            if a <= last.1.saturating_add(GAP) && end - last.0 <= claims::LONGEST {
                last.1 = end;
                continue;
            }
        }
        if used == spans.len() {
            return (i, used);
        }
        spans[used] = (a, b);
        used += 1;
    }
    (ranges.len(), used)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Six threads build records and publish them, two submit: a submission
    /// finds in the card's bytes every record published before it looked,
    /// as it was then or later.
    #[test]
    fn a_submission_finds_every_build_that_returned_before_it() {
        const THREADS: usize = 6;
        const EACH: usize = 256;
        const ROUNDS: u64 = 40;
        static KEEPING: Keeping<70, 2> = Keeping::new();
        let words = || (0..THREADS * EACH).map(|_| AtomicU64::new(0)).collect::<Vec<_>>();
        let (title, card) = (words(), words());
        // By thread, how many builds have returned.
        let returned: Vec<AtomicU64> = (0..THREADS).map(|_| AtomicU64::new(0)).collect();
        let copy = |ranges: &mut [(usize, usize)], _: u64| {
            for &mut (a, b) in ranges {
                for at in a..b {
                    card[at - 1].store(title[at - 1].load(Ordering::Relaxed), Ordering::Relaxed);
                }
            }
        };
        std::thread::scope(|scope| {
            for thread in 0..THREADS {
                let (title, returned, copy) = (&title, &returned, &copy);
                scope.spawn(move || {
                    for build in 0..ROUNDS * EACH as u64 {
                        let at = thread * EACH + build as usize % EACH;
                        title[at].store(build + 1, Ordering::Relaxed);
                        // (Slots in both words of bits; addresses from 1.)
                        KEEPING.keep(thread * 13, [(at + 1, 1), (at + 1, 0), (at + 1, 1)].into_iter(), copy);
                        returned[thread].store(build + 1, Ordering::Release);
                    }
                });
            }
            for _ in 0..2 {
                let (card, returned, copy) = (&card, &returned, &copy);
                scope.spawn(move || {
                    loop {
                        let seen: Vec<u64> = returned.iter().map(|r| r.load(Ordering::Acquire)).collect();
                        KEEPING.look(copy);
                        for (thread, &n) in seen.iter().enumerate() {
                            // The last builds of each record there is.
                            for build in n.saturating_sub(EACH as u64)..n {
                                let is = card[thread * EACH + build as usize % EACH].load(Ordering::Relaxed);
                                assert!(is > build, "thread {thread}, build {build}: the card has {is}");
                            }
                        }
                        if seen.iter().all(|&n| n == ROUNDS * EACH as u64) {
                            break;
                        }
                    }
                });
            }
        });
    }

    #[test]
    fn near_ranges_share_a_span_and_far_ones_do_not() {
        let mut spans = [(0, 0); claims::MOST];
        let ranges = [(0x1000, 0x1100), (0x1180, 0x1200), (0x1100, 0x1120), (0x9000, 0x9010)];
        let mut sorted = ranges;
        sorted.sort_unstable();
        assert_eq!(near(&sorted, &mut spans), (4, 2));
        assert_eq!(spans[..2], [(0x1000, 0x1200), (0x9000, 0x9010)]);
        // A range inside the one before does not shorten the span.
        assert_eq!(near(&[(100, 900), (200, 300), (901, 902)], &mut spans), (3, 1));
        assert_eq!(spans[0], (100, 902));
        // More places than spans: the rest is left for the next group.
        let far: Vec<_> = (0..6).map(|i| (i << 20 | 1, i << 20 | 9)).collect();
        assert_eq!(near(&far, &mut spans), (claims::MOST, claims::MOST));
        assert_eq!(near(&far[claims::MOST..], &mut spans), (2, 2));
        // A span is never longer than a claim can say.
        let long: Vec<_> = (0..40).map(|i| (0x10_0000 + i * 4000, 0x10_0000 + i * 4000 + 100)).collect();
        let (taken, used) = near(&long, &mut spans);
        assert!(spans[..used].iter().all(|&(a, b)| claims::claimable(a, b)));
        assert!(taken > 16, "{taken}");
        // Every range taken lies in a span.
        assert!(long[..taken].iter().all(|&(a, b)| spans[..used].iter().any(|&(x, y)| x <= a && b <= y)));
        assert_eq!(near(&[], &mut spans), (0, 0));
    }
}
