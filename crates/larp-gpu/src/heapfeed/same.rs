//! `LARP_POOL_SAME=1` with `LARP_FEED_PARALLEL=1` and `LARP_FEED_SNAPSHOT=1`
//! (off by default; the study words `ps` and `nops`): of the title's region
//! of record pools, which its write-back job writes back whole every frame
//! (12 MB), only the pages whose bytes changed go into the card buffer.
//!
//! Why: the region holds records that live across frames, so most of it is
//! what was sent the frame before, and the job stands on the frame's chain.
//! Writing 12 MB into the card's memory took 0.7 to 0.9 ms a frame on the
//! owner's PC and 2.2 to 2.4 ms on a laptop, and as much of the link.
//! Reading them to see what changed takes the time of the read alone.
//!
//! How: each page of 4 KiB is read into a buffer of the thread's (so that
//! what is looked at is what is sent), fingerprinted
//! (`crate::shadow::page_print`, 256 bits, as for the pages of buffer
//! objects), and sent if the print is not the one it was last sent with.
//! A stripe (64 KiB) most of whose pages changed is sent whole, unread, for
//! the next [`REST`] frames: it would only cost the look.
//!
//! Why it is right: a page is left out only while the card buffer holds the
//! very bytes. Those change by an announcement alone. The job's own go
//! through here; any other that puts bytes into the region says so
//! ([`wrote`]), inside the lock or claim under which it copies them, and the
//! job looks at a page under the same lock, so either the job sees the word
//! and sends the page, or the other's bytes come after its look. A shader's
//! writes to the region stay on the card where the title did not write the
//! page again, as on the console, where the two share the memory; before,
//! the next frame's copy put the processor's bytes over them.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use super::{CLAIMS, Event, SHOWN, STRIPE, STRIPES, TALLY_DIRECT, TALLY_READ, mirror, snap, take};

/// Whether the region's pages are compared from now on.
fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| {
        let on = std::env::var("LARP_POOL_SAME").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "the fed graphics heap: of the title's record pools, written back whole each frame, only the pages that \
                 changed are sent (LARP_POOL_SAME=1; off by default)"
            );
        }
        on
    });
    if on { !crate::perfprobe::word("nops") } else { crate::perfprobe::word("ps") }
}

const PAGE: usize = 4096;
/// The largest region looked after: 64 MB.
const PAGES: usize = 1 << 14;
/// Frames a stripe that keeps changing is sent unread.
const REST: u8 = 7;

/// The region `[from, to)` in title memory, once the job wrote it here; 0
/// before.
static REGION: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
/// The pages other announcements put bytes into since the job's last look.
static WROTE: [AtomicU64; PAGES / 64] = [const { AtomicU64::new(0) }; PAGES / 64];

/// Title bytes `[a, b)` were put into the card buffer by another
/// announcement than the job's here. Called inside the lock or claim they
/// were copied under.
#[inline]
pub(super) fn wrote(a: usize, b: usize) {
    let from = REGION[0].load(Ordering::Relaxed);
    if from != 0 && b > from && a < REGION[1].load(Ordering::Relaxed) {
        note(from, a, b, &WROTE);
    }
}

fn note(from: usize, a: usize, b: usize, wrote: &[AtomicU64]) {
    let first = a.saturating_sub(from) / PAGE;
    let last = ((b - 1 - from) / PAGE).min(wrote.len() * 64 - 1);
    for page in first..=last {
        wrote[page / 64].fetch_or(1 << (page % 64), Ordering::AcqRel);
    }
}

/// What the card buffer holds of the region, as the job last left it.
struct Sent {
    from: usize,
    to: usize,
    /// Where the heap's card buffer is mapped.
    direct: usize,
    /// By page, the print it was sent with; none: not known.
    prints: Vec<Option<[u64; 4]>>,
    /// By stripe of the heap from the one the region begins in, how many
    /// frames it is still sent unread.
    rest: Vec<u8>,
}

