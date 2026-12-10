//! Host copies of memory the GPU owns outside the title's alias pool
//! (`crate::shadow`'s owned copies), placed in heaps shared by many.
//!
//! Each such copy was a committed buffer of its own. Making one is a call
//! into the kernel, 1 to 3 ms on an RTX 5060, on the title's render thread
//! that binds the view asking for it. A frame reset made about 210 of them
//! in one frame (190 to 370 ms of the reset's stall), and the world's entry
//! 2,320 (640 ms). Placing a buffer in a heap made already takes
//! microseconds.
//!
//! A copy is placed at the next free offset of the heap made last, and a
//! range is never placed twice: a heap is zeroed when it is made, so a copy
//! starts with zeroed bytes, as a committed buffer did. When a copy does not
//! fit, a new heap is made and the last one is let go here: each placed copy
//! holds its heap (`crate::poolheap::hold`), so a heap goes with the last
//! copy in it, after the card is done with that copy. A copy larger than
//! [`LARGEST`] is committed as before, and so is one whose heap or placement
//! the host refuses.
//!
//! **What heaps keep.** A copy that lives on keeps its whole heap, with the
//! ranges of copies gone before it. So the bytes of the copies alive
//! (`Counts::live`) and of the heaps they keep (`Counts::kept`) are
//! counted, and a heap is made only while the heaps kept, with it, stay
//! within twice the copies alive and [`SLACK`] ([`may_grow`]). Past that a
//! copy is committed on its own until copies are let go. So the heaps
//! kept never pass twice the most bytes of copies alive at once, the slack
//! and the heap being filled; a committed buffer each kept the bytes alive.
//!
//! **Buffer objects' copies** (on by default, `LARP_BUFOBJ_SLAB=0` turns it
//! off, [`bufobj`]; item 1g / RT3 of the rework plan): `crate::shadow`'s
//! uploaded copies of
//! [`LARGEST`] or less are placed here too. Each was a committed buffer: in
//! the world's slow heap passes 74-103 of them were made at 217-969 us each
//! (16-24 ms of a 35-47 ms pass), and 2,631 alive held 164 MB; placed
//! here a copy costs 12-17 us and those passes went from 222 and 41 ms to
//! 139 and 24 ms (av-bs2). The heaps get the Elevated residency every
//! committed copy had.
//! The objects' copies have heaps of their own ([`place_object`]): mixed
//! with the owned copies (av-bs1) their lifetimes pinned the owned copies'
//! heaps, 640 MB kept for 415 MB alive against 240 for 221 without them.
//! Their heaps kept stay within [`OBJECTS`] of their copies alive, on a card
//! of 10 GB or less within [`OBJECTS_SMALL`]: at most 80 MB more than a
//! committed buffer each (av-bs2: +81 MB of title memory copies by the
//! layer's counter, +107 by the census, on an emulated 6.6 GB card). With
//! 64 MB (av-tw1) the heaps were at the bound from world + 8 s on (256 MB
//! kept for 187-203 alive) and the world's slow pass committed its copies
//! again: 298 us each, as before this.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, ID3D12Heap,
};

/// The bytes of a heap.
const HEAP: u64 = 16 << 20;
/// The largest copy placed: one heap holds 16 of them at least.
const LARGEST: u64 = 1 << 20;
/// A buffer's placement alignment.
const ALIGN: u64 = 1 << 16;
/// What the heaps kept may hold past twice the copies alive.
const SLACK: u64 = 64 << 20;
/// How far heaps kept may outgrow the copies alive in them ([`may_grow`]):
/// `kept <= alive * num / den + slack`.
#[derive(Clone, Copy, Debug)]
struct Bound {
    num: u64,
    den: u64,
    slack: u64,
}

/// The owned copies' heaps: twice the copies alive and [`SLACK`].
const OWNED: Bound = Bound { num: 2, den: 1, slack: SLACK };
/// The buffer objects' copies' heaps: one and a half times and 64 MB.
const OBJECTS: Bound = Bound { num: 3, den: 2, slack: 64 << 20 };
/// The same on a card of 10 GB or less: the copies alive and 80 MB.
const OBJECTS_SMALL: Bound = Bound { num: 1, den: 1, slack: 80 << 20 };
/// A card of this much memory or less is a small one here (as the texture
/// heaps' compaction counts it, `LARP_EMULATE_CARD_MB` included).
const SMALL_CARD: u64 = 10 << 30;

