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
//!
//! **Reuse** (on by default, `LARP_BUFOBJ_REUSE=0` leaves it out, [`reuse`];
//! item 1l; tt1-third, under the small card's bound: 0 committed at the
//! bound, 208 MB kept for 194 alive, the world's slow pass 15 us a copy):
//! the objects' heaps keep a map of their 64 KiB units, a copy is placed in
//! the first free run of the heaps kept, and a copy's units are free again
//! once it is let go and the submissions running then have finished
//! (`crate::host::retire`). So their heaps keep about the copies alive and
//! no copy goes back to a committed buffer late in a session. A reused
//! range is not zeroed: an object's copy is sent up whole (its `len`) before
//! the card reads it; only the bytes past `len` up to the 64 KiB end hold
//! what was there.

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

/// Buffer objects' copies are placed again in ranges of their heaps that
/// copies let go of, once the card is done with those (on by default,
/// `LARP_BUFOBJ_REUSE=0` leaves it out; item 1l): their heaps then keep
/// about the copies alive, and late in a session they no longer reach their bound, past which each
/// copy was committed again (av-tw1: at the bound from world + 8 s, the
/// world's slow pass at 298 us a copy). Said once.
pub(crate) fn reuse() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = bufobj() && std::env::var("LARP_BUFOBJ_REUSE").ok().is_none_or(|v| v.trim() != "0");
        if on {
            tracing::info!(
                "host copies: buffer objects' copies placed again in ranges of their heaps that copies let go of, once the \
                 card is done with them (on by default; LARP_BUFOBJ_REUSE=0 leaves it out)"
            );
        }
        on
    })
}