static SENT: Mutex<Sent> = Mutex::new(Sent { from: 0, to: 0, direct: 0, prints: Vec::new(), rest: Vec::new() });

/// Since the last line: frames looked, pages looked at, the same, sent
/// unread.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Of `pages`, those looked at (`looked`) and found the same.
#[derive(Default)]
struct Found {
    looked: u64,
    same: u64,
    unread: u64,
    bytes: u64,
}

impl Sent {
    /// The pages of `[a, b)`, what the region has of its stripe `stripe` and
    /// whole pages of it (but for its last): read, compared with what was
    /// sent, and given to `put` (title address, the bytes) where they are
    /// not the same. Under the lock the other announcements of these bytes
    /// take.
    fn look(
        &mut self,
        stripe: usize,
        (a, b): (usize, usize),
        wrote: &[AtomicU64],
        read: impl Fn(usize, &mut [u8]),
        mut put: impl FnMut(usize, &[u8]),
        found: &mut Found,
    ) {
        let unread = self.rest[stripe] > 0;
        self.rest[stripe] = self.rest[stripe].saturating_sub(1);
        let mut own = [0u8; PAGE];
        let (mut looked, mut changed) = (0u32, 0u32);
        let mut at = a;
        while at < b {
            let end = b.min(at + PAGE);
            let page = (at - self.from) / PAGE;
            let word = wrote[page / 64].fetch_and(!(1 << (page % 64)), Ordering::AcqRel);
            if word >> (page % 64) & 1 != 0 {
                self.prints[page] = None;
            }
            let bytes = &mut own[..end - at];
            read(at, bytes);
            if unread {
                self.prints[page] = None;
                found.unread += 1;
            } else {
                looked += 1;
                let print = Some(crate::shadow::page_print(bytes));
                if self.prints[page] == print {
                    found.same += 1;
                    at = end;
                    continue;
                }
                // (A page nothing was known of is not one that changed.)
                changed += u32::from(self.prints[page].is_some());
                self.prints[page] = print;
            }
            put(at, bytes);
            found.bytes += (end - at) as u64;
            at = end;
        }
        found.looked += u64::from(looked);
        if changed * 4 > looked * 3 && looked > 4 {
            self.rest[stripe] = REST;
        }
    }
}

/// The write-back job's announcement of the whole region: as
/// `super::written`, without the pages the card buffer holds as they are.
/// False, with nothing done, where that cannot be.
pub fn written_pool(address: usize, len: usize) -> bool {
    if !wanted() || len == 0 || len > PAGES * PAGE || !(super::on() && super::parallel_on() && snap::on()) || super::meet::on() {
        return false;
    }
    if crate::perfprobe::feedserial() {
        return false;
    }
    #[cfg(feature = "diagnostics")]
    if super::check_on() {
        return false;
    }
    let Some(slot) = snap::slot(&SHOWN) else { return false };
    let Some(shown) = SHOWN.enter(slot) else { return false };
    let (from, to) = (address, address.saturating_add(len));
    if from < shown.start
        || to > shown.end
        || (to - shown.start) as u64 > shown.bytes
        || (from - shown.start) % PAGE != 0
        || shown.cards_own.iter().any(|&(a, b)| a < to && b > from)
    {
        return false;
    }
    let mut sent = SENT.lock().unwrap_or_else(PoisonError::into_inner);
    if (sent.from, sent.to, sent.direct) != (from, to, shown.direct) {
        // The first time (or another region): nothing is known of what the
        // card buffer holds. The others say what they write from here on;
        // one that copies now and does not yet is before our look at its
        // bytes, by the stripe's lock, and every page is sent at that look.
        *sent = Sent { from, to, direct: shown.direct, prints: vec![None; len.div_ceil(PAGE)], rest: vec![0; len / STRIPE + 2] };
        REGION[1].store(to, Ordering::SeqCst);
        REGION[0].store(from, Ordering::SeqCst);
    }
    let mut found = Found::default();
    let first = (from - shown.start) / STRIPE;
    let mut done = from;
    while done < to {
        // By the heap's stripes, whose locks the other announcements take.
        let stripe = (done - shown.start) / STRIPE;
        let upto = to.min(shown.start + (stripe + 1) * STRIPE);
        let lock = stripe % STRIPES.len();
        let held = STRIPES[lock].lock().unwrap_or_else(|e| e.into_inner());
        CLAIMS.lock_taken(lock, || SHOWN.claimed(), done, upto);
        sent.look(
            stripe - first,
            (done, upto),
            &WROTE,
            |at, bytes| take(at, bytes.as_mut_ptr(), bytes.len()),
            |at, bytes| {
                let offset = at - shown.start;
                // (In the mapped buffer, checked above, which the feed holds
                // for the run; under its stripe's lock, and never read.)
                take(bytes.as_ptr() as usize, (shown.direct + offset) as *mut u8, bytes.len());
                if mirror::made() {
                    mirror::note(offset as u64, bytes.len() as u64);
                }
            },
            &mut found,
        );
        CLAIMS.lock_left(lock);
        drop(held);
        done = upto;
    }
    for (at, n) in [
        (TALLY_READ, 1),
        (TALLY_DIRECT, 1),
        (TALLY_DIRECT + 1, found.bytes),
        (2 * Event::WriteBack as usize, 1),
        (2 * Event::WriteBack as usize + 1, found.bytes),
    ] {
        SHOWN.tally(slot, at, n);
    }
    for (count, n) in COUNTS.iter().zip([1, found.looked, found.same, found.unread]) {
        count.fetch_add(n, Ordering::Relaxed);
    }
    true
}

