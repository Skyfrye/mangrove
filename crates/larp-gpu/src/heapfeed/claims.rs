//! `LARP_GC_WRITEBACK_FAST=1` with `LARP_FEED_PARALLEL=1` and
//! `LARP_FEED_SNAPSHOT=1`: the copies of one draw record build go into the
//! card buffer under a claim of their byte ranges, with no lock (off by
//! default).
//!
//! The stripes' locks ([`super::STRIPES`]) keep two copies of the same
//! bytes in order, but a stripe is 64 KiB and the title's job threads all
//! build their draw records in the same few KiB of a frame heap at once:
//! measured at the night street, an announcement waited 2,100 to 2,700
//! cycles for its stripe's lock and spent 500 letting it go, for a copy of
//! 400 to 900. Here a thread says which bytes it copies in words of its
//! own ([`Mine`]) and looks at the other threads' words: ranges that do not
//! meet are copied side by side.
//!
//! What the stripes' locks gave is kept, for any two copies of bytes that
//! meet:
//! - two claims: each thread writes its claim, then reads the others', both
//!   steps sequentially consistent, so at least one of the two sees the
//!   other. Who sees another's claim on its bytes takes its own away and
//!   copies under the stripes' locks instead ([`Claims::claim`] is false);
//! - a claim and a copy under a stripe's lock: the copy under the lock
//!   writes its bytes' range in the lock's word ([`Claims::lock_taken`]),
//!   then waits for every claim that meets it to go; a claim is written,
//!   then the words of its stripes' locks are read, and it is taken away
//!   if one meets it. Again one of the two sees the other;
//! - two copies under a stripe's lock: the lock, as before.
//!
//! A claim is held only while its bytes are copied (no lock is taken and
//! nothing is waited for under it), so a wait for one is short and nothing
//! waits in a ring. A thread whose claim was refused may claim again.

use std::sync::atomic::{AtomicU64, Ordering};

/// Ranges in one claim, at most.
pub(super) const MOST: usize = 4;

/// A range in a word is no longer than this (its length less one is kept
/// in 16 bits): a stripe, so a claim's range touches two stripes at most.
pub(super) const LONGEST: usize = 1 << 16;

/// One thread's claim, on cache lines of its own: each word a range
/// (address above, length less one in the low 16 bits), 0 for none.
#[repr(align(128))]
struct Mine([AtomicU64; MOST]);

/// The claims of `SLOTS` threads over a heap whose stripes are kept by
/// `LOCKS` locks.
pub(super) struct Claims<const SLOTS: usize, const LOCKS: usize> {
    /// The range a copy under this stripes' lock copies now; 0 for none.
    locked: [AtomicU64; LOCKS],
    mine: [Mine; SLOTS],
}

fn pack(a: usize, b: usize) -> u64 {
    (a as u64) << 16 | (b - a - 1) as u64
}

/// The range of a word that is not 0.
fn unpack(word: u64) -> (usize, usize) {
    let a = (word >> 16) as usize;
    (a, a + (word & 0xffff) as usize + 1)
}

/// Whether the range of `word` (none if 0) meets one of `ranges`.
fn meets(word: u64, ranges: &[(usize, usize)]) -> bool {
    let (oa, ob) = unpack(word);
    word != 0 && ranges.iter().any(|&(a, b)| a < ob && oa < b)
}

/// Whether `[a, b)` can be in a word.
pub(super) fn claimable(a: usize, b: usize) -> bool {
    0 < a && a < b && b - a <= LONGEST && (b as u64) < 1 << 48
}

impl<const SLOTS: usize, const LOCKS: usize> Claims<SLOTS, LOCKS> {
    pub(super) const fn new() -> Claims<SLOTS, LOCKS> {
        Claims {
            locked: [const { AtomicU64::new(0) }; LOCKS],
            mine: [const { Mine([const { AtomicU64::new(0) }; MOST]) }; SLOTS],
        }
    }

    /// The locks of the stripes `[a, b)` touches (the same twice for one
    /// stripe), in a heap from `start` with stripes of `stripe` bytes.
    fn locks(a: usize, b: usize, start: usize, stripe: usize) -> [usize; 2] {
        [((a - start) / stripe) % LOCKS, ((b - 1 - start) / stripe) % LOCKS]
    }