/// Whether the objects' heaps follow [`OBJECTS_SMALL`]: a card of
/// [`SMALL_CARD`] or less (`LARP_BUFOBJ_TIGHT=1`: on any card, to check the
/// small card's bound on a large one). Settled once the host is there
/// (before, not).
fn tight() -> bool {
    static TIGHT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if let Some(&tight) = TIGHT.get() {
        return tight;
    }
    if std::env::var("LARP_BUFOBJ_TIGHT").is_ok_and(|v| v.trim() == "1") {
        return *TIGHT.get_or_init(|| true);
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

/// A heap's 64 KiB units, and the words of a map of them.
const UNITS: u32 = (HEAP / ALIGN) as u32;
const WORDS: usize = UNITS.div_ceil(64) as usize;

/// A heap's share of `Counts::kept`, given back when the last copy in it
/// and the heap's turn as the one placed in are over; with [`reuse`], its
/// units in use (a copy's from its placing until the card is done with it).
struct Book {
    counts: &'static Counts,
    used: [AtomicU64; WORDS],
}

impl Book {
    fn new(counts: &'static Counts) -> Book {
        Book { counts, used: [const { AtomicU64::new(0) }; WORDS] }
    }

    fn map(&self) -> [u64; WORDS] {
        self.used.each_ref().map(|w| w.load(Relaxed))
    }

    /// Units `[from, from + n)` marked used (`true`) or free.
    fn mark(&self, from: u32, n: u32, used: bool) {
        for (word, mask) in unit_masks(from, n) {
            if used {
                self.used[word].fetch_or(mask, Relaxed);
            } else {
                self.used[word].fetch_and(!mask, Relaxed);
            }
        }
    }
}

impl Drop for Book {
    fn drop(&mut self) {
        self.counts.kept.fetch_sub(HEAP, Relaxed);
    }
}

/// The words and bits of units `[from, from + n)`.
fn unit_masks(from: u32, n: u32) -> impl Iterator<Item = (usize, u64)> {
    let end = (from + n).min(UNITS);
    (from / 64..end.div_ceil(64)).map(move |w| {
        let lo = from.max(w * 64) - w * 64;
        let hi = end.min(w * 64 + 64) - w * 64;
        let mask = if hi - lo == 64 { u64::MAX } else { ((1u64 << (hi - lo)) - 1) << lo };
        (w as usize, mask)
    })
}

/// The first unit of the first run of `n` free units in `map`.
fn free_run(map: &[u64; WORDS], n: u32) -> Option<u32> {
    let used = |u: u32| map[(u / 64) as usize] >> (u % 64) & 1 != 0;
    let mut at = 0;
    while at + n <= UNITS {
        // The units from `at` on: skip a used run, else measure the free one.
        let mut end = at;
        while end < UNITS && end - at < n && !used(end) {
            end += 1;
        }
        if end - at >= n {
            return Some(at);
        }
        at = end + 1;
        while at < UNITS && used(at) {
            // A word all in use at once.
            at += if at % 64 == 0 && map[(at / 64) as usize] == u64::MAX { 64 } else { 1 };
        }
    }
    None
}

/// A copy's place: kept with the copy, it counts the copy's bytes as alive
/// and its heap as kept until the copy is let go; with [`reuse`] its units
/// are handed back once the card is done with them.
pub(crate) struct Placed {
    book: Arc<Book>,
    bytes: u64,
    /// Its first unit, when the units go back to the heap's map.
    unit: Option<u32>,
}

impl Drop for Placed {
    fn drop(&mut self) {
        self.book.counts.live.fetch_sub(self.bytes, Relaxed);
        if let Some(unit) = self.unit {
            // The copy goes when nothing names it, which the lists that
            // name it hold until they have run; the units wait besides for
            // the submissions running now (`crate::host::retire`).
            crate::host::retire(Freed { book: self.book.clone(), unit, units: (self.bytes / ALIGN) as u32 });
        }
    }
}

/// A copy's units, free again when this goes.
struct Freed {
    book: Arc<Book>,
    unit: u32,
    units: u32,
}

impl Drop for Freed {
    fn drop(&mut self) {
        self.book.mark(self.unit, self.units, false);
    }
}

/// With [`reuse`]: copies placed in ranges freed before, heaps made, copies
/// committed at the bound, empty heaps let go, since the last line.
static REUSE_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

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
    /// With [`reuse`]: every heap kept for placing, oldest first.
    heaps: Vec<(H, Arc<Book>)>,
}

impl<H: Clone> Slabs<H> {
    /// [`Slabs::place`] with [`reuse`]: the first run of free units in the
    /// heaps kept, oldest first, else a new heap within `bound`. Heaps with
    /// no unit in use are let go but one.
    fn place_reusing(&mut self, size: u64, bound: Bound, make: impl FnOnce() -> Option<H>) -> Option<(H, u64, Placed)> {
        if size == 0 || size > LARGEST {
            return None;
        }
        let bytes = size.next_multiple_of(ALIGN);
        let units = (bytes / ALIGN) as u32;
        let counts = self.counts;
        let mut spare = false;
        // No spare in give-back mode (`crate::cardmem::giving_back`).
        let no_spare = crate::cardmem::giving_back();
        self.heaps.retain(|(_, book)| {
            let empty = book.map().iter().all(|&w| w == 0);
            let keep = !empty || (!spare && !no_spare);
            spare |= empty;
            if !keep {
                REUSE_COUNTS[3].fetch_add(1, Relaxed);
            }
            keep
        });
        let found = self.heaps.iter().find_map(|(heap, book)| {
            let map = book.map();
            // A full heap (most of them) at a glance.
            if map.iter().all(|&w| w == u64::MAX) {
                return None;
            }
            free_run(&map, units).map(|unit| (heap.clone(), book.clone(), unit))
        });
        let (heap, book, unit) = match found {
            Some(f) => {
                REUSE_COUNTS[0].fetch_add(1, Relaxed);
                f
            }
            None => {
                if !may_grow(counts.live.load(Relaxed), counts.kept.load(Relaxed), bytes, bound) {
                    REUSE_COUNTS[2].fetch_add(1, Relaxed);
                    return None;
                }
                let heap = make()?;
                REUSE_COUNTS[1].fetch_add(1, Relaxed);
                counts.kept.fetch_add(HEAP, Relaxed);
                let book = Arc::new(Book::new(counts));
                self.heaps.push((heap.clone(), book.clone()));
                (heap, book, 0)
            }
        };
        book.mark(unit, units, true);
        counts.live.fetch_add(bytes, Relaxed);
        let placed = Placed { book, bytes, unit: Some(unit) };
        Some((heap, u64::from(unit) * ALIGN, placed))
    }

    /// A heap and an offset in it, never placed before, for a buffer of
    /// `size` bytes, made by `make` if the last does not hold it; `None`
    /// for a copy to commit on its own.
    #[cfg(test)]
    fn place(&mut self, size: u64, bound: Bound, make: impl FnOnce() -> Option<H>) -> Option<(H, u64, Placed)> {
        let mut gone = None;
        self.place_letting_go(size, bound, make, &mut gone)
    }

    /// [`Slabs::place`], with the heap placed in before, if it was let go, put in `gone` for the
    /// caller to drop once the lock is let go: it may be the last reference to the heap, and its
    /// release waits in the driver while other placements wait on the lock. The heap made is
    /// counted kept only once its placement is certain. Port of larpcity larp 134918fa (#6276),
    /// GPL-3.0.
    fn place_letting_go(
        &mut self,
        size: u64,
        bound: Bound,
        make: impl FnOnce() -> Option<H>,
        gone: &mut Option<H>,
    ) -> Option<(H, u64, Placed)> {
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
                unit: None,
            };
            return Some((n.heap.clone(), at, placed));
        }
        // The last heap is let go here: the copies in it hold it. Its book
        // goes now; the heap after the lock.
        *gone = self.now.take().map(|n| n.heap);
        if !may_grow(counts.live.load(Relaxed), counts.kept.load(Relaxed), bytes, bound) {
            return None;
        }
        let heap = make()?;
        let (at, end) = fit(0, bytes)?;
        counts.kept.fetch_add(HEAP, Relaxed);
        let book = Arc::new(Book::new(counts));
        counts.live.fetch_add(bytes, Relaxed);
        let placed = Placed {
            book: book.clone(),
            bytes,
            unit: None,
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
    heaps: Vec::new(),
});