/// Buffer objects' copies are placed in these heaps too (the module's
/// comment): on unless `LARP_BUFOBJ_SLAB=0`. Said once.
pub(crate) fn bufobj() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = bufobj_on(std::env::var("LARP_BUFOBJ_SLAB").ok().as_deref());
        if on {
            tracing::info!(
                small_card = tight(),
                "host copies: buffer objects' copies of 1 MiB or less placed in heaps of their own (LARP_BUFOBJ_SLAB=0 \
                 commits each), all copies' heaps at Elevated residency; the objects' heaps kept within 1.5x their \
                 copies alive + 64 MB, on a small card (10 GB or less) within their copies alive + 80 MB"
            );
        } else {
            tracing::info!("host copies: buffer objects' copies each committed (LARP_BUFOBJ_SLAB=0)");
        }
        on
    })
}

/// [`bufobj`] for a value of `LARP_BUFOBJ_SLAB`: on but at `0`.
fn bufobj_on(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim() != "0")
}

/// Whether the objects' heaps follow [`OBJECTS_SMALL`]: a card of
/// [`SMALL_CARD`] or less. Settled once the host is there (before, not).
fn tight() -> bool {
    static TIGHT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if let Some(&tight) = TIGHT.get() {
        return tight;
    }
    let Some(host) = crate::host::host() else {
        return false;
    };
    let card = crate::cardmem::emulated_system(host.adapter_memory());
    *TIGHT.get_or_init(|| card != 0 && card <= SMALL_CARD)
}

/// The bytes of copies placed and alive, and of the heaps that hold them
/// (with the one placed in now).
#[derive(Default)]
struct Counts {
    live: AtomicU64,
    kept: AtomicU64,
}

static COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
};

/// [`COUNTS`] of the buffer objects' copies ([`place_object`]).
static OBJECT_COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
};

/// A heap's share of `Counts::kept`, given back when the last copy in it
/// and the heap's turn as the one placed in are over.
struct Book {
    counts: &'static Counts,
}

impl Drop for Book {
    fn drop(&mut self) {
        self.counts.kept.fetch_sub(HEAP, Relaxed);
    }
}

/// A copy's place: kept with the copy, it counts the copy's bytes as alive
/// and its heap as kept until the copy is let go.
pub(crate) struct Placed {
    book: Arc<Book>,
    bytes: u64,
}

impl Drop for Placed {
    fn drop(&mut self) {
        self.book.counts.live.fetch_sub(self.bytes, Relaxed);
    }
}

/// Where in a heap whose next free offset is `next` a buffer of `size`
/// bytes goes (the offset, and the next free one after it); `None` if it
/// does not fit.
fn fit(next: u64, size: u64) -> Option<(u64, u64)> {
    let at = next.checked_next_multiple_of(ALIGN)?;
    let end = at.checked_add(size.checked_next_multiple_of(ALIGN)?)?;
    (end <= HEAP).then_some((at, end))
}

/// Whether one more heap may be made for a copy of `size` bytes, with
/// `live` bytes of copies alive and `kept` bytes of heaps kept: the heaps
/// kept within `bound` of the copies alive.
fn may_grow(live: u64, kept: u64, size: u64, bound: Bound) -> bool {
    let alive = live.saturating_add(size);
    let room = (alive / bound.den).saturating_mul(bound.num).saturating_add(bound.slack);
    kept.saturating_add(HEAP) <= room
}

/// The heap placed in now, and its next free offset.
struct Now<H> {
    heap: H,
    next: u64,
    book: Arc<Book>,
}

/// The heaps copies are placed in, of `H` (a host heap; a stand-in in the
/// tests).
struct Slabs<H> {
    counts: &'static Counts,
    now: Option<Now<H>>,
}

impl<H: Clone> Slabs<H> {
    /// A heap and an offset in it, never placed before, for a buffer of
    /// `size` bytes, made by `make` if the last does not hold it; `None`
    /// for a copy to commit on its own.
    fn place(&mut self, size: u64, bound: Bound, make: impl FnOnce() -> Option<H>) -> Option<(H, u64, Placed)> {
        if size == 0 || size > LARGEST {
            return None;
        }
        let bytes = size.next_multiple_of(ALIGN);
        let counts = self.counts;
        if let Some(n) = self.now.as_mut()
            && let Some((at, end)) = fit(n.next, bytes)
        {
            n.next = end;
            counts.live.fetch_add(bytes, Relaxed);
            let placed = Placed {
                book: n.book.clone(),
                bytes,
            };
            return Some((n.heap.clone(), at, placed));
        }
        // The last heap is let go here: the copies in it hold it.
        self.now = None;
        if !may_grow(counts.live.load(Relaxed), counts.kept.load(Relaxed), bytes, bound) {
            return None;
        }
        let heap = make()?;
        counts.kept.fetch_add(HEAP, Relaxed);
        let book = Arc::new(Book { counts });
        let (at, end) = fit(0, bytes)?;
        counts.live.fetch_add(bytes, Relaxed);
        let placed = Placed {
            book: book.clone(),
            bytes,
        };
        self.now = Some(Now {
            heap: heap.clone(),
            next: end,
            book,
        });
        Some((heap, at, placed))
    }
}

static SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs {
    counts: &COUNTS,
    now: None,
});

/// The bytes of copies placed and alive, and of the heaps kept for them.
pub(crate) fn counts() -> (u64, u64) {
    (COUNTS.live.load(Relaxed), COUNTS.kept.load(Relaxed))
}

/// A heap and an offset in it, never placed before, for a buffer of
/// `size` bytes, and the place to keep with the copy; `None` for a copy to
/// commit on its own.
pub(crate) fn place(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    SLABS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .place(size, OWNED, || make("host copies of memory the GPU owns"))
}

static OBJECT_SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs {
    counts: &OBJECT_COUNTS,
    now: None,
});

/// [`place`] for a buffer object's copy (`crate::shadow`'s uploaded copy,
/// with [`bufobj`]): in heaps of their own, within [`OBJECTS`] (a small
/// card: [`OBJECTS_SMALL`]).
pub(crate) fn place_object(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    let bound = if tight() { OBJECTS_SMALL } else { OBJECTS };
    OBJECT_SLABS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .place(size, bound, || make("host copies of buffer objects"))
}

/// The bytes of buffer objects' copies placed and alive, and of their heaps kept.
pub(crate) fn object_counts() -> (u64, u64) {
    (OBJECT_COUNTS.live.load(Relaxed), OBJECT_COUNTS.kept.load(Relaxed))
}