/// Once a minute, behind the write-back copies' times
/// (`super::offthread::minute`): how much of the region was the same.
pub(super) fn line() {
    let [frames, looked, same, unread] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    if frames != 0 {
        let per = |n: u64| n as f64 / frames as f64;
        tracing::info!(
            "the title's record pools (LARP_POOL_SAME=1), a frame over {frames} frames: {:.0} pages of 4 KiB looked at, {:.0} \
             of them as they were sent and left out; {:.0} sent unread, their stripes having changed at the last look",
            per(looked),
            per(same),
            per(unread),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A region of title memory, a card buffer and what is known of it.
    struct Bench {
        title: Vec<u8>,
        card: Vec<u8>,
        sent: Sent,
        wrote: Vec<AtomicU64>,
    }

    const FROM: usize = 0x10_0000;

    impl Bench {
        fn new(len: usize) -> Bench {
            Bench {
                title: vec![1; len],
                card: vec![0; len],
                sent: Sent { from: FROM, to: FROM + len, direct: 0, prints: vec![None; len.div_ceil(PAGE)], rest: vec![0; len / STRIPE + 2] },
                wrote: (0..len.div_ceil(PAGE).div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            }
        }

        fn frame(&mut self) -> Found {
            let mut found = Found::default();
            let len = self.title.len();
            for a in (0..len).step_by(STRIPE) {
                let (title, card) = (&self.title, &mut self.card);
                self.sent.look(
                    a / STRIPE,
                    (FROM + a, FROM + len.min(a + STRIPE)),
                    &self.wrote,
                    |at, bytes| bytes.copy_from_slice(&title[at - FROM..][..bytes.len()]),
                    |at, bytes| card[at - FROM..][..bytes.len()].copy_from_slice(bytes),
                    &mut found,
                );
            }
            assert!(self.card == self.title, "the card buffer holds the title's bytes");
            found
        }

        /// Another announcement of `[a, b)`: its bytes and its word.
        fn other(&mut self, a: usize, b: usize) {
            self.card[a..b].copy_from_slice(&self.title[a..b]);
            note(FROM, FROM + a, FROM + b, &self.wrote);
        }
    }

    #[test]
    fn only_pages_that_changed_are_sent() {
        let mut b = Bench::new(3 * STRIPE + 1000);
        let pages = b.sent.prints.len() as u64;
        assert_eq!(b.frame().same, 0, "the first look sends all");
        assert_eq!(b.frame().same, pages, "nothing changed");
        b.title[5 * PAGE + 7] ^= 4;
        b.title[3 * STRIPE + 999] ^= 1;
        let found = b.frame();
        assert_eq!((found.looked, found.same, found.bytes), (pages, pages - 2, PAGE as u64 + 1000));
        assert_eq!(b.frame().same, pages);
    }

    /// Another announcement puts newer bytes on the card and the title puts
    /// the old ones back, telling no one but the job: the page's print is the
    /// one it was sent with, but the card has the others.
    #[test]
    fn a_page_another_announcement_wrote_is_sent_though_its_print_is_the_same() {
        let mut b = Bench::new(2 * STRIPE);
        b.frame();
        b.frame();
        let old = b.title[PAGE - 2..PAGE + 2].to_vec();
        b.title[PAGE - 2..PAGE + 2].fill(9);
        b.other(PAGE - 2, PAGE + 2);
        b.title[PAGE - 2..PAGE + 2].copy_from_slice(&old);
        let found = b.frame();
        assert_eq!(found.looked - found.same, 2, "both pages it touched");
        assert_eq!(b.frame().same, found.looked);
    }

    #[test]
    fn a_stripe_that_keeps_changing_is_sent_unread_and_looked_at_again() {
        let mut b = Bench::new(2 * STRIPE);
        let (mut unread, mut looked) = (0, 0);
        for round in 0..64u32 {
            for page in b.title[..STRIPE].chunks_mut(PAGE) {
                page[..4].copy_from_slice(&round.to_le_bytes());
            }
            let found = b.frame();
            unread += found.unread;
            looked += found.looked;
        }
        // Two looks (all sent as nothing is known; all changed), then seven
        // frames of rest, over and over; the other stripe is looked at each
        // frame.
        let stripe = (STRIPE / PAGE) as u64;
        assert_eq!((unread, looked), (49 * stripe, (15 + 64) * stripe));
    }

    /// The time a frame of either way takes on 12 MB with one page in
    /// sixteen changed, into ordinary memory (`--ignored --nocapture`, a
    /// release build). The card's memory is slower to write than this.
    #[test]
    #[ignore = "a timing"]
    fn what_a_look_costs() {
        let mut b = Bench::new(12 << 20);
        // Something between two frames that takes the caches.
        let mut other = vec![0u8; 128 << 20];
        let mut spent = [std::time::Duration::ZERO; 2];
        for round in 0..60usize {
            for page in b.title.chunks_mut(PAGE).step_by(16) {
                page[8] = round as u8;
            }
            other.iter_mut().step_by(64).for_each(|v| *v = v.wrapping_add(1));
            let from = std::time::Instant::now();
            let found = {
                let mut found = Found::default();
                let len = b.title.len();
                for a in (0..len).step_by(STRIPE) {
                    let (title, card) = (&b.title, &mut b.card);
                    b.sent.look(
                        a / STRIPE,
                        (FROM + a, FROM + len.min(a + STRIPE)),
                        &b.wrote,
                        |at, bytes| take(title[at - FROM..].as_ptr() as usize, bytes.as_mut_ptr(), bytes.len()),
                        |at, bytes| card[at - FROM..][..bytes.len()].copy_from_slice(bytes),
                        &mut found,
                    );
                }
                found
            };
            let looked = from.elapsed();
            other.iter_mut().step_by(64).for_each(|v| *v = v.wrapping_add(1));
            let from = std::time::Instant::now();
            take(b.title.as_ptr() as usize, b.card.as_mut_ptr(), b.title.len());
            let copied = from.elapsed();
            if round > 10 {
                spent[0] += looked;
                spent[1] += copied;
                assert!(found.unread == 0);
            }
        }
        eprintln!("12 MB: looked at {:.3} ms, copied whole {:.3} ms", spent[0].as_secs_f64() * 1e3 / 49.0, spent[1].as_secs_f64() * 1e3 / 49.0);
    }
}