/// The bytes of copies placed and alive, and of the heaps kept for them.
pub(crate) fn counts() -> (u64, u64) {
    (COUNTS.live.load(Relaxed), COUNTS.kept.load(Relaxed))
}

/// A heap and an offset in it, never placed before, for a buffer of
/// `size` bytes, and the place to keep with the copy; `None` for a copy to
/// commit on its own.
pub(crate) fn place(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    let mut gone = None;
    let placed = SLABS.lock().unwrap_or_else(|e| e.into_inner()).place_letting_go(
        size,
        OWNED,
        || make("host copies of memory the GPU owns"),
        &mut gone,
    );
    // After the lock: the heap let go may be released here.
    drop(gone);
    placed
}

static OBJECT_SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs {
    counts: &OBJECT_COUNTS,
    now: None,
    heaps: Vec::new(),
});

/// [`place`] for a buffer object's copy (`crate::shadow`'s uploaded copy,
/// with [`bufobj`]): in heaps of their own, within [`OBJECTS`] (a small
/// card: [`OBJECTS_SMALL`]); with [`reuse`] in ranges let go of too, and a
/// line every 30 s at most.
pub(crate) fn place_object(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    let bound = if tight() { OBJECTS_SMALL } else { OBJECTS };
    let make_one = || make("host copies of buffer objects");
    let mut slabs = OBJECT_SLABS.lock().unwrap_or_else(|e| e.into_inner());
    if !reuse() {
        let mut gone = None;
        let placed = slabs.place_letting_go(size, bound, make_one, &mut gone);
        // After the lock: the heap let go may be released here.
        drop(slabs);
        drop(gone);
        return placed;
    }
    let placed = slabs.place_reusing(size, bound, make_one);
    static LINE_AT: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_us();
    if now.saturating_sub(LINE_AT.load(Relaxed)) >= 30_000_000 {
        LINE_AT.store(now, Relaxed);
        let [kept_in, made, at_bound, let_go] = REUSE_COUNTS.each_ref().map(|a| a.swap(0, Relaxed));
        let (live, kept) = object_counts();
        tracing::info!(
            "host copies: buffer objects' copies (LARP_BUFOBJ_REUSE): {} MB alive, {} MB of heaps kept ({} heaps{}); since \
             the last line {kept_in} placed in heaps kept, {made} heaps made, {at_bound} committed at the bound, {let_go} \
             empty heaps let go",
            live >> 20,
            kept >> 20,
            slabs.heaps.len(),
            if tight() { ", a small card's bound" } else { "" }
        );
    }
    placed
}