fn make(name: &'static str) -> Option<ID3D12Heap> {
    let host = crate::host::host()?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: HEAP,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(error = ?made.err(), "host copies: no heap to place them in: each is made on its own (said once)")
        });
        return None;
    };
    crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
    if bufobj() {
        crate::residency::set_heap(&host.device, &heap, crate::residency::Priority::Elevated);
    }
    crate::host::name(&heap, || name.to_owned());
    tracing::debug!(
        live_mb = COUNTS.live.load(Relaxed) >> 20,
        kept_mb = (COUNTS.kept.load(Relaxed) + HEAP) >> 20,
        "host copies: a heap made for copies of memory the GPU owns"
    );
    Some(heap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts() -> &'static Counts {
        Box::leak(Box::default())
    }

    #[test]
    fn copies_are_placed_one_after_another_on_64_kib() {
        assert_eq!(fit(0, 1), Some((0, ALIGN)));
        assert_eq!(fit(ALIGN, 3 * ALIGN), Some((ALIGN, 4 * ALIGN)));
        assert_eq!(fit(ALIGN + 1, ALIGN), Some((2 * ALIGN, 3 * ALIGN)));
    }

    #[test]
    fn a_copy_that_does_not_fit_asks_for_a_new_heap() {
        assert_eq!(fit(HEAP - ALIGN, ALIGN), Some((HEAP - ALIGN, HEAP)));
        assert_eq!(fit(HEAP - ALIGN, ALIGN + 1), None);
        assert_eq!(fit(HEAP, 1), None);
        assert_eq!(fit(u64::MAX - 1, ALIGN), None);
    }

    #[test]
    fn the_largest_copy_fits_a_fresh_heap_many_times() {
        const { assert!(LARGEST <= HEAP / 16) };
        assert_eq!(fit(0, LARGEST), Some((0, LARGEST)));
    }

    #[test]
    fn copies_and_heaps_are_counted_until_let_go() {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let a = slabs.place(1, OWNED, || Some(1)).unwrap();
        let b = slabs.place(ALIGN + 1, OWNED, || unreachable!()).unwrap();
        assert_eq!((a.0, a.1, b.0, b.1), (1, 0, 1, ALIGN));
        assert_eq!(
            (c.live.load(Relaxed), c.kept.load(Relaxed)),
            (3 * ALIGN, HEAP)
        );
        assert!(slabs.place(LARGEST + 1, OWNED, || unreachable!()).is_none());
        drop((a, b));
        assert_eq!(c.live.load(Relaxed), 0);
        // The heap placed in now is still kept.
        assert_eq!(c.kept.load(Relaxed), HEAP);
        slabs.now = None;
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// Places 200,000 copies of 64 KiB, the `n`th let go `life(n)` copies
    /// later (never for `None`), and checks after each that the heaps kept
    /// stay within twice the most copies alive so far, the slack and the
    /// heap being filled. Returns the copies placed, those left to commit,
    /// and the bytes of copies alive and of heaps kept at the end.
    fn churn(life: impl Fn(u32) -> Option<u32>) -> (u32, u32, u64, u64) {
        churn_with(life, OWNED)
    }

    /// [`churn`], within `bound`.
    fn churn_with(life: impl Fn(u32) -> Option<u32>, bound: Bound) -> (u32, u32, u64, u64) {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let mut alive: std::collections::BTreeMap<u32, Vec<Placed>> = Default::default();
        let mut forever = Vec::new();
        let (mut placed, mut committed, mut most) = (0, 0, 0);
        for n in 0..200_000u32 {
            alive.remove(&n);
            match slabs.place(ALIGN, bound, || Some(n)) {
                Some((_, _, p)) => {
                    placed += 1;
                    match life(n) {
                        Some(l) => alive.entry(n + l.max(1)).or_default().push(p),
                        None => forever.push(p),
                    }
                }
                None => committed += 1,
            }
            let (live, kept) = (c.live.load(Relaxed), c.kept.load(Relaxed));
            most = most.max(live);
            let most_kept = most / bound.den * bound.num + bound.slack + HEAP;
            assert!(kept <= most_kept, "kept {kept} most alive {most} at {n} ({bound:?})");
        }
        (
            placed,
            committed,
            c.live.load(Relaxed),
            c.kept.load(Relaxed),
        )
    }

    /// Copies let go after a few hundred others, as a frame's are: all are
    /// placed.
    #[test]
    fn short_lived_copies_are_all_placed() {
        let (placed, committed, _, kept) = churn(|n| Some(200 + n % 300));
        assert_eq!((placed, committed), (200_000, 0));
        // The copies of about two heaps alive at the end.
        assert!(kept <= 3 * HEAP, "kept {kept}");
    }

    /// Lifetimes from one copy to about 100,000, spread: the heaps kept stay
    /// within the bound, and every copy is placed or committed.
    #[test]
    fn staggered_lifetimes_stay_within_the_bound() {
        let (placed, committed, _, _) = churn(|n| Some(n.wrapping_mul(2_654_435_761) % 100_000));
        assert_eq!(placed + committed, 200_000);
    }

    /// One copy in seven kept for good pins every heap: past the bound the
    /// rest are committed on their own, and the heaps kept stay within it.
    #[test]
    fn copies_kept_for_good_fall_back_to_their_own_buffers() {
        let (placed, committed, _, _) = churn(|n| (n % 7 != 0).then_some(300));
        assert!(
            placed > 0 && committed > 0,
            "placed {placed} committed {committed}"
        );
    }

    /// The buffer objects' bounds: the heaps kept stay within them, and
    /// short-lived copies are still all placed.
    #[test]
    fn the_objects_bounds_hold_and_short_lived_copies_still_fit() {
        for bound in [OBJECTS, OBJECTS_SMALL] {
            let (placed, committed, _, kept) = churn_with(|n| Some(200 + n % 300), bound);
            assert_eq!((placed, committed), (200_000, 0), "{bound:?}");
            assert!(kept <= 3 * HEAP, "kept {kept} {bound:?}");
            let (placed, committed, _, _) = churn_with(|n| Some(n.wrapping_mul(2_654_435_761) % 100_000), bound);
            assert_eq!(placed + committed, 200_000);
            let (placed, committed, _, _) = churn_with(|n| (n % 7 != 0).then_some(300), bound);
            assert!(placed > 0 && committed > 0, "placed {placed} committed {committed} {bound:?}");
        }
        // 100 heaps of copies alive: owned 2x + 64 MB, objects 1.5x + 64 MB,
        // a small card's objects + 80 MB (5 heaps).
        assert!(may_grow(100 * HEAP, 200 * HEAP, ALIGN, OWNED));
        assert!(!may_grow(100 * HEAP, 154 * HEAP, ALIGN, OBJECTS));
        assert!(may_grow(100 * HEAP, 152 * HEAP, ALIGN, OBJECTS));
        assert!(!may_grow(100 * HEAP, 105 * HEAP, ALIGN, OBJECTS_SMALL));
        assert!(may_grow(100 * HEAP, 104 * HEAP, ALIGN, OBJECTS_SMALL));
    }

    /// Buffer objects' copies are placed by default; only `0` commits each.
    #[test]
    fn buffer_objects_are_placed_unless_the_switch_is_0() {
        for (value, on) in [(None, true), (Some("1"), true), (Some(""), true), (Some("0"), false), (Some(" 0 "), false)] {
            assert_eq!(bufobj_on(value), on, "{value:?}");
        }
    }
}