    /// The thread that owns `slot` (and holds no claim) claims `ranges`
    /// ([`claimable`], [`MOST`] at most, in the heap from `start`): true
    /// if it may copy them now, until [`Claims::release`]; false, with
    /// nothing claimed, if another claim or a copy under a stripe's lock
    /// meets them. `slots`: how many slots have an owner, asked after the
    /// claim is written.
    pub(super) fn claim(&self, slot: usize, slots: impl FnOnce() -> usize, ranges: &[(usize, usize)], start: usize, stripe: usize) -> bool {
        let mine = &self.mine[slot].0;
        for (word, &(a, b)) in mine.iter().zip(ranges) {
            word.store(pack(a, b), Ordering::SeqCst);
        }
        // Written first, then the looks: see the module's words.
        let mut met = ranges.iter().any(|&(a, b)| {
            Self::locks(a, b, start, stripe).iter().any(|&lock| meets(self.locked[lock].load(Ordering::SeqCst), ranges))
        });
        if !met {
            let slots = slots().min(SLOTS);
            met = self.mine[..slots]
                .iter()
                .enumerate()
                .any(|(other, theirs)| other != slot && theirs.0.iter().any(|word| meets(word.load(Ordering::SeqCst), ranges)));
        }
        if met {
            self.release(slot, ranges.len());
        }
        !met
    }

    /// The thread that owns `slot` has copied its claim of `ranges` ranges.
    pub(super) fn release(&self, slot: usize, ranges: usize) {
        for word in &self.mine[slot].0[..ranges] {
            word.store(0, Ordering::SeqCst);
        }
    }

    /// The caller holds lock `lock` of the stripes and is about to copy
    /// `[a, b)` ([`claimable`], in a stripe of that lock) under it: comes
    /// back when no claim meets those bytes, and none does until
    /// [`Claims::lock_left`]. `slots` as for [`Claims::claim`], asked
    /// after the lock's word is written.
    pub(super) fn lock_taken(&self, lock: usize, slots: impl FnOnce() -> usize, a: usize, b: usize) {
        self.locked[lock].store(pack(a, b), Ordering::SeqCst);
        let slots = slots().min(SLOTS);
        for theirs in &self.mine[..slots] {
            for word in &theirs.0 {
                let mut turns = 0u32;
                while meets(word.load(Ordering::SeqCst), &[(a, b)]) {
                    turns += 1;
                    if turns < 128 {
                        std::hint::spin_loop();
                    } else {
                        std::thread::yield_now();
                    }
                }
            }
        }
    }