/// The bytes of buffer objects' copies placed and alive, and of their heaps kept.
pub(crate) fn object_counts() -> (u64, u64) {
    (OBJECT_COUNTS.live.load(Relaxed), OBJECT_COUNTS.kept.load(Relaxed))
}

/// `LARP_SHADOW_SLABS=1` (off by default; port of VODKA 0.8.1's, on there, adapted there from
/// larpcity/larp#5400): `crate::shadow`'s mirrored copies of title buffers of [`LARGEST`] or less,
/// buffers in the PC's memory that the CPU maps, are placed in heaps of that memory shared by many
/// ([`place_shared`]) instead of each committed on its own: a committed buffer is a call into the
/// graphics kernel on the thread that binds the view asking for it. Each range is placed once, so
/// a copy starts zeroed as a committed one did, and the heaps kept stay within twice the copies
/// alive and [`SLACK`] (past that a copy is committed, as before). (VODKA's switch also places the
/// buffer objects' copies, which `LARP_BUFOBJ_SLAB` does here already.)
pub(crate) fn shadow_slabs() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::vodka_opt_in(&ON, "LARP_SHADOW_SLABS", "pool small shadow buffers")
}

/// [`COUNTS`] of the mirrored copies placed with [`shadow_slabs`].
static SHARED_COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
};

static SHARED_SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs {
    counts: &SHARED_COUNTS,
    now: None,
    heaps: Vec::new(),
});

/// [`place`] for a mirrored copy in the PC's memory ([`shadow_slabs`]): a heap the CPU maps
/// (write-back, the PC's memory) and an offset in it never placed before; `None` (the switch off,
/// a copy too large, the heaps at their bound or none made) for a copy to commit on its own.
pub(crate) fn place_shared(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    if !shadow_slabs() {
        return None;
    }
    let mut gone = None;
    let placed = SHARED_SLABS.lock().unwrap_or_else(|e| e.into_inner()).place_letting_go(
        size,
        OWNED,
        make_shared,
        &mut gone,
    );
    // After the lock: the heap let go may be released here.
    drop(gone);
    placed
}

/// The bytes of mirrored copies placed and alive ([`place_shared`]), and of their heaps kept.
pub(crate) fn shared_counts() -> (u64, u64) {
    (SHARED_COUNTS.live.load(Relaxed), SHARED_COUNTS.kept.load(Relaxed))
}