    /// The copy under lock `lock` is done (before the lock is let go).
    pub(super) fn lock_left(&self, lock: usize) {
        self.locked[lock].store(0, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    const STRIPE: usize = 64;
    const START: usize = 0x1000;
    type TestClaims = Claims<16, 8>;

    #[test]
    fn a_range_is_kept_whole_in_a_word() {
        for (a, b) in [(1, 2), (0x43ea_0000, 0x43ea_00c8), (0x7fff_ffff_0000, 0x7fff_ffff_ffff)] {
            assert!(claimable(a, b));
            assert_eq!(unpack(pack(a, b)), (a, b));
            assert_ne!(pack(a, b), 0);
        }
        assert!(!claimable(5, 5));
        assert!(claimable(0x1000, 0x1000 + LONGEST));
        assert_eq!(unpack(pack(0x1000, 0x1000 + LONGEST)), (0x1000, 0x1000 + LONGEST));
        assert!(!claimable(0x1000, 0x1001 + LONGEST));
        assert!(!claimable(0, 8));
        assert!(!claimable(1 << 48, (1 << 48) + 8));
    }

    #[test]
    fn claims_that_meet_are_refused_and_others_are_not() {
        let claims = Box::new(TestClaims::new());
        let at = |a: usize, b: usize| (START + a, START + b);
        assert!(claims.claim(0, || 3, &[at(0, 10), at(40, 50)], START, STRIPE));
        assert!(claims.claim(1, || 3, &[at(10, 40)], START, STRIPE), "between the two, touching neither");
        assert!(!claims.claim(2, || 3, &[at(100, 120), at(49, 60)], START, STRIPE));
        assert!(claims.mine[2].0.iter().all(|w| w.load(SeqCst) == 0), "a refused claim is taken away whole");
        claims.release(0, 2);
        assert!(claims.claim(2, || 3, &[at(100, 120), at(49, 60)], START, STRIPE));
        claims.release(1, 1);
        claims.release(2, 2);
        // A copy under a stripe's lock refuses the claims that meet its
        // bytes and no others.
        let (a, b) = at(STRIPE, STRIPE + 8);
        claims.lock_taken(1, || 3, a, b);
        assert!(!claims.claim(0, || 3, &[at(STRIPE + 7, STRIPE + 12)], START, STRIPE));
        assert!(!claims.claim(0, || 3, &[at(4, 6), at(STRIPE - 2, STRIPE + 1)], START, STRIPE), "its second stripe");
        assert!(claims.claim(0, || 3, &[at(STRIPE + 8, STRIPE + 12), at(STRIPE - 2, STRIPE)], START, STRIPE));
        claims.lock_left(1);
        assert!(claims.claim(1, || 3, &[at(STRIPE, STRIPE + 4)], START, STRIPE));
    }

    #[test]
    fn a_copy_under_a_lock_waits_for_a_claim_of_its_stripe() {
        let claims = Box::new(TestClaims::new());
        let (held, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                assert!(claims.claim(0, || 1, &[(START + 3 * STRIPE + 1, START + 3 * STRIPE + 9)], START, STRIPE));
                held.store(1, SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(100));
                done.store(1, SeqCst);
                claims.release(0, 1);
            });
            while held.load(SeqCst) == 0 {
                std::thread::yield_now();
            }
            claims.lock_taken(3, || 1, START + 3 * STRIPE + 9, START + 3 * STRIPE + 20);
            assert_eq!(done.load(SeqCst), 0, "a claim of other bytes is not waited for");
            claims.lock_left(3);
            claims.lock_taken(3, || 1, START + 3 * STRIPE, START + 3 * STRIPE + 2);
            assert_eq!(done.load(SeqCst), 1, "the copy under the lock began while the claim was held");
            claims.lock_left(3);
        });
    }

    /// Threads write cells of a "title memory" and then copy them to a
    /// "card buffer", by a claim or under the stripes' locks, over ranges
    /// that meet all the time. A copy is a read of each cell and, after a
    /// pause, its write: where two copies of a cell ran at once, the one
    /// that read first could write last and leave old bytes. Every cell's
    /// last write is followed by its writer's copy, so in the end the card
    /// buffer holds title memory exactly.
    #[test]
    fn many_threads_leave_the_last_bytes_in_the_card_buffer() {
        const THREADS: usize = 8;
        const CELLS: usize = 4 * STRIPE;
        const ROUNDS: usize = 30_000;
        let claims = Box::new(TestClaims::new());
        let locks: Vec<Mutex<()>> = (0..8).map(|_| Mutex::new(())).collect();
        let title: Vec<AtomicU64> = (0..CELLS).map(|_| AtomicU64::new(0)).collect();
        let card: Vec<AtomicU64> = (0..CELLS).map(|_| AtomicU64::new(0)).collect();
        let slots = AtomicUsize::new(0);
        let (by_claim, refused) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let copy = |a: usize, b: usize, pause: bool| {
            for cell in a..b {
                let read = title[cell].load(SeqCst);
                if pause {
                    std::thread::yield_now();
                }
                card[cell].store(read, SeqCst);
            }
        };
        std::thread::scope(|scope| {
            for thread in 0..THREADS {
                let (claims, locks, title, slots, by_claim, refused, copy) = (&claims, &locks, &title, &slots, &by_claim, &refused, &copy);
                scope.spawn(move || {
                    let slot = slots.fetch_add(1, SeqCst);
                    let mut seed = 0x9e37_79b9_7f4a_7c15u64.wrapping_mul(thread as u64 + 1);
                    let mut next = |below: usize| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        (seed % below as u64) as usize
                    };
                    for round in 0..ROUNDS {
                        // Two ranges near each other, in a few cells all threads use.
                        let mut ranges = [(0, 0); 2];
                        for range in &mut ranges {
                            let a = next(CELLS - 12);
                            *range = (a, a + 1 + next(11));
                        }
                        for &(a, b) in &ranges {
                            for cell in a..b {
                                title[cell].fetch_add(1, SeqCst);
                            }
                        }
                        let pause = round % 64 == 0;
                        let wide = ranges.map(|(a, b)| (START + a, START + b));
                        if next(4) != 0 && claims.claim(slot, || slots.load(SeqCst), &wide, START, STRIPE) {
                            by_claim.fetch_add(1, SeqCst);
                            for &(a, b) in &ranges {
                                copy(a, b, pause);
                            }
                            claims.release(slot, wide.len());
                            continue;
                        }
                        refused.fetch_add(1, SeqCst);
                        for &(a, b) in &ranges {
                            let mut done = a;
                            while done < b {
                                let stripe = done / STRIPE;
                                let upto = b.min((stripe + 1) * STRIPE);
                                let lock = stripe % locks.len();
                                let held = locks[lock].lock().unwrap();
                                claims.lock_taken(lock, || slots.load(SeqCst), START + done, START + upto);
                                copy(done, upto, pause);
                                claims.lock_left(lock);
                                drop(held);
                                done = upto;
                            }
                        }
                    }
                });
            }
        });
        assert!(by_claim.load(SeqCst) > 0 && refused.load(SeqCst) > 0);
        for cell in 0..CELLS {
            assert_eq!(card[cell].load(SeqCst), title[cell].load(SeqCst), "cell {cell} holds old bytes");
        }
    }
}