/// A heap of [`HEAP`] bytes of the PC's memory that the CPU maps write-back and shaders read and
/// write, for [`place_shared`]; made zeroed.
fn make_shared() -> Option<ID3D12Heap> {
    use windows::Win32::Graphics::Direct3D12::{D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0};
    let host = crate::host::host()?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: HEAP,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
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
            tracing::warn!(error = ?made.err(), "host copies: no shared heap to place mirrored copies in: each is committed (said once)")
        });
        return None;
    };
    crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
    crate::residency::set_heap(&host.device, &heap, crate::residency::Priority::Low);
    crate::host::name(&heap, || "mirrored copies of title buffers (LARP_SHADOW_SLABS)".to_owned());
    tracing::debug!(
        live_mb = SHARED_COUNTS.live.load(Relaxed) >> 20,
        kept_mb = (SHARED_COUNTS.kept.load(Relaxed) + HEAP) >> 20,
        "host copies: a shared heap made for mirrored copies"
    );
    Some(heap)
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
            heaps: Vec::new(),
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
        churn_all(life, bound, false, |_| ALIGN)
    }

    /// [`churn_with`], placing again in freed units if `reusing`, the
    /// `n`th copy of `size(n)` bytes.
    fn churn_all(
        life: impl Fn(u32) -> Option<u32>,
        bound: Bound,
        reusing: bool,
        size: impl Fn(u32) -> u64,
    ) -> (u32, u32, u64, u64) {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
            heaps: Vec::new(),
        };
        let mut alive: std::collections::BTreeMap<u32, Vec<Placed>> = Default::default();
        let mut forever = Vec::new();
        let (mut placed, mut committed, mut most) = (0, 0, 0);
        for n in 0..200_000u32 {
            alive.remove(&n);
            let got = if reusing {
                slabs.place_reusing(size(n), bound, || Some(n))
            } else {
                slabs.place(size(n), bound, || Some(n))
            };
            match got {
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

    /// The units' masks across words, and the first free run of a map.
    #[test]
    fn free_runs_of_units_are_found_across_words() {
        assert_eq!(unit_masks(0, 1).collect::<Vec<_>>(), [(0, 1)]);
        assert_eq!(unit_masks(62, 4).collect::<Vec<_>>(), [(0, 3 << 62), (1, 3)]);
        assert_eq!(unit_masks(64, 64).collect::<Vec<_>>(), [(1, u64::MAX)]);
        assert_eq!(unit_masks(UNITS - 1, 1).collect::<Vec<_>>(), [(WORDS - 1, 1 << 63)]);
        let mut map = [0u64; WORDS];
        assert_eq!(free_run(&map, 16), Some(0));
        map[0] = 0b1011; // units 0, 1 and 3 used
        assert_eq!(free_run(&map, 1), Some(2));
        assert_eq!(free_run(&map, 2), Some(4));
        map[0] = u64::MAX >> 2; // 0..62 used, 62 and 63 free
        assert_eq!(free_run(&map, 2), Some(62));
        assert_eq!(free_run(&map, 4), Some(62), "a run across two words");
        map[1] = 0b100; // unit 66 used
        assert_eq!(free_run(&map, 5), Some(67));
        let full = [u64::MAX; WORDS];
        assert_eq!(free_run(&full, 1), None);
        let mut last = full;
        last[WORDS - 1] = !(1 << 63);
        assert_eq!(free_run(&last, 1), Some(UNITS - 1));
        assert_eq!(free_run(&last, 2), None);
    }

    /// With reuse a copy's units are placed again once it is let go (and
    /// the card is done: no submission runs in a test), the first free run
    /// first; empty heaps are let go but one.
    #[test]
    fn freed_units_are_placed_again() {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
            heaps: Vec::new(),
        };
        let mut made = 0;
        let mut make = || {
            made += 1;
            Some(made)
        };
        let a = slabs.place_reusing(4 * ALIGN, OBJECTS, &mut make).unwrap();
        let b = slabs.place_reusing(1, OBJECTS, &mut make).unwrap();
        assert_eq!((a.0, a.1, b.0, b.1), (1, 0, 1, 4 * ALIGN));
        assert_eq!((c.live.load(Relaxed), c.kept.load(Relaxed)), (5 * ALIGN, HEAP));
        drop(a);
        let d = slabs.place_reusing(2 * ALIGN, OBJECTS, &mut make).unwrap();
        assert_eq!((d.0, d.1), (1, 0), "the freed range first");
        let e = slabs.place_reusing(3 * ALIGN, OBJECTS, &mut make).unwrap();
        assert_eq!((e.0, e.1), (1, 5 * ALIGN), "too large for the hole left");
        assert!(slabs.place_reusing(LARGEST + 1, OBJECTS, &mut make).is_none());
        // Fill the heap; the next copy takes a second one.
        let mut fill: Vec<_> = (0..(UNITS - 6)).map(|_| slabs.place_reusing(ALIGN, OBJECTS, &mut make).unwrap()).collect();
        assert!(fill.iter().all(|p| p.0 == 1));
        let f = slabs.place_reusing(ALIGN, OBJECTS, &mut make).unwrap();
        assert_eq!((f.0, f.1), (2, 0));
        assert_eq!(c.kept.load(Relaxed), 2 * HEAP);
        // All let go: both heaps empty, one kept as a spare at the next place.
        drop((b, d, e, f));
        fill.clear();
        assert_eq!(c.live.load(Relaxed), 0);
        let g = slabs.place_reusing(ALIGN, OBJECTS, &mut make).unwrap();
        assert_eq!((g.0, g.1), (1, 0));
        assert_eq!(slabs.heaps.len(), 1);
        assert_eq!(c.kept.load(Relaxed), HEAP);
        drop(g);
        slabs.heaps.clear();
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// The patterns that pinned heaps without reuse: with it every copy is
    /// placed (none committed at the bound, even a small card's) and the
    /// heaps kept stay near the copies alive.
    #[test]
    fn with_reuse_long_lived_copies_no_longer_pin_heaps() {
        for bound in [OBJECTS, OBJECTS_SMALL] {
            let (placed, committed, live, kept) = churn_all(|n| (n % 7 != 0).then_some(300), bound, true, |_| ALIGN);
            assert_eq!((placed, committed), (200_000, 0), "{bound:?}");
            assert!(kept <= live + 2 * HEAP, "kept {kept} live {live} {bound:?}");
            let (placed, committed, live, kept) =
                churn_all(|n| Some(n.wrapping_mul(2_654_435_761) % 10_000), bound, true, |n| ALIGN * u64::from(1 + n % 16));
            assert_eq!(placed + committed, 200_000);
            assert!(kept <= live * 3 / 2 + bound.slack + HEAP, "kept {kept} live {live} {bound:?}");
            let (placed, committed, live, kept) =
                churn_all(|n| Some(200 + n % 300), bound, true, |n| ALIGN * u64::from(1 + n % 16));
            assert_eq!((placed, committed), (200_000, 0), "kept {kept} live {live} {bound:?}");
            assert!(kept <= live + live / 2 + 2 * HEAP, "kept {kept} live {live} {bound:?}");
        }
    }

    /// `LARP_SHADOW_SLABS`' shared heaps follow the owned copies' bump placement: a range is never
    /// placed twice, and the heaps kept stay within twice the copies alive and the slack.
    #[test]
    fn mirrored_copies_are_placed_once_each_within_the_bound() {
        let counts = counts();
        let mut slabs: Slabs<u32> = Slabs { counts, now: None, heaps: Vec::new() };
        let mut made = 0;
        let mut seen = std::collections::BTreeSet::new();
        let mut kept = Vec::new();
        for _ in 0..40 {
            let (heap, at, placed) = slabs.place(LARGEST, OWNED, || { made += 1; Some(made) }).unwrap();
            assert!(seen.insert((heap, at)), "a range placed twice");
            kept.push(placed);
        }
        assert_eq!(counts.live.load(Relaxed), 40 * LARGEST);
        assert_eq!(counts.kept.load(Relaxed), u64::from(made) * HEAP);
        drop(kept);
        assert_eq!(counts.live.load(Relaxed), 0);
    }

}
