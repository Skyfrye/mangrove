//! The title's reservations of memory, with the labels the title gave them.
//!
//! On the console every reservation says who may touch the memory:
//! `XMemVirtualAlloc`'s flags name the processors that reach it (CPU, GPU or
//! both) and its protection carries, above the host's bits, the GPU's access
//! (none, read-only, read-write), write-combining and coherence. The host has
//! no such bits and `larp_hle` drops them when it makes the reservation;
//! this table keeps them, by address.
//!
//! In diagnostics builds it also counts, per reservation, what this crate
//! does with the memory: the refreshes asked of its host copies of buffers,
//! the bytes read from it into them, the bytes read from it for any purpose
//! (textures, compares and diagnostics too), and the bytes fetched back and
//! compared after submissions. That is the title's own classification of memory set against
//! our copying, logged with the copy statistics.

// Only diagnostics builds count and log.
#![cfg_attr(not(feature = "diagnostics"), allow(dead_code))]

use std::collections::BTreeMap;
use std::sync::RwLock;
use std::sync::atomic::{
    AtomicBool, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
    fence,
};

/// What is counted per reservation.
#[derive(Clone, Copy)]
enum Count {
    /// Refreshes of a host copy whose range starts here.
    Refreshes,
    /// The bytes those refreshes were asked about.
    Asked,
    /// Their time in microseconds.
    RefreshUs,
    /// Reads of title memory into a buffer's host copy that start here.
    Reads,
    /// Bytes read from here into buffers' host copies.
    Read,
    /// Reads of title memory for any purpose that start here.
    AllReads,
    /// Bytes read from here for any purpose.
    AllRead,
    /// Ranges compared after a submission that start here.
    Compares,
    /// Bytes of here compared after submissions.
    Compared,
    /// Bytes of those written back into title memory.
    WrittenBack,
    /// Microseconds refreshes that start here spent asking the write watch
    /// or the guards which pages were written.
    AskUs,
    /// Bytes read into buffers' host copies, by [`Why`] ([`WHYS`] counts).
    Why,
    /// In memory the GPU owns ([`owned`]): refreshes of
    /// its host copies asked for and not made, and their bytes.
    Kept = 16,
    KeptBytes,
    /// Shader writes declared on its host copies and not compared or put
    /// back, and their bytes.
    Unbacked,
    UnbackedBytes,
    /// The title's GPU copies with a side here, done on the card between
    /// host copies instead of in title memory, and their bytes.
    OnCard,
    OnCardBytes,
    /// Bytes written into title memory here by copies done in title memory
    /// (`crate::host::copy_mapped`), counted only in memory the GPU owns
    /// (copy-backs are [`Count::WrittenBack`]).
    Into,
}

const COUNTS: usize = 23;

/// Why a buffer's host copy read title memory.
#[derive(Clone, Copy)]
pub(crate) enum Why {
    /// The page was never copied before.
    First,
    /// The write watch or the guards said the page was written since.
    Written,
    /// The memory is not watched: copied whole at every refresh.
    Unwatched,
    /// A root view read by the engine's size: copied whole, nothing asked.
    BySize,
    /// A final range, copied once per generation (`crate::finals`).
    Final,
}

const WHYS: usize = 5;
const WHY_WORDS: [&str; WHYS] =
    ["never copied before", "said written", "not watched", "a root view by size", "a final range's one copy"];

struct Region {
    base: usize,
    len: usize,
    /// The allocation type, XMem flags and protection as the title passed
    /// them.
    kind: u32,
    flags: u64,
    protect: u32,
    counts: [AtomicU64; COUNTS],
}

static REGIONS: RwLock<Vec<Region>> = RwLock::new(Vec::new());
/// The same counts for memory in no reservation.
static OUTSIDE: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// The title's alias pool is owned by the GPU: its host copies are the
/// only holders of its bytes.
///
/// The pool is the reservation `xmem_aliaspool_reserve_va` makes for the
/// render targets and pass-lifetime buffers of the alias groups; the
/// placer maps the same physical pages under resources whose pass ranges
/// do not overlap. No CPU write or read of a pool resource's bytes is in
/// the title's code, and no resource there gets initial data.
/// Mirrored like other title memory, every
/// copy-back into one resource's range marked the pages of every resource
/// sharing them as written, and the next refresh of each read them again
/// (128 MB a frame, with no write of the title's there).
///
/// A host copy of a range wholly in the pool is a buffer in the card's
/// memory with no CPU side: it is never refreshed from title memory,
/// shader writes to it are not snapshotted, compared or put back, and the
/// title's GPU copies to or from it are done on the card between host
/// copies (`crate::list`). What still reads or writes pool bytes in title
/// memory is counted per reservation ([`log`]).
///
/// How the title reserves its alias pool: `XMemVirtualAlloc(0, size,
/// MEM_RESERVE | 64 KiB pages, 0x23, 0x2404)` (`xmem_aliaspool_reserve_va`
/// 0x145EB1FA0, its only call). Of the title's 23 calls of
/// `XMemVirtualAlloc` no other passes these three: the pager's pool view
/// reserves with 0x23 and 0x2004 (GPU read-write, not write-combined), the
/// write-combined heap and the graphics heap's region 3 commit, and the
/// latter with flags 0x27. Write-combined, GPU read-write memory that only
/// physical pages ever back.
const POOL: (u32, u64, u32) = (0x2040_2000, 0x23, 0x2404);

/// Who made a range of [`OWNED`] the GPU's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Owner {
    /// An alias pool reservation.
    Pool,
    /// A buffer of the write-combined heap taken from its creation to its
    /// release (`crate::wcheap`).
    Taken,
}

/// The ranges the GPU owns, by start: (end, who made it the GPU's). They do
/// not overlap, so the range an address lies in is the last one starting
/// at or below it: a lookup by address, however many buffers are taken.
/// The alias pool's reservation alive: the title gives a pool back with
/// `VirtualFree`, which we do not see; its next pool's reservation, or
/// another reservation over its addresses, is what says it is gone
/// ([`reserved`]). Taken buffers come and
/// go with the title's creation and release ([`take`], [`untake`]).
static OWNED: RwLock<OwnedTable> = RwLock::new(OwnedTable::new());
/// Lock-free seqlock projection of [`OWNED`], published under [`OWNED`]'s write lock.
static OWNED_FAST: OwnedFast = OwnedFast::new();

/// Inline capacity of sorted taken-buffer ranges cached inside [`OwnedFast`]
/// so WC-heap lookups stay lock-free even when multiple buffers are taken.
const TAKEN_INLINE: usize = 32;

/// [`OWNED`]'s backing map together with its incrementally maintained per-owner
/// counts and bounding boxes.
struct OwnedTable {
    map: BTreeMap<usize, (usize, Owner)>,
    bounds: OwnedSnapshot,
}

impl std::ops::Deref for OwnedTable {
    type Target = BTreeMap<usize, (usize, Owner)>;
    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl std::ops::DerefMut for OwnedTable {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.map
    }
}

impl OwnedTable {
    const fn new() -> Self {
        Self { map: BTreeMap::new(), bounds: OwnedSnapshot::EMPTY }
    }

    fn insert_taken(&mut self, start: usize, end: usize) -> bool {
        if meeting(&self.map, start, end).next().is_some() {
            return false;
        }
        self.map.insert(start, (end, Owner::Taken));
        let b = &mut self.bounds;
        b.taken_count += 1;
        b.taken_min = b.taken_min.min(start);
        b.taken_max = b.taken_max.max(end);
        true
    }

    fn remove_taken(&mut self, start: usize) -> Option<usize> {
        let Some(&(end, Owner::Taken)) = self.map.get(&start) else { return None };
        self.map.remove(&start);
        let b = &mut self.bounds;
        b.taken_count -= 1;
        if b.taken_count == 0 {
            b.taken_min = usize::MAX;
            b.taken_max = 0;
        } else {
            // Ranges are non-overlapping, so starts and ends both increase with key order.
            if start == b.taken_min {
                b.taken_min = self.map.iter().find(|(_, v)| v.1 == Owner::Taken).map_or(usize::MAX, |(&s, _)| s);
            }
            if end == b.taken_max {
                b.taken_max = self.map.iter().rev().find(|(_, v)| v.1 == Owner::Taken).map_or(0, |(_, v)| v.0);
            }
        }
        Some(end)
    }

    fn recompute_bounds(&mut self) {
        let mut b = OwnedSnapshot::EMPTY;
        for (&start, &(end, owner)) in &self.map {
            let (count, min, max) = match owner {
                Owner::Pool => (&mut b.pool_count, &mut b.pool_min, &mut b.pool_max),
                Owner::Taken => (&mut b.taken_count, &mut b.taken_min, &mut b.taken_max),
            };
            *count += 1;
            *min = (*min).min(start);
            *max = (*max).max(end);
        }
        self.bounds = b;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct OwnedSnapshot {
    pool_count: usize,
    pool_min: usize,
    pool_max: usize,
    taken_count: usize,
    taken_min: usize,
    taken_max: usize,
}

impl OwnedSnapshot {
    const EMPTY: Self = Self {
        pool_count: 0,
        pool_min: usize::MAX,
        pool_max: 0,
        taken_count: 0,
        taken_min: usize::MAX,
        taken_max: 0,
    };

    /// Whether all of `[at, end)` lies in a single owned range: `Some` when the
    /// counts and bounding boxes settle it without inspecting individual taken ranges.
    #[inline]
    fn owned(&self, at: usize, end: usize) -> Option<bool> {
        if self.pool_count == 1 && self.pool_min <= at && end <= self.pool_max {
            return Some(true);
        }
        if self.taken_count == 1 && self.taken_min <= at && end <= self.taken_max {
            return Some(true);
        }
        let maybe_pool = self.pool_count > 1 && self.pool_min <= at && end <= self.pool_max;
        let maybe_taken = self.taken_count > 1 && self.taken_min <= at && end <= self.taken_max;
        (!maybe_pool && !maybe_taken).then_some(false)
    }

    #[inline]
    fn touches(&self, at: usize, end: usize) -> Option<bool> {
        let pool = self.pool_count > 0 && self.pool_min < end && at < self.pool_max;
        let taken = self.taken_count > 0 && self.taken_min < end && at < self.taken_max;
        if (pool && self.pool_count == 1) || (taken && self.taken_count == 1) {
            return Some(true);
        }
        (!pool && !taken).then_some(false)
    }

    #[inline]
    fn touches_taken(&self, at: usize, end: usize) -> Option<bool> {
        if self.taken_count == 0 || !(self.taken_min < end && at < self.taken_max) {
            return Some(false);
        }
        (self.taken_count == 1).then_some(true)
    }

    #[inline]
    fn in_taken(&self, at: usize, end: usize) -> Option<bool> {
        if self.taken_count == 0 || !(self.taken_min <= at && end <= self.taken_max) {
            return Some(false);
        }
        (self.taken_count == 1).then_some(true)
    }

    #[inline]
    fn pool_range_of(&self, address: usize) -> Option<Option<(usize, usize)>> {
        if self.pool_count == 0 || !(self.pool_min <= address && address < self.pool_max) {
            return Some(None);
        }
        (self.pool_count == 1).then_some(Some((self.pool_min, self.pool_max)))
    }
}

/// Cache-line-aligned seqlock over [`OwnedSnapshot`] plus an inline sorted table
/// of up to [`TAKEN_INLINE`] taken-buffer ranges.
///
/// Writers always hold [`OWNED`]'s write lock, so publishes are strictly serialized.
/// Readers touch only the first cache line (6 bounds fields + sequence counter) for
/// misses outside the bounding boxes or single-range owners, and scan `taken_slots`
/// under the same sequence validation when `2 <= taken_count <= TAKEN_INLINE` and
/// the query falls inside `[taken_min, taken_max]`. Readers fall back to `OWNED.read()`
/// only during a concurrent publish or when `pool_count > 1` / `taken_count > TAKEN_INLINE`
/// inside the bounding box.
#[repr(align(64))]
struct OwnedFast {
    seq: AtomicU64,
    fields: [AtomicUsize; 6],
    taken_slots: [(AtomicUsize, AtomicUsize); TAKEN_INLINE],
}

impl OwnedFast {
    const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            fields: [
                AtomicUsize::new(0),
                AtomicUsize::new(usize::MAX),
                AtomicUsize::new(0),
                AtomicUsize::new(0),
                AtomicUsize::new(usize::MAX),
                AtomicUsize::new(0),
            ],
            taken_slots: [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; TAKEN_INLINE],
        }
    }

    fn publish(&self, table: &OwnedTable) {
        let b = table.bounds;
        let s = self.seq.load(Relaxed);
        self.seq.store(s.wrapping_add(1), Release);
        fence(Release);
        let values = [b.pool_count, b.pool_min, b.pool_max, b.taken_count, b.taken_min, b.taken_max];
        for (field, value) in self.fields.iter().zip(values) {
            field.store(value, Relaxed);
        }
        if b.taken_count > 1 && b.taken_count <= TAKEN_INLINE {
            let mut idx = 0usize;
            for (&start, &(end, owner)) in &table.map {
                if owner == Owner::Taken {
                    self.taken_slots[idx].0.store(start, Relaxed);
                    self.taken_slots[idx].1.store(end, Relaxed);
                    idx += 1;
                }
            }
            debug_assert_eq!(idx, b.taken_count);
        }
        self.seq.store(s.wrapping_add(2), Release);
    }

    /// Reads the bounds snapshot and returns `(seq, snapshot)` if consistent.
    #[inline]
    fn read_bounds(&self) -> Option<(u64, OwnedSnapshot)> {
        let s1 = self.seq.load(Acquire);
        if s1 & 1 != 0 {
            return None;
        }
        let f = |i: usize| self.fields[i].load(Relaxed);
        let snap = OwnedSnapshot {
            pool_count: f(0),
            pool_min: f(1),
            pool_max: f(2),
            taken_count: f(3),
            taken_min: f(4),
            taken_max: f(5),
        };
        fence(Acquire);
        (self.seq.load(Relaxed) == s1).then_some((s1, snap))
    }

    /// Scans `taken_slots[..count]` under sequence `s1` for either containment
    /// (`any == false`) or overlap (`any == true`). Re-validates `seq == s1`
    /// after the scan so a concurrent publish never yields a torn answer.
    #[inline]
    fn scan_taken(&self, s1: u64, count: usize, at: usize, end: usize, any: bool) -> Option<bool> {
        let mut found = false;
        for (slot_s, slot_e) in &self.taken_slots[..count] {
            let s = slot_s.load(Relaxed);
            let e = slot_e.load(Relaxed);
            if any {
                if s >= end {
                    break;
                }
                if at < e {
                    found = true;
                    break;
                }
            } else {
                if s > at {
                    break;
                }
                if end <= e {
                    found = true;
                    break;
                }
            }
        }
        fence(Acquire);
        (self.seq.load(Relaxed) == s1).then_some(found)
    }

    #[inline]
    fn query_owned(&self, at: usize, end: usize) -> Option<bool> {
        let (s1, snap) = self.read_bounds()?;
        if let Some(known) = snap.owned(at, end) {
            return Some(known);
        }
        let maybe_pool = snap.pool_count > 1 && snap.pool_min <= at && end <= snap.pool_max;
        if !maybe_pool && snap.taken_count > 1 && snap.taken_count <= TAKEN_INLINE {
            return self.scan_taken(s1, snap.taken_count, at, end, false);
        }
        None
    }

    #[inline]
    fn query_touches_owned(&self, at: usize, end: usize) -> Option<bool> {
        let (s1, snap) = self.read_bounds()?;
        if let Some(known) = snap.touches(at, end) {
            return Some(known);
        }
        let maybe_pool = snap.pool_count > 1 && snap.pool_min < end && at < snap.pool_max;
        if !maybe_pool && snap.taken_count > 1 && snap.taken_count <= TAKEN_INLINE {
            return self.scan_taken(s1, snap.taken_count, at, end, true);
        }
        None
    }

    #[inline]
    fn query_touches_taken(&self, at: usize, end: usize) -> Option<bool> {
        let (s1, snap) = self.read_bounds()?;
        if let Some(known) = snap.touches_taken(at, end) {
            return Some(known);
        }
        if snap.taken_count <= TAKEN_INLINE {
            return self.scan_taken(s1, snap.taken_count, at, end, true);
        }
        None
    }

    #[inline]
    fn query_in_taken(&self, at: usize, end: usize) -> Option<bool> {
        let (s1, snap) = self.read_bounds()?;
        if let Some(known) = snap.in_taken(at, end) {
            return Some(known);
        }
        if snap.taken_count <= TAKEN_INLINE {
            return self.scan_taken(s1, snap.taken_count, at, end, false);
        }
        None
    }

    #[inline]
    fn query_pool_range_of(&self, address: usize) -> Option<Option<(usize, usize)>> {
        let (_, snap) = self.read_bounds()?;
        snap.pool_range_of(address)
    }
}

/// Append-only lock-free range set for rare, permanent heap reservations
/// (`WC_HEAPS`, `COHERENT`, `COMMITTED`). Up to `INLINE` ranges live in atomic
/// slots published by a `Release` store of `count`; readers take no lock and
/// perform no atomic RMWs. Additional ranges spill into `overflow` behind a lock.
#[repr(align(64))]
struct RangeSet<const INLINE: usize> {
    count: AtomicUsize,
    slots: [(AtomicUsize, AtomicUsize); INLINE],
    overflow: RwLock<Vec<(usize, usize)>>,
}

impl<const INLINE: usize> RangeSet<INLINE> {
    const fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
            slots: [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; INLINE],
            overflow: RwLock::new(Vec::new()),
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.count.load(Relaxed)
    }

    fn ranges(&self) -> Vec<(usize, usize)> {
        let count = self.count.load(Acquire);
        let mut all: Vec<(usize, usize)> =
            self.slots[..count.min(INLINE)].iter().map(|(b, e)| (b.load(Relaxed), e.load(Relaxed))).collect();
        if count > INLINE {
            all.extend(self.overflow.read().unwrap_or_else(|e| e.into_inner()).iter().copied());
        }
        all
    }

    /// Inserts `[base, base + len)` unless already wholly covered by an existing
    /// range. Returns `true` when a new range was published.
    fn add(&self, base: usize, len: usize) -> bool {
        let end = base.saturating_add(len);
        // Write lock serializes writers; hot readers never touch `overflow` for inline slots.
        let mut overflow = self.overflow.write().unwrap_or_else(|e| e.into_inner());
        let count = self.count.load(Relaxed);
        let held = self.slots[..count.min(INLINE)]
            .iter()
            .any(|(b, e)| b.load(Relaxed) <= base && end <= e.load(Relaxed))
            || overflow.iter().any(|&(b, e)| b <= base && end <= e);
        if held {
            return false;
        }
        if count < INLINE {
            self.slots[count].0.store(base, Relaxed);
            self.slots[count].1.store(end, Relaxed);
        } else {
            overflow.push((base, end));
        }
        self.count.store(count + 1, Release);
        true
    }

    #[inline]
    fn find(&self, at: usize, end: usize, any: bool) -> bool {
        let count = self.count.load(Acquire);
        if count == 0 {
            return false;
        }
        let hit = |b: usize, e: usize| if any { b < end && at < e } else { b <= at && end <= e };
        if self.slots[..count.min(INLINE)].iter().any(|(b, e)| hit(b.load(Relaxed), e.load(Relaxed))) {
            return true;
        }
        count > INLINE && self.overflow.read().unwrap_or_else(|e| e.into_inner()).iter().any(|&(b, e)| hit(b, e))
    }

    #[inline]
    fn contains(&self, at: usize, len: usize) -> bool {
        self.find(at, at.saturating_add(len.max(1)), false)
    }

    #[inline]
    fn meets(&self, at: usize, len: usize) -> bool {
        self.find(at, at.saturating_add(len.max(1)), true)
    }
}

/// Seqlock-published small array of disjoint `[start, end)` intervals (for
/// `GRAPHICS_HEAP_RUNS` and `EXEC_READ_FAST` derived from `REGIONS`).
/// When `overflow` is set (more than `INLINE` entries or complex overlapping
/// metadata), readers return `None` and fall back to `REGIONS.read()`.
#[repr(align(64))]
struct SeqRanges<const INLINE: usize> {
    seq: AtomicU64,
    count: AtomicUsize,
    overflow: AtomicBool,
    slots: [(AtomicUsize, AtomicUsize); INLINE],
}

impl<const INLINE: usize> SeqRanges<INLINE> {
    const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            count: AtomicUsize::new(0),
            overflow: AtomicBool::new(false),
            slots: [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; INLINE],
        }
    }

    /// Publishes `ranges` under the caller's write lock (`REGIONS.write()`), or
    /// marks overflow if `ranges` is `None` or longer than `INLINE`.
    fn publish(&self, ranges: Option<&[(usize, usize)]>) {
        let s = self.seq.load(Relaxed);
        self.seq.store(s.wrapping_add(1), Release);
        fence(Release);
        match ranges {
            Some(list) if list.len() <= INLINE => {
                for (slot, &(start, end)) in self.slots.iter().zip(list.iter()) {
                    slot.0.store(start, Relaxed);
                    slot.1.store(end, Relaxed);
                }
                self.count.store(list.len(), Relaxed);
                self.overflow.store(false, Relaxed);
            }
            _ => {
                self.count.store(0, Relaxed);
                self.overflow.store(true, Relaxed);
            }
        }
        self.seq.store(s.wrapping_add(2), Release);
    }

    /// Returns `Some(true/false)` if `[at, end)` is contained in one of the
    /// published ranges, or `None` if overflowed or concurrently updated.
    #[inline]
    fn contains_span(&self, at: usize, end: usize) -> Option<bool> {
        let s1 = self.seq.load(Acquire);
        if s1 & 1 != 0 {
            return None;
        }
        if self.overflow.load(Relaxed) {
            return None;
        }
        let count = self.count.load(Relaxed);
        if count > INLINE {
            return None;
        }
        let mut found = false;
        for (slot_s, slot_e) in &self.slots[..count] {
            let s = slot_s.load(Relaxed);
            let e = slot_e.load(Relaxed);
            if s <= at && end <= e {
                found = true;
                break;
            }
        }
        fence(Acquire);
        (self.seq.load(Relaxed) == s1).then_some(found)
    }

    /// Copies the published ranges as `(u64, u64)` if not overflowed and consistent.
    fn to_u64_vec(&self) -> Option<Vec<(u64, u64)>> {
        let s1 = self.seq.load(Acquire);
        if s1 & 1 != 0 || self.overflow.load(Relaxed) {
            return None;
        }
        let count = self.count.load(Relaxed);
        if count > INLINE {
            return None;
        }
        let mut out = Vec::with_capacity(count);
        for (slot_s, slot_e) in &self.slots[..count] {
            out.push((slot_s.load(Relaxed) as u64, slot_e.load(Relaxed) as u64));
        }
        fence(Acquire);
        (self.seq.load(Relaxed) == s1).then_some(out)
    }
}

/// Inline slot count for [`WC_HEAPS`], [`COHERENT`], and [`COMMITTED`].
const HEAP_INLINE: usize = 8;

/// Lock-free projection of merged `flags == GRAPHICS_HEAP` runs in [`REGIONS`].
static GRAPHICS_HEAP_RUNS: SeqRanges<16> = SeqRanges::new();
/// Lock-free projection of pure `GPU_EXECUTE_READ` ranges in [`REGIONS`].
static EXEC_READ_FAST: SeqRanges<8> = SeqRanges::new();
/// Whether [`OWNED`] holds any range (asked first by [`owned`] and
/// [`touches_owned`], which draws and copies call).
static ANY_OWNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether [`OWNED`] holds a taken buffer (asked first by [`touches_taken`],
/// which every read of title memory calls): never set without the heap's
/// hooks.
static ANY_TAKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Taken buffers now, and their bytes.
static TAKEN_NOW: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The frame each taken buffer was taken in, by start: said with what met
/// the buffer ([`taken_met`]). Locked after [`OWNED`], never before it.
static TAKEN_FRAME: std::sync::Mutex<BTreeMap<usize, u64>> = std::sync::Mutex::new(BTreeMap::new());

/// The taken buffers sharing a byte with `[at, at + len)`, for a log line:
/// of each its start, its length and the frame it was taken in.
fn taken_met(at: usize, len: usize) -> String {
    let end = at.saturating_add(len.max(1));
    let owned = owned_map();
    let frames = TAKEN_FRAME.lock().unwrap_or_else(|e| e.into_inner());
    let mut met: Vec<String> = meeting(&owned, at, end)
        .filter(|r| r.2 == Owner::Taken)
        .map(|r| match frames.get(&r.0) {
            Some(frame) => format!("{:#x}+{:#x} taken in frame {frame}", r.0, r.1 - r.0),
            None => format!("{:#x}+{:#x}", r.0, r.1 - r.0),
        })
        .collect();
    met.reverse();
    met.join(", ")
}

/// How many of a kind of read of bytes the GPU does not keep in title
/// memory are said one by one ([`stale_read`], [`window_over_taken`]);
/// after them, each one that doubles the count.
const SAID_EACH: u64 = 16;

fn owned_map() -> std::sync::RwLockReadGuard<'static, OwnedTable> {
    OWNED.read().unwrap_or_else(|e| e.into_inner())
}

/// The ranges of `map` sharing a byte with `[at, end)`, highest first.
fn meeting(map: &BTreeMap<usize, (usize, Owner)>, at: usize, end: usize) -> impl Iterator<Item = (usize, usize, Owner)> + '_ {
    map.range(..end).rev().take_while(move |(_, v)| v.0 > at).map(|(&s, &(e, o))| (s, e, o))
}

/// How the title reserves its write-combined heap: `XMemVirtualAlloc(0,
/// size, MEM_COMMIT | MEM_RESERVE | 2 MiB pages, 0x283, 0x2404)` (memtype
/// 2, 0x141E1D4D6, its only call; `xmem_alloc_from_wc_heap` allocates from
/// it). Of the title's 23 calls of `XMemVirtualAlloc` no other passes these
/// three: the coherent heaps pass 0x183 and 0x22004, the nocache arena 64
/// KiB pages and 0x42404, the depth targets' private allocations 0x2004,
/// the alias pool 64 KiB pages and 0x23. CPU write-combined, GPU
/// read-write memory that the title's buffers with cpu_kind 0/1 are
/// allocated from (`crate::wcheap`).
const WC_HEAP: (u32, u64, u32) = (0x2000_3000, 0x283, 0x2404);

/// The write-combined heap's reservations.
static WC_HEAPS: RangeSet<HEAP_INLINE> = RangeSet::new();

/// Whether all of `[at, at + len)` lies in the write-combined heap's
/// reservation; a `len` of 0 asks about the byte at `at`.
#[inline]
pub(crate) fn in_wc_heap(at: usize, len: usize) -> bool {
    WC_HEAPS.contains(at, len)
}

/// Whether any of `[at, at + len)` lies in the write-combined heap.
#[inline]
pub(crate) fn meets_wc_heap(at: usize, len: usize) -> bool {
    WC_HEAPS.meets(at, len)
}

/// The parts of `[from, to)` in the write-combined heap, in order.
#[cfg(feature = "diagnostics")]
pub(crate) fn wc_heap_parts(from: usize, to: usize) -> Vec<(usize, usize)> {
    if from >= to {
        return Vec::new();
    }
    let mut parts: Vec<(usize, usize)> = WC_HEAPS
        .ranges()
        .into_iter()
        .filter(|&(base, end)| base < to && from < end)
        .map(|(base, end)| (from.max(base), to.min(end)))
        .collect();
    parts.sort_unstable();
    parts
}

/// Whether these arguments of `XMemVirtualAlloc` are the write-combined
/// heap's ([`WC_HEAP`]).
pub(crate) fn is_wc_heap(kind: u32, flags: u64, protect: u32) -> bool {
    (kind, flags, protect) == WC_HEAP
}

/// A reservation of `[base, base + len)` with these arguments: noted if it
/// is the write-combined heap's.
fn wc_heap(base: usize, len: usize, kind: u32, flags: u64, protect: u32) {
    if (kind, flags, protect) != WC_HEAP {
        return;
    }
    if !WC_HEAPS.add(base, len) {
        return;
    }
    tracing::debug!(
        base = format_args!("{base:#x}"),
        len = format_args!("{len:#x}"),
        "write-combined heap: its reservation (its buffers' final ranges)"
    );
}

/// The console's "GPU coherent" label in a reservation's protection. The
/// title's coherent heaps (memtypes 0, 4 and 5, its general heap) are made
/// with flags 0x183 and protection 0x22004; buffers with cpu_kind 2 or 3
/// are allocated from them.
const GPU_COHERENT: u32 = 0x2_0000;

/// The reservations whose protection carries [`GPU_COHERENT`].
static COHERENT: RangeSet<HEAP_INLINE> = RangeSet::new();

/// Whether all of `[at, at + len)` lies in one reservation labelled GPU
/// coherent; a `len` of 0 asks about the byte at `at`.
#[inline]
pub(crate) fn in_coherent(at: usize, len: usize) -> bool {
    COHERENT.contains(at, len)
}

/// A reservation of `[base, base + len)` with protection `protect`: noted
/// if it is labelled GPU coherent.
fn coherent(base: usize, len: usize, protect: u32) {
    if protect & GPU_COHERENT == 0 {
        return;
    }
    COHERENT.add(base, len);
}

/// The title's heaps committed at their reservation: the write-combined
/// heap and the coherent heaps, each made by one call that reserves and
/// commits it read-write (memtype 2,
/// and memtypes 0, 4 and 5, "commit 2 MB"). The runtime answers such a call
/// with plain committed memory and maps no view into it, the title has no
/// call that changes a protection, and it frees them only as it ends: their
/// bytes are readable for the run (`crate::safecopy::read`). The
/// write-combined heap committed as it is used (`crate::wcdemand`) stays
/// one of them: a read outside a live allocation commits its page.
static COMMITTED: RangeSet<HEAP_INLINE> = RangeSet::new();

/// Whether all of `[at, at + len)` lies in one of the title's heaps
/// committed at their reservation; a `len` of 0 asks about the byte at
/// `at`.
#[inline]
pub(crate) fn in_committed_heap(at: usize, len: usize) -> bool {
    COMMITTED.contains(at, len)
}

/// A reservation of `[base, base + len)` with these arguments: noted if it
/// is the write-combined heap's or one labelled GPU coherent, and the call
/// commits it readable and writable.
fn committed_heap(base: usize, len: usize, kind: u32, flags: u64, protect: u32) {
    const MEM_COMMIT: u32 = 0x1000;
    const PAGE_READWRITE: u32 = 4;
    let heap = (kind, flags, protect) == WC_HEAP || protect & GPU_COHERENT != 0;
    if !heap || kind & MEM_COMMIT == 0 || protect & 0xff != PAGE_READWRITE {
        return;
    }
    COMMITTED.add(base, len);
}

/// Whether all of `[at, at + len)` is memory the GPU owns;
/// a `len` of 0 asks about the byte at `at`.
#[inline]
pub(crate) fn owned(at: usize, len: usize) -> bool {
    if !ANY_OWNED.load(Relaxed) {
        return false;
    }
    let end = at.saturating_add(len.max(1));
    if let Some(known) = OWNED_FAST.query_owned(at, end) {
        return known;
    }
    owned_map().range(..=at).next_back().is_some_and(|(_, v)| end <= v.0)
}

/// Whether any of `[at, at + len)` is memory the GPU owns.
#[inline]
pub(crate) fn touches_owned(at: usize, len: usize) -> bool {
    if !ANY_OWNED.load(Relaxed) {
        return false;
    }
    let end = at.saturating_add(len.max(1));
    if let Some(known) = OWNED_FAST.query_touches_owned(at, end) {
        return known;
    }
    meeting(&owned_map(), at, end).next().is_some()
}

/// Whether any of `[at, at + len)` lies in a taken buffer
/// (`crate::wcheap`): a read of title memory there reads bytes the GPU no
/// longer keeps in it. One relaxed load while no buffer is taken.
#[inline]
pub(crate) fn touches_taken(at: usize, len: usize) -> bool {
    if !ANY_TAKEN.load(Relaxed) {
        return false;
    }
    let end = at.saturating_add(len.max(1));
    if let Some(known) = OWNED_FAST.query_touches_taken(at, end) {
        return known;
    }
    meeting(&owned_map(), at, end).any(|r| r.2 == Owner::Taken)
}

/// Whether all of `[at, at + len)` lies in one taken buffer.
#[inline]
pub(crate) fn in_taken(at: usize, len: usize) -> bool {
    if !ANY_TAKEN.load(Relaxed) {
        return false;
    }
    let end = at.saturating_add(len.max(1));
    if let Some(known) = OWNED_FAST.query_in_taken(at, end) {
        return known;
    }
    owned_map().range(..=at).next_back().is_some_and(|(_, v)| end <= v.0 && v.1 == Owner::Taken)
}

/// The parts of `[from, to)` outside taken buffers, in order: what a
/// refresh of a host copy of title memory may read without reading bytes
/// the GPU owns (`LARP_RESET_COPY_FIX`, `crate::shadow`).
pub(crate) fn outside_taken(from: usize, to: usize) -> Vec<(usize, usize)> {
    if from >= to {
        return Vec::new();
    }
    if !ANY_TAKEN.load(Relaxed) || OWNED_FAST.query_touches_taken(from, to) == Some(false) {
        return vec![(from, to)];
    }
    let mut taken: Vec<(usize, usize)> =
        meeting(&owned_map(), from, to).filter(|r| r.2 == Owner::Taken).map(|r| (r.0, r.1)).collect();
    taken.reverse();
    cut_out(from, to, &taken)
}

/// `[from, to)` without `cut` (in order of start, apart).
fn cut_out(from: usize, to: usize, cut: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = from;
    for &(a, b) in cut {
        if a > at {
            out.push((at, a.min(to)));
        }
        at = at.max(b);
        if at >= to {
            return out;
        }
    }
    if at < to {
        out.push((at, to));
    }
    out
}

/// The starts of the taken buffers sharing a byte with `[at, at + len)`.
pub(crate) fn taken_meeting(at: usize, len: usize) -> Vec<usize> {
    if !ANY_TAKEN.load(Relaxed) {
        return Vec::new();
    }
    let end = at.saturating_add(len.max(1));
    if OWNED_FAST.query_touches_taken(at, end) == Some(false) {
        return Vec::new();
    }
    meeting(&owned_map(), at, end).filter(|r| r.2 == Owner::Taken).map(|r| r.0).collect()
}

/// The buffer at `[start, start + len)` of the write-combined heap is the
/// GPU's from now on (`crate::wcheap`). False, and nothing changes, if any
/// of it is the GPU's already.
pub(crate) fn take(start: usize, len: usize) -> bool {
    let Some(end) = start.checked_add(len).filter(|_| len > 0) else { return false };
    let mut owned = OWNED.write().unwrap_or_else(|e| e.into_inner());
    if !owned.insert_taken(start, end) {
        return false;
    }
    OWNED_FAST.publish(&owned);
    TAKEN_FRAME.lock().unwrap_or_else(|e| e.into_inner()).insert(start, crate::frame::current());
    ANY_OWNED.store(true, Relaxed);
    ANY_TAKEN.store(true, Relaxed);
    TAKEN_NOW[0].fetch_add(1, Relaxed);
    TAKEN_NOW[1].fetch_add(len as u64, Relaxed);
    true
}

/// The taken buffer at `start` is no longer the GPU's (its release, or a
/// creation that failed). False if none was taken there.
pub(crate) fn untake(start: usize) -> bool {
    let mut owned = OWNED.write().unwrap_or_else(|e| e.into_inner());
    let Some(end) = owned.remove_taken(start) else { return false };
    OWNED_FAST.publish(&owned);
    TAKEN_FRAME.lock().unwrap_or_else(|e| e.into_inner()).remove(&start);
    TAKEN_NOW[0].fetch_sub(1, Relaxed);
    TAKEN_NOW[1].fetch_sub((end - start) as u64, Relaxed);
    ANY_OWNED.store(!owned.is_empty(), Relaxed);
    true
}

/// Taken buffers now and their bytes.
pub(crate) fn taken_now() -> [u64; 2] {
    std::array::from_fn(|i| TAKEN_NOW[i].load(Relaxed))
}

/// The alias pool's reservations now: (start, end).
pub(crate) fn pool_ranges() -> Vec<(usize, usize)> {
    owned_map().iter().filter(|(_, v)| v.1 == Owner::Pool).map(|(&s, v)| (s, v.0)).collect()
}

/// The alias pool's reservations the title has made ([`own`]): one for each
/// time it places the pool, the first and at every frame reset.
static POOL_PLACEMENTS: AtomicU64 = AtomicU64::new(0);

/// How many times the title has reserved its alias pool: a reservation at
/// addresses an earlier one had is another placement, with other pages
/// under them.
pub(crate) fn pool_placements() -> u64 {
    POOL_PLACEMENTS.load(Relaxed)
}

/// The alias pool's reservation that holds `address`.
pub(crate) fn pool_range_of(address: usize) -> Option<(usize, usize)> {
    if !ANY_OWNED.load(Relaxed) {
        return None;
    }
    if let Some(known) = OWNED_FAST.query_pool_range_of(address) {
        return known;
    }
    owned_map().range(..=address).next_back().filter(|(_, v)| v.1 == Owner::Pool && address < v.0).map(|(&s, v)| (s, v.0))
}

/// The pages of title memory in `[from, to)` that show a physical page now,
/// in address order, each with that page's name ([`MappedPages`]). `None`
/// where `larp_hle` cannot say without waiting, or gave no way to ask.
pub(crate) fn pool_pages(from: usize, to: usize) -> Option<Vec<(usize, [usize; 2])>> {
    let mut pages = Vec::new();
    MAPPED_PAGES.get()?(from, to, &mut pages).then_some(pages)
}

/// What `larp_hle`, which maps the title's physical pages
/// (`XMemMapPhysicalPages`), says is mapped in `[from, to)` now: for each
/// 64 KiB page of title memory there that shows a physical page, its
/// address and that page as two numbers, the same for one physical page
/// at every address it is mapped at. `false`, with nothing listed, where
/// it cannot say now without waiting.
pub type MappedPages = fn(from: usize, to: usize, out: &mut Vec<(usize, [usize; 2])>) -> bool;

/// [`MappedPages`], once `larp_hle` gives it ([`mapped_pages_from`]).
static MAPPED_PAGES: std::sync::OnceLock<MappedPages> = std::sync::OnceLock::new();

/// `larp_hle` gives the way to ask what physical pages are mapped where
/// ([`MappedPages`]): for the alias pool's layout on the host
/// ([`pool_pages`]) and its line ([`log_pool`]).
pub fn mapped_pages_from(pages: MappedPages) {
    let _ = MAPPED_PAGES.set(pages);
}

/// Logs what the alias pool's reservation holds on the card and in
/// physical pages: the host copies of buffers in it (`crate::shadow`), of
/// textures in it (`textures`: each one's title memory, start and end, and
/// its host copy's bytes, from `crate::resource::census`), and the
/// physical pages the title mapped under it ([`MappedPages`]): how many
/// distinct ones, how many of its addresses show one, and which of them
/// lie under a host copy. The title maps one physical page under several
/// resources whose passes do not overlap; a host copy is memory of its own
/// per resource.
///
/// `LARP_ALIAS_POOL_DUMP=1`: with it, a line for each resource of the
/// pool the layer knows (`all`: every texture whose object lies in it,
/// with its host copy's bytes or 0 and its kind; and the buffers' host
/// copies), with the physical pages under it as numbers of this dump's own
/// (runs `a-b`): which resources the title has share pages, for working out
/// offline how the host could share memory between them.
#[cfg(feature = "diagnostics")]
pub(crate) fn log_pool(textures: &[(usize, usize, u64)], all: &[(usize, usize, u64, usize)]) {
    const PAGE: usize = 64 << 10;
    let mib = |v: u64| v as f64 / (1 << 20) as f64;
    let pool = pool_ranges();
    if pool.is_empty() {
        tracing::debug!("memory of the alias pool: no reservation of it alive");
        return;
    }
    let reserved: usize = pool.iter().map(|&(s, e)| e - s).sum();
    // The ranges of each kind of host copy, by start, each with the
    // highest end up to it (windows may overlap): an address page lies
    // under one of them if the highest end among those starting before the
    // page's end is past the page's start.
    fn under(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
        ranges.sort_unstable();
        let mut high = 0;
        for range in &mut ranges {
            high = high.max(range.1);
            range.1 = high;
        }
        ranges
    }
    fn lies(ranges: &[(usize, usize)], at: usize) -> bool {
        let i = ranges.partition_point(|&(s, _)| s < at + PAGE);
        i > 0 && ranges[i - 1].1 > at
    }
    // Buffers' copies and windows', each as `crate::shadow` makes it in
    // the card's memory (64 KiB steps).
    let mut buffers = [0u64; 4];
    let mut buffer_ranges = Vec::new();
    static DUMP: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("LARP_ALIAS_POOL_DUMP").is_some_and(|v| v == "1"));
    let mut window_ranges = Vec::new();
    for &(from, to) in &pool {
        for (start, len, window) in crate::shadow::owned_in(from as u64, to as u64) {
            let i = if window { 2 } else { 0 };
            buffers[i] += 1;
            buffers[i + 1] += len.next_multiple_of(PAGE as u64);
            let range = (start as usize, (start + len) as usize);
            if window { window_ranges.push(range) } else { buffer_ranges.push(range) }
        }
    }
    let buffer_raw = buffer_ranges.clone();
    let buffer_ranges = under(buffer_ranges);
    let window_ranges = under(window_ranges);
    let texture_ranges = under(textures.iter().map(|&(s, e, _)| (s, e)).collect());
    let texture_host: u64 = textures.iter().map(|t| t.2).sum();
    let texture_title: u64 = textures.iter().map(|t| (t.1 - t.0) as u64).sum();
    let pages = match MAPPED_PAGES.get() {
        None => "physical pages not known: larp_hle gave no way to ask".to_owned(),
        Some(ask) => {
            // Asked with no lock of ours held: `larp_hle` calls into
            // this crate under its own lock.
            let mut mapped = Vec::new();
            let known = pool.iter().all(|&(from, to)| ask(from, to, &mut mapped));
            if known && *DUMP {
                // The physical pages by a number of this dump's, in the
                // order of their own names.
                let mut names: Vec<[usize; 2]> = mapped.iter().map(|m| m.1).collect();
                names.sort_unstable();
                names.dedup();
                let number: std::collections::HashMap<[usize; 2], usize> = names.iter().enumerate().map(|(i, &n)| (n, i)).collect();
                let by_address: std::collections::BTreeMap<usize, usize> = mapped.iter().map(|&(at, page)| (at, number[&page])).collect();
                let line = |kind: &str, start: usize, end: usize, host: u64| {
                    let mut runs = String::new();
                    let mut run: Option<(usize, usize)> = None;
                    let close = |run: (usize, usize), runs: &mut String| {
                        if !runs.is_empty() {
                            runs.push(',');
                        }
                        if run.0 == run.1 { runs.push_str(&run.0.to_string()) } else { runs.push_str(&format!("{}-{}", run.0, run.1)) }
                    };
                    for (_, &page) in by_address.range(start & !(PAGE - 1)..end) {
                        run = match run {
                            Some((a, b)) if page == b + 1 => Some((a, page)),
                            Some(r) => {
                                close(r, &mut runs);
                                Some((page, page))
                            }
                            None => Some((page, page)),
                        };
                    }
                    if let Some(r) = run {
                        close(r, &mut runs);
                    }
                    tracing::debug!("alias pool dump: {kind} at {start:#x} title bytes {} host bytes {host} pages {runs}", end - start);
                };
                tracing::debug!("alias pool dump: begins, {} physical pages, {} textures, {} buffers", names.len(), all.len(), buffer_raw.len());
                for &(start, end, host, kind) in all {
                    line(crate::resource::KINDS[kind], start, end, host);
                }
                for &(start, end) in &buffer_raw {
                    line("buffer", start, end, ((end - start) as u64).next_multiple_of(PAGE as u64));
                }
                tracing::debug!("alias pool dump: ends");
            }
            // Per address page: under a buffer's copy (1), a texture's (2),
            // a window's (4). Per physical page: how many address pages
            // show it, and the kinds of copy any of them lies under.
            let mut by_address = [0u64; 4];
            let mut physical: std::collections::HashMap<[usize; 2], (u64, u8)> =
                std::collections::HashMap::with_capacity(mapped.len());
            for &(at, page) in &mapped {
                let kinds = u8::from(lies(&buffer_ranges, at))
                    | u8::from(lies(&texture_ranges, at)) << 1
                    | u8::from(lies(&window_ranges, at)) << 2;
                for (bit, n) in by_address.iter_mut().take(3).enumerate() {
                    *n += u64::from(kinds >> bit & 1);
                }
                by_address[3] += u64::from(kinds == 0);
                let entry = physical.entry(page).or_default();
                entry.0 += 1;
                entry.1 |= kinds;
            }
            let shared: u64 = physical.values().filter(|p| p.0 > 1).map(|p| p.0).sum();
            let most = physical.values().map(|p| p.0).max().unwrap_or(0);
            // Distinct physical pages any of whose address pages lies under
            // a buffer's copy, a texture's, either, a window's, none of
            // these at any address.
            let mut distinct = [0u64; 5];
            for &(_, kinds) in physical.values() {
                distinct[0] += u64::from(kinds & 1 != 0);
                distinct[1] += u64::from(kinds & 2 != 0);
                distinct[2] += u64::from(kinds & 3 != 0);
                distinct[3] += u64::from(kinds & 4 != 0);
                distinct[4] += u64::from(kinds == 0);
            }
            let page_mib = |n: u64| mib(n * PAGE as u64);
            let [b, t, e, w, none] = distinct;
            if !known {
                "physical pages not known this time: a mapping call held their table".to_owned()
            } else {
                format!(
                    "address pages mapped {} ({:.1} MiB) of {}; distinct physical pages under them {} ({:.1} MiB); \
                     address pages whose physical page another address page of the pool shows too {}, the most address \
                     pages one physical page shows at {most}; distinct physical pages any of whose address pages lies \
                     under a buffer's host copy {b} ({:.1} MiB), a texture's {t} ({:.1} MiB), either {e} ({:.1} MiB), a \
                     window's {w} ({:.1} MiB), none of these at any address {none} ({:.1} MiB); address pages under a \
                     buffer's host copy {}, a texture's {}, a window's {}, none {}",
                    mapped.len(),
                    page_mib(mapped.len() as u64),
                    reserved / PAGE,
                    physical.len(),
                    page_mib(physical.len() as u64),
                    shared,
                    page_mib(b),
                    page_mib(t),
                    page_mib(e),
                    page_mib(w),
                    page_mib(none),
                    by_address[0],
                    by_address[1],
                    by_address[2],
                    by_address[3],
                )
            }
        }
    };
    tracing::debug!(
        "memory of the alias pool: reserved {} ({:.1} MiB); host copies of buffers in it {} {:.1} MiB, of windows \
         outside buffers {} {:.1} MiB, of textures {} {:.1} MiB ({:.1} MiB of title memory); {pages}",
        pool.iter().map(|&(s, e)| format!("{s:#x}+{:#x}", e - s)).collect::<Vec<_>>().join(", "),
        mib(reserved as u64),
        buffers[0],
        mib(buffers[1]),
        buffers[2],
        mib(buffers[3]),
        textures.len(),
        mib(texture_host),
        mib(texture_title),
    );
}

/// The owned ranges as they change with a reservation of `[base, base +
/// len)`: added if it is the pool's, else, where we chose the address (not
/// a part of a reservation the title placed itself), cut out of the pool's
/// ranges: the pool that held those addresses was given back. Taken buffers
/// lie in the write-combined heap, which is never given back.
fn own(base: usize, len: usize, kind: u32, flags: u64, protect: u32, title_placed: bool) {
    if len == 0 {
        return;
    }
    if title_placed && (kind, flags, protect) != POOL {
        return;
    }
    let mut evicted_pools: Vec<(usize, usize)> = Vec::new();
    {
        let mut owned = OWNED.write().unwrap_or_else(|e| e.into_inner());
        let end = base.saturating_add(len);
        if (kind, flags, protect) == POOL {
            POOL_PLACEMENTS.fetch_add(1, Relaxed);
            let held = owned.range(..=base).next_back().is_some_and(|(_, v)| end <= v.0);
            if !held {
                // One pool at a time: the title releases the whole pool before
                // it reserves the next (a frame reset, a rebuild), so the
                // ranges of an earlier one are free addresses by now.
                let gone: Vec<(usize, usize)> =
                    owned.iter().filter(|(_, v)| v.1 == Owner::Pool).map(|(&b, v)| (b, v.0)).collect();
                for (b, e) in gone {
                    owned.remove(&b);
                    evicted_pools.push((b, e));
                    tracing::debug!(
                        base = format_args!("{b:#x}"),
                        len = format_args!("{:#x}", e - b),
                        "alias pool: a reservation of it was given back: the title reserved its next pool"
                    );
                }
                owned.insert(base, (end, Owner::Pool));
                tracing::debug!(
                    base = format_args!("{base:#x}"),
                    len = format_args!("{len:#x}"),
                    "alias pool: its reservation (its memory is the GPU's)"
                );
            }
        } else {
            let cut: Vec<(usize, usize)> =
                meeting(&owned, base, end).filter(|r| r.2 == Owner::Pool).map(|r| (r.0, r.1)).collect();
            for (b, e) in cut {
                tracing::debug!(
                    base = format_args!("{b:#x}"),
                    len = format_args!("{:#x}", e - b),
                    by = format_args!("{base:#x}+{len:#x}"),
                    "alias pool: a reservation of it was given back: another reservation lies over it"
                );
                owned.remove(&b);
                if b < base {
                    owned.insert(b, (base, Owner::Pool));
                }
                if end < e {
                    owned.insert(end, (e, Owner::Pool));
                }
                let cut_from = b.max(base);
                let cut_to = e.min(end);
                if cut_from < cut_to {
                    evicted_pools.push((cut_from, cut_to));
                }
            }
        }
        owned.recompute_bounds();
        OWNED_FAST.publish(&owned);
        ANY_OWNED.store(!owned.is_empty(), Relaxed);
    }
    if crate::host::alias_pool_evict_on() {
        for (b, e) in evicted_pools {
            crate::poolheap::evict_range(b, e);
            crate::shadow::evict_pool_range(b, e);
        }
    }
}

/// The title reserved `[base, base + len)` with these arguments of
/// `XMemVirtualAlloc`. A reservation inside an earlier one (the parts of a
/// placeholder the title split, each with its own protection) is kept beside
/// it: an address belongs to the smallest reservation that holds it.
/// `title_placed`: the title gave the address (a part of a reservation of
/// its own), we did not choose it.
/// Computes the merged sorted `[start, end)` runs of `flags == GRAPHICS_HEAP`
/// regions, matching [`graphics_heap`] and [`in_graphics_heap`].
fn compute_graphics_heap_runs(regions: &[Region]) -> Vec<(usize, usize)> {
    let mut raw: Vec<(usize, usize)> =
        regions.iter().filter(|r| r.flags == GRAPHICS_HEAP).map(|r| (r.base, r.base.saturating_add(r.len))).collect();
    raw.sort_unstable();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (start, end) in raw {
        match runs.last_mut() {
            Some(run) if start <= run.1 => run.1 = run.1.max(end),
            _ => runs.push((start, end)),
        }
    }
    runs
}

/// Computes exact pure `GPU_EXECUTE_READ` ranges when every execute-read
/// reservation is strictly smaller than any overlapping reservation (no
/// smaller or equal reservation overlaps it). Returns `None` when nested or
/// equal-sized overlaps exist so `in_execute_read` falls back to `REGIONS.read()`.
fn compute_exec_read_exact(regions: &[Region]) -> Option<Vec<(usize, usize)>> {
    let mut out = Vec::new();
    for (i, r) in regions.iter().enumerate() {
        if r.protect & GPU_EXECUTE_READ == 0 {
            continue;
        }
        let r_end = r.base.saturating_add(r.len);
        let shadowed = regions.iter().enumerate().any(|(j, o)| {
            if i == j {
                return false;
            }
            let o_end = o.base.saturating_add(o.len);
            o.base < r_end && r.base < o_end && o.len <= r.len
        });
        if shadowed {
            return None;
        }
        out.push((r.base, r_end));
    }
    Some(out)
}

fn publish_region_projections(regions: &[Region]) {
    let gh_runs = compute_graphics_heap_runs(regions);
    GRAPHICS_HEAP_RUNS.publish(Some(&gh_runs));
    let er_runs = compute_exec_read_exact(regions);
    EXEC_READ_FAST.publish(er_runs.as_deref());
}

pub fn reserved(base: usize, len: usize, kind: u32, flags: u64, protect: u32, title_placed: bool) {
    if len == 0 {
        return;
    }
    RESERVED.fetch_add(1, Relaxed);
    own(base, len, kind, flags, protect, title_placed);
    wc_heap(base, len, kind, flags, protect);
    coherent(base, len, protect);
    committed_heap(base, len, kind, flags, protect);
    let mut regions = REGIONS.write().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = regions.iter_mut().find(|r| r.base == base && r.len == len) {
        (r.kind, r.flags, r.protect) = (kind, flags, protect);
        publish_region_projections(&regions);
        return;
    }
    regions.push(Region {
        base,
        len,
        kind,
        flags,
        protect,
        counts: [const { AtomicU64::new(0) }; COUNTS],
    });
    publish_region_projections(&regions);
}

/// For the crash report: the title's reservations that hold `at`, with what it passed for each.
/// Waits for no lock.
pub(crate) fn crash_address(at: usize) -> String {
    let regions = match REGIONS.try_read() {
        Ok(regions) => regions,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return "  title reservations: their lock is held, not read".to_owned(),
    };
    let said: Vec<String> = regions
        .iter()
        .filter(|r| r.base <= at && at - r.base < r.len)
        .map(|r| {
            format!("{:#x}+{:#x} (kind {:#x}, flags {:#x}, protection {:#x})", r.base, r.len, r.kind, r.flags, r.protect)
        })
        .collect();
    if said.is_empty() {
        "  in none of the title's reservations".to_owned()
    } else {
        format!("  in the title's reservation {}", said.join(" and "))
    }
}

fn smallest(regions: &[Region], at: usize) -> Option<&Region> {
    regions.iter().filter(|r| r.base <= at && at - r.base < r.len).min_by_key(|r| r.len)
}

/// The counters of the reservation `at` lies in, and where the next border
/// of any reservation above `at` is.
fn counters(regions: &[Region], at: usize) -> (&[AtomicU64; COUNTS], usize) {
    let border = regions
        .iter()
        .flat_map(|r| [r.base, r.base + r.len])
        .filter(|&b| b > at)
        .min()
        .unwrap_or(usize::MAX);
    (smallest(regions, at).map_or(&OUTSIDE, |r| &r.counts), border)
}

/// One event at `from` with `bytes[from..to)` split at the borders of the
/// reservations.
fn count(from: usize, to: usize, event: Count, bytes: Count) {
    let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
    let mut at = from;
    while at < to {
        let (c, border) = counters(&regions, at);
        if at == from {
            c[event as usize].fetch_add(1, Relaxed);
        }
        let upto = border.min(to);
        c[bytes as usize].fetch_add((upto - at) as u64, Relaxed);
        at = upto;
    }
}

/// The console's "GPU execute-read" label in a reservation's protection:
/// on the graphics heap only the transient pool carries it (R2;
/// the census line of reservation
/// 0xce90000+0x1b00000, protection 0x8404). The GPU never writes such
/// memory.
const GPU_EXECUTE_READ: u32 = 0x8000;

/// Whether all of `[at, at + len)` lies in one reservation labelled GPU
/// execute-read that is the smallest holding each of its bytes (no
/// reservation with labels of its own inside it meets the range).
#[inline]
pub(crate) fn in_execute_read(at: usize, len: usize) -> bool {
    let end = at.saturating_add(len.max(1));
    if let Some(known) = EXEC_READ_FAST.contains_span(at, end) {
        return known;
    }
    let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
    let Some(holder) = smallest(&regions, at) else {
        return false;
    };
    holder.protect & GPU_EXECUTE_READ != 0
        && end <= holder.base + holder.len
        && !regions.iter().any(|r| r.base > at && r.base < end && r.len < holder.len)
}

/// The base of the smallest reservation that holds `address`, 0 if none does.
#[cfg(feature = "diagnostics")]
pub(crate) fn base_of(address: usize) -> usize {
    let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
    regions
        .iter()
        .filter(|r| r.base <= address && address - r.base < r.len)
        .min_by_key(|r| r.len)
        .map_or(0, |r| r.base)
}

/// The reservation at `base` (as [`base_of`] gives it) in words: its range
/// and what it is, by the class the layer knows it as, else by its labels.
#[cfg(feature = "diagnostics")]
pub(crate) fn describe(base: usize) -> String {
    let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
    let Some(r) = regions.iter().filter(|r| r.base == base).min_by_key(|r| r.len) else {
        return "memory in no reservation".to_owned();
    };
    let class = if in_wc_heap(r.base, r.len) {
        "the write-combined heap".to_owned()
    } else if owned(r.base, r.len) {
        "the alias pool".to_owned()
    } else {
        format!("flags {:#x}, protection {:#x}: {}", r.flags, r.protect, words(r.flags, r.protect))
    };
    format!("reservation {:#x}+{:#x} ({class})", r.base, r.len)
}

/// A refresh of a host copy was asked about title memory `[from, from + len)`
/// and took `us`. The time goes to the reservation the range starts in.
pub(crate) fn refreshed(from: usize, len: usize, us: u64) {
    count(from, from + len, Count::Refreshes, Count::Asked);
    let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
    counters(&regions, from).0[Count::RefreshUs as usize].fetch_add(us, Relaxed);
}

/// Title memory `[from, to)` was read into a buffer's host copy.
pub(crate) fn read(from: usize, to: usize) {
    count(from, to, Count::Reads, Count::Read);
}

/// Title memory `[from, to)` is read into a buffer's host copy for this
/// reason (counted beside [`read`]; what no caller gives a reason for shows
/// as the difference).
pub(crate) fn why(from: usize, to: usize, why: Why) {
    #[cfg(feature = "diagnostics")]
    crate::finals::reading(match why {
        Why::First | Why::Written | Why::Unwatched => crate::finals::Reader::Refresh,
        Why::BySize => crate::finals::Reader::BySize,
        Why::Final => crate::finals::Reader::Once,
    });
    let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
    let mut at = from;
    while at < to {
        let (c, border) = counters(&regions, at);
        let upto = border.min(to);
        c[Count::Why as usize + why as usize].fetch_add((upto - at) as u64, Relaxed);
        at = upto;
    }
}

/// A refresh that starts at `from` spent `us` asking which pages were
/// written.
pub(crate) fn asked(from: usize, us: u64) {
    let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
    counters(&regions, from).0[Count::AskUs as usize].fetch_add(us, Relaxed);
}

/// Reservations told since the start ([`reserved`]): what a list taken
/// from [`with_flags`] is as old as.
static RESERVED: AtomicU64 = AtomicU64::new(0);

/// The count of reservations told so far.
pub(crate) fn told() -> u64 {
    RESERVED.load(Relaxed)
}

/// The reservations made with these XMem flags, as (base, bytes).
pub(crate) fn with_flags(flags: u64) -> Vec<(usize, usize)> {
    let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
    regions.iter().filter(|r| r.flags == flags).map(|r| (r.base, r.len)).collect()
}

/// The flags of the title's reservations that make up its graphics heap.
const GRAPHICS_HEAP: u64 = 0x27;

/// Whether `[at, end)` lies in the title's graphics heap.
#[inline]
pub(crate) fn in_graphics_heap(at: usize, end: usize) -> bool {
    if at >= end {
        return true;
    }
    if let Some(known) = GRAPHICS_HEAP_RUNS.contains_span(at, end) {
        return known;
    }
    let mut regions = with_flags(GRAPHICS_HEAP);
    regions.sort_unstable();
    let mut reached = at;
    for (base, len) in regions {
        if base <= reached && base + len > reached {
            reached = base + len;
        }
    }
    reached >= end
}

/// The title's graphics heap as runs of addresses `[start, end)`, in
/// order, reservations that touch joined: its transient pool and its frame
/// heaps, with the pools and record regions beside them.
/// The title hands memory there out anew
/// every frame; the reservations themselves stand for the run.
pub(crate) fn graphics_heap() -> Vec<(u64, u64)> {
    if let Some(runs) = GRAPHICS_HEAP_RUNS.to_u64_vec() {
        return runs;
    }
    let mut regions = with_flags(GRAPHICS_HEAP);
    regions.sort_unstable();
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for (base, len) in regions {
        let (start, end) = (base as u64, (base + len) as u64);
        match runs.last_mut() {
            Some(run) if start <= run.1 => run.1 = run.1.max(end),
            _ => runs.push((start, end)),
        }
    }
    runs
}

/// `len` bytes at `from` were read by one of the two functions every read
/// of title memory goes through (`crate::host::copy_mapped`, `read_into`).
pub(crate) fn read_any(from: usize, len: usize) {
    count(from, from + len, Count::AllReads, Count::AllRead);
    #[cfg(feature = "diagnostics")]
    crate::finals::read(from, len);
}

/// Title memory `[from, from + len)` was compared with what shaders left in
/// its host copy after a submission, and `written` bytes of it put back.
pub(crate) fn compared(from: usize, len: usize, written: usize) {
    count(from, from + len, Count::Compares, Count::Compared);
    let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
    counters(&regions, from).0[Count::WrittenBack as usize].fetch_add(written as u64, Relaxed);
}

/// A refresh of a host copy of memory the GPU owns was
/// asked for `[from, from + len)` and not made.
pub(crate) fn kept(from: usize, len: usize) {
    count(from, from + len, Count::Kept, Count::KeptBytes);
}

/// Shaders of a list may write `[from, from + len)` of
/// a host copy of memory the GPU owns; nothing is snapshotted, compared or
/// put back.
pub(crate) fn unbacked(from: usize, len: usize) {
    count(from, from + len, Count::Unbacked, Count::UnbackedBytes);
}

/// A GPU copy of the title's of `len` bytes from `src`
/// to `dst` was done on the card between host copies; counted where the
/// side the GPU owns is (the destination if both are).
pub(crate) fn on_card(dst: usize, src: usize, len: usize) {
    let at = if owned(dst, len) { dst } else { src };
    count(at, at + len, Count::OnCard, Count::OnCardBytes);
}

/// A copy done in title memory writes `[to, to + len)`.
pub(crate) fn into(to: usize, len: usize) {
    if !touches_owned(to, len) {
        return;
    }
    let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
    let mut at = to;
    while at < to + len {
        let (c, border) = counters(&regions, at);
        let upto = border.min(to + len);
        // (Only where the GPU owns the memory: the line is the pool's.)
        if owned(at, 1) {
            c[Count::Into as usize].fetch_add((upto - at) as u64, Relaxed);
        }
        at = upto;
    }
}

/// What still went through title memory where the GPU
/// owns it, by kind ([`REFUSED_WORDS`]): left undone, or done as before
/// where nothing else can be. Counted in every build, said once each.
pub(crate) static REFUSED: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

const REFUSED_WORDS: [&str; 9] = [
    "rectangle lists whose vertices lie in it not drawn",
    "read backs into it not made (a pitch or offset the host cannot copy to)",
    "bottom-of-pipe writes into it made in title memory only",
    "constants in it read from title memory (no room on the card for the list)",
    "title copies over it not made (no host copy)",
    "windows of title memory outside buffers made in it",
    "windows of title memory made partly over a taken buffer (mirrored: their bytes there are title memory's)",
    "windows of title memory already over a buffer when it was taken (mirrored as before)",
    "title copies partly over it made in title memory (a side neither wholly the GPU's nor wholly not)",
];

/// Kinds of [`REFUSED`].
#[derive(Clone, Copy)]
pub(crate) enum Refused {
    Rects,
    ReadBack,
    Write,
    Constants,
    Copy,
    Window,
    /// A window outside buffers made partly over a taken buffer.
    WindowPart,
    /// A window outside buffers that lay over a buffer when it was taken.
    WindowBefore,
    /// A title copy with a side partly in memory the GPU owns.
    CopyPart,
}

/// Something of kind `kind` at `[at, at + len)` went through title memory
/// that the GPU owns ([`REFUSED`]); said once per kind.
pub(crate) fn refused(kind: Refused, at: usize, len: usize) {
    if REFUSED[kind as usize].fetch_add(1, Relaxed) == 0 {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            len,
            "memory the GPU owns: {} (said once; diagnostics builds count them with the reservations)",
            REFUSED_WORDS[kind as usize]
        );
    }
}

/// A window of title memory outside buffers, `[start, start + bytes)` for
/// an ask of `[at, at + len)` made at `asker`, lies partly over a taken
/// buffer: it is mirrored as any window, so on the card it shows title
/// memory's bytes there and not what the GPU wrote into the buffer.
/// Counted with [`REFUSED`] and said as an error, the first [`SAID_EACH`]
/// one by one with the buffers met and the frame.
///
/// The window is on the finest grid there is (`crate::shadow`
/// `CLIPPED_GRIDS`), so the ask itself meets the buffer (`ask_meets`, said).
/// A taken buffer's memory is its creation's own allocation from the
/// title's write-combined heap (`crate::wcheap::registering`), and a heap
/// hands out no memory of a live allocation: the ask is then a view of a
/// buffer the title released, whose description stayed in a slot of its
/// heap of views, or a view that runs past the end of its own live buffer
/// into the next one. They come in numbers after a frame reset (a change of the
/// render size), where the title releases the buffers of the old size and
/// makes those of the new one in the same frame, at the old ones'
/// addresses: a play of 12-15 (build 48) had its first at each of two
/// resets, for buffers taken the frame before.
///
/// Which of the two it is, a released buffer's view or a view longer than
/// its live buffer, is said by what the table of title buffers has at the
/// ask's first byte (`ask_start`, [`AskStart`]) and counted by kind
/// ([`WINDOW_KINDS`], in the line): a release log of 12-15 could not tell
/// them apart.
#[cold]
pub(crate) fn window_over_taken(
    at: usize,
    len: usize,
    start: usize,
    bytes: usize,
    asker: &'static std::panic::Location<'static>,
    ask_start: AskStart,
) {
    let nth = REFUSED[Refused::WindowPart as usize].fetch_add(1, Relaxed) + 1;
    WINDOW_KINDS[ask_start.kind()].fetch_add(1, Relaxed);
    if nth <= SAID_EACH || nth.is_power_of_two() {
        let kinds: [u64; 4] = std::array::from_fn(|i| WINDOW_KINDS[i].load(Relaxed));
        tracing::error!(
            at = format_args!("{at:#x}"),
            len,
            window = format_args!("{start:#x}+{bytes:#x}"),
            asker = %asker,
            nth,
            frame = crate::frame::current(),
            buffers = %taken_met(start, bytes),
            ask_meets = touches_taken(at, len),
            ask_start = %ask_start.words(at, len),
            "memory the GPU owns: a window of title memory outside buffers is made partly over a buffer the \
             GPU owns: it shows title memory's bytes there, not what the GPU holds (the first 16 said, then \
             each that doubles the count); by what the title has at the ask's first byte so far: {} no buffer \
             (a released buffer's view), {} a live buffer the ask runs past (a view longer than its buffer), {} a \
             buffer the GPU owns, {} not looked at (the ask itself met none)",
            kinds[0],
            kinds[1],
            kinds[2],
            kinds[3],
        );
    }
}

/// [`window_over_taken`]'s windows since the start by [`AskStart::kind`].
static WINDOW_KINDS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// What the table of title buffers (`crate::shadow`) has at the first byte
/// of an ask that no registered buffer holds whole and that meets a taken
/// buffer ([`window_over_taken`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AskStart {
    /// The ask itself met no taken buffer when it was looked up (its window
    /// does: an ask with no length, whose window is not cut under 256
    /// bytes).
    NotLooked,
    /// No registered buffer holds the byte: the memory is no buffer's now.
    NoBuffer,
    /// The innermost registered buffer that holds the byte, `[start, start
    /// + len)`, which ends before the ask does; `taken`: the GPU owns it.
    Buffer { start: u64, len: u64, taken: bool },
}

impl AskStart {
    /// Its place in [`WINDOW_KINDS`].
    fn kind(self) -> usize {
        match self {
            AskStart::NoBuffer => 0,
            AskStart::Buffer { taken: false, .. } => 1,
            AskStart::Buffer { taken: true, .. } => 2,
            AskStart::NotLooked => 3,
        }
    }

    /// In words, for an ask of `[at, at + len)`.
    fn words(self, at: usize, len: usize) -> String {
        match self {
            AskStart::NotLooked => "not looked at".to_owned(),
            AskStart::NoBuffer => "no registered buffer holds the ask's first byte".to_owned(),
            AskStart::Buffer { start, len: held, taken } => format!(
                "the registered buffer {start:#x}+{held:#x}{} holds the ask's first byte and ends {} bytes before the ask does",
                if taken { " (the GPU owns it)" } else { "" },
                (at as u64).saturating_add(len.max(1) as u64).saturating_sub(start.saturating_add(held))
            ),
        }
    }
}

/// Reads of title memory inside taken buffers by the layer
/// (`crate::host::copy_mapped`, `read_into`): bytes the GPU no longer keeps
/// there, read all the same by a reader with no path to the card. Since the
/// start: reads, bytes; and per frame (taken by the frame lines).
pub(crate) static STALE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// [`STALE`] by where in the layer the read was made.
static STALE_AT: std::sync::Mutex<Vec<(&'static std::panic::Location<'static>, u64, u64)>> =
    std::sync::Mutex::new(Vec::new());

/// A read of title memory `[at, at + len)` made at `from` met a taken
/// buffer ([`touches_taken`]): counted, and said as an error, a reader's
/// first [`SAID_EACH`] one by one with the buffers met and the frame: what
/// was read is not what the GPU holds, and whatever is made of it (a
/// buffer's copy on the card, a compare) is wrong from there on. (Said
/// once per reader as a warning, it stood unread at the second of the
/// upscaler's level change in three runs.)
#[cold]
pub(crate) fn stale_read(at: usize, len: usize, from: &'static std::panic::Location<'static>) {
    STALE[0].fetch_add(1, Relaxed);
    STALE[1].fetch_add(len as u64, Relaxed);
    STALE[2].fetch_add(1, Relaxed);
    STALE[3].fetch_add(len as u64, Relaxed);
    let nth = {
        let mut by = STALE_AT.lock().unwrap_or_else(|e| e.into_inner());
        match by.iter_mut().find(|e| std::ptr::eq(e.0, from)) {
            Some(e) => {
                e.1 += 1;
                e.2 += len as u64;
                e.1
            }
            None => {
                by.push((from, 1, len as u64));
                1
            }
        }
    };
    if nth <= SAID_EACH || nth.is_power_of_two() {
        tracing::error!(
            at = format_args!("{at:#x}"),
            len,
            reader = %from,
            nth,
            frame = crate::frame::current(),
            buffers = %taken_met(at, len),
            "title memory read inside a buffer the GPU owns: the bytes there are not what the GPU holds \
             (a reader's first 16 said, then each that doubles its count)"
        );
    }
}

/// The stale reads by reader since the start, most bytes first.
pub(crate) fn stale_readers() -> Vec<(String, u64, u64)> {
    let by = STALE_AT.lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<(String, u64, u64)> = by.iter().map(|e| (e.0.to_string(), e.1, e.2)).collect();
    out.sort_by(|a, b| b.2.cmp(&a.2));
    out
}

/// The console's protection bits in words.
fn words(flags: u64, protect: u32) -> String {
    let mut w = Vec::new();
    w.push(match flags & 3 {
        1 => "reached by the CPU only",
        2 => "reached by the GPU only",
        3 => "reached by both",
        _ => "reached by neither",
    });
    w.push(match protect & 0xff {
        1 => "CPU no access",
        2 => "CPU read-only",
        4 => "CPU read-write",
        _ => "CPU other",
    });
    for (bit, word) in [
        (0x400, "write-combined"),
        (0x800, "GPU no access"),
        (0x1000, "GPU read-only"),
        (0x2000, "GPU read-write"),
        (0x4000, "GPU execute"),
        (0x8000, "GPU execute-read"),
        (0x1_0000, "GPU execute-read-write"),
        (0x2_0000, "GPU coherent"),
        (0x4_0000, "GPU uncached"),
    ] {
        if protect & bit != 0 {
            w.push(word);
        }
    }
    w.join(", ")
}

/// Logs the counts per frame, the reservations with most bytes read first,
/// and once the whole table.
pub(crate) fn log(frames: f64) {
    let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
    static TABLE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if TABLE.swap(regions.len(), Relaxed) != regions.len() {
        tracing::debug!("  the title's reservations: {} (an address belongs to the smallest that holds it)", regions.len());
        let mut all: Vec<&Region> = regions.iter().collect();
        all.sort_by_key(|r| (r.base, std::cmp::Reverse(r.len)));
        for r in all {
            tracing::debug!(
                "  reservation {:#x}+{:#x} ({:.1} MB): allocation type {:#x}, XMem flags {:#x}, protection {:#x} ({})",
                r.base,
                r.len,
                r.len as f64 / 1e6,
                r.kind,
                r.flags,
                r.protect,
                words(r.flags, r.protect),
            );
        }
    }
    let take = |c: &[AtomicU64; COUNTS]| -> [f64; COUNTS] { std::array::from_fn(|i| c[i].swap(0, Relaxed) as f64 / frames) };
    let mut rows: Vec<(String, [f64; COUNTS])> = regions
        .iter()
        .map(|r| {
            (
                format!("{:#x}+{:#x} (flags {:#x}, protection {:#x}: {})", r.base, r.len, r.flags, r.protect, words(r.flags, r.protect)),
                take(&r.counts),
            )
        })
        .collect();
    rows.push(("none (memory in no reservation)".to_string(), take(&OUTSIDE)));
    rows.retain(|(_, c)| c.iter().any(|&v| v > 0.0));
    rows.sort_by(|a, b| b.1[Count::AllRead as usize].total_cmp(&a.1[Count::AllRead as usize]));
    let sum = |i: Count| rows.iter().map(|(_, c)| c[i as usize]).sum::<f64>();
    tracing::debug!(
        "  title memory by the title's reservations, per frame: {:.0} refreshes of buffers' host copies asked about {:.1} MB \
         in {:.1} ms; {:.1} MB read into those copies in {:.0} reads; {:.1} MB read for any purpose in {:.0} reads; {:.1} MB \
         compared after submissions in {:.0} ranges, {:.2} MB of it written back (bytes are split at the reservations' \
         borders; a refresh's time and a range's written-back bytes go where it starts)",
        sum(Count::Refreshes),
        sum(Count::Asked) / 1e6,
        sum(Count::RefreshUs) / 1e3,
        sum(Count::Read) / 1e6,
        sum(Count::Reads),
        sum(Count::AllRead) / 1e6,
        sum(Count::AllReads),
        sum(Count::Compared) / 1e6,
        sum(Count::Compares),
        sum(Count::WrittenBack) / 1e6,
    );
    for (name, c) in rows {
        let v = |i: Count| c[i as usize];
        tracing::debug!(
            "  by reservation {name}: {:.0} refreshes asked about {:.1} MB in {:.1} ms; {:.2} MB read into copies in {:.0} \
             reads; {:.2} MB read for any purpose in {:.0} reads; {:.2} MB compared in {:.0} ranges, {:.3} MB written back",
            v(Count::Refreshes),
            v(Count::Asked) / 1e6,
            v(Count::RefreshUs) / 1e3,
            v(Count::Read) / 1e6,
            v(Count::Reads),
            v(Count::AllRead) / 1e6,
            v(Count::AllReads),
            v(Count::Compared) / 1e6,
            v(Count::Compares),
            v(Count::WrittenBack) / 1e6,
        );
        let given: f64 = (0..WHYS).map(|i| c[Count::Why as usize + i]).sum();
        if v(Count::Read) > 0.0 || v(Count::AskUs) > 0.0 {
            let whys: Vec<String> = (0..WHYS)
                .filter(|&i| c[Count::Why as usize + i] > 0.0)
                .map(|i| format!("{} {:.2} MB", WHY_WORDS[i], c[Count::Why as usize + i] / 1e6))
                .collect();
            tracing::debug!(
                "    its refreshes asked what was written for {:.1} ms; read into copies because: {}; no reason given {:.2} MB",
                v(Count::AskUs) / 1e3,
                if whys.is_empty() { "nothing".to_owned() } else { whys.join(", ") },
                (v(Count::Read) - given).max(0.0) / 1e6,
            );
        }
        if (Count::Kept as usize..=Count::Into as usize).any(|i| c[i] > 0.0) {
            tracing::debug!(
                "    owned by the GPU: {:.0} refreshes of its host copies not made ({:.1} MB asked); {:.0} ranges shaders \
                 may write not compared ({:.1} MB); {:.1} of the title's copies done on the card between host copies \
                 ({:.2} MB); {:.3} MB written into its title memory by copies done there",
                v(Count::Kept),
                v(Count::KeptBytes) / 1e6,
                v(Count::Unbacked),
                v(Count::UnbackedBytes) / 1e6,
                v(Count::OnCard),
                v(Count::OnCardBytes) / 1e6,
                v(Count::Into) / 1e6,
            );
        }
    }
    {
        let owned: Vec<(usize, usize)> =
            owned_map().iter().filter(|(_, v)| v.1 == Owner::Pool).map(|(&s, v)| (s, v.0 - s)).collect();
        let [copies, bytes, windows] = crate::shadow::owned_copies();
        let refused: Vec<String> = REFUSED
            .iter()
            .zip(REFUSED_WORDS)
            .filter(|(n, _)| n.load(Relaxed) > 0)
            .map(|(n, w)| format!("{} {w}", n.load(Relaxed)))
            .collect();
        let [taken, taken_bytes] = taken_now();
        tracing::debug!(
            "  memory the GPU owns: {} alias pool ranges ({}) and {taken} taken buffers of the write-combined heap \
             ({:.1} MB); {copies} host copies alive in the card's memory ({:.1} MB), {windows} of them windows \
             outside buffers; since the start: {}",
            owned.len(),
            owned.iter().map(|(b, n)| format!("{b:#x}+{n:#x}")).collect::<Vec<_>>().join(", "),
            taken_bytes as f64 / 1e6,
            bytes as f64 / 1e6,
            if refused.is_empty() { "nothing went through title memory".to_owned() } else { refused.join("; ") },
        );
        if ANY_TAKEN.load(Relaxed) || STALE[0].load(Relaxed) > 0 {
            let frame = [STALE[2].swap(0, Relaxed), STALE[3].swap(0, Relaxed)];
            let readers = stale_readers();
            tracing::debug!(
                "  memory the GPU owns, title memory read inside taken buffers by readers with no path to the card \
                 (stale bytes): per frame {:.1} reads, {:.3} MB; since the start {} reads, {:.2} MB; by reader: {}",
                frame[0] as f64 / frames,
                frame[1] as f64 / 1e6 / frames,
                STALE[0].load(Relaxed),
                STALE[1].load(Relaxed) as f64 / 1e6,
                if readers.is_empty() {
                    "none".to_owned()
                } else {
                    readers.iter().take(12).map(|(at, n, b)| format!("{at} {n} reads {:.2} MB", *b as f64 / 1e6)).collect::<Vec<_>>().join(", ")
                },
            );
        }
    }
}

/// For the memory report (`crate::memreport`): the lengths of the tables.
pub(crate) fn mem_lens(out: &mut Vec<(&'static str, u64)>) {
    use crate::memreport::push;
    push(out, "regions", REGIONS.read().unwrap_or_else(|e| e.into_inner()).len());
    push(out, "regions_owned", OWNED.read().unwrap_or_else(|e| e.into_inner()).len());
    push(out, "regions_taken_frame", TAKEN_FRAME.lock().unwrap_or_else(|e| e.into_inner()).len());
    push(out, "regions_wc_heaps", WC_HEAPS.len());
    push(out, "regions_coherent", COHERENT.len());
    push(out, "regions_committed", COMMITTED.len());
    push(out, "regions_stale_at", STALE_AT.lock().unwrap_or_else(|e| e.into_inner()).len());
}

#[cfg(test)]
mod ask_start_tests {
    use super::AskStart;

    /// The words of the window error say how far the ask runs past the
    /// buffer at its first byte, and each kind has its own count.
    #[test]
    fn a_view_longer_than_its_buffer_is_told_from_a_released_one() {
        // The 24,000-byte view of the 12-15 play, were a live buffer of
        // 0x3510 bytes at its start.
        let live = AskStart::Buffer { start: 0x15e37f980, len: 0x3510, taken: false };
        let words = live.words(0x15e37f980, 24_000);
        assert!(words.contains("0x15e37f980+0x3510 holds"), "{words}");
        assert!(words.contains(&format!("ends {} bytes before", 24_000 - 0x3510)), "{words}");
        assert!(AskStart::NoBuffer.words(0x15e37f980, 24_000).starts_with("no registered buffer"));
        let kinds = [
            AskStart::NoBuffer,
            live,
            AskStart::Buffer { start: 0, len: 16, taken: true },
            AskStart::NotLooked,
        ]
        .map(AskStart::kind);
        assert_eq!(kinds, [0, 1, 2, 3]);
    }
}

#[cfg(test)]
mod lockfree_tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Barrier, RwLock};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

    use super::{
        COUNTS, GPU_EXECUTE_READ, GRAPHICS_HEAP, OwnedFast, OwnedTable, Owner, RangeSet, Region,
        SeqRanges, TAKEN_INLINE, compute_exec_read_exact, compute_graphics_heap_runs, meeting,
        smallest,
    };

    fn rng(mut seed: u64) -> impl FnMut() -> u64 {
        move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        }
    }

    #[test]
    fn range_set_inline_and_overflow_oracle() {
        let mut next = rng(0xD1CE_5EED_0001_A3B7);
        for inline_case in [2usize, 8usize] {
            if inline_case == 2 {
                let set: RangeSet<2> = RangeSet::new();
                let mut ref_vec: Vec<(usize, usize)> = Vec::new();
                for _ in 0..30 {
                    let base = (next() as usize % 64) * 0x1000;
                    let len = (1 + (next() as usize % 8)) * 0x1000;
                    let end = base.saturating_add(len);
                    let ref_added = if ref_vec.iter().any(|&(b, n)| b <= base && end <= b + n) {
                        false
                    } else {
                        ref_vec.push((base, len));
                        true
                    };
                    assert_eq!(set.add(base, len), ref_added);
                    assert_eq!(set.len(), ref_vec.len());
                    for _ in 0..40 {
                        let at = next() as usize % (72 * 0x1000);
                        let qlen = if next() % 8 == 0 { 0 } else { next() as usize % 0x6000 };
                        let qend = at.saturating_add(qlen.max(1));
                        let ref_contains = ref_vec.iter().any(|&(b, n)| b <= at && qend <= b + n);
                        let ref_meets = ref_vec.iter().any(|&(b, n)| b < qend && at < b + n);
                        assert_eq!(set.contains(at, qlen), ref_contains, "contains {at:#x}+{qlen:#x}");
                        assert_eq!(set.meets(at, qlen), ref_meets, "meets {at:#x}+{qlen:#x}");
                    }
                }
            } else {
                // Concurrent 1-writer / 6-reader stress across inline -> overflow transition.
                let set = Arc::new(RangeSet::<8>::new());
                assert!(set.add(0x10_0000, 0x4000)); // permanent baseline slot 0
                let stop = Arc::new(AtomicBool::new(false));
                let start = Arc::new(Barrier::new(7));
                let mut handles = Vec::new();
                for tid in 0..6usize {
                    let set = Arc::clone(&set);
                    let stop = Arc::clone(&stop);
                    let start = Arc::clone(&start);
                    handles.push(std::thread::spawn(move || {
                        let mut r = rng(0x5555_0000 + tid as u64);
                        start.wait();
                        let mut ops = 0u64;
                        // At least one pass: the writer can finish before a reader's first.
                        loop {
                            // Permanent slot must always hit; never-inserted slot must always miss.
                            assert!(set.contains(0x10_1000, 0x100));
                            assert!(set.meets(0x0F_F000, 0x2000));
                            assert!(!set.contains(0x9000_0000, 0x100));
                            assert!(!set.meets(0x9000_0000, 0x100));
                            let probe = 0x20_0000 + (r() as usize % 32) * 0x10000;
                            let _ = set.contains(probe, 0x1000);
                            ops += 1;
                            if stop.load(Relaxed) {
                                break;
                            }
                        }
                        ops
                    }));
                }
                start.wait();
                let mut expected = vec![(0x10_0000usize, 0x10_4000usize)];
                for i in 0..24usize {
                    let b = 0x20_0000 + i * 0x10000;
                    assert!(set.add(b, 0x4000));
                    expected.push((b, b + 0x4000));
                    assert!(set.contains(b, 0x4000));
                    assert!(set.contains(b + 0x1000, 0));
                    assert!(!set.contains(b + 0x4000, 0x100));
                }
                stop.store(true, Relaxed);
                for h in handles {
                    assert!(h.join().unwrap() > 0);
                }
                assert_eq!(set.ranges(), expected);
            }
        }
    }

    #[test]
    fn owned_fast_fuzz_oracle_all_queries() {
        let mut next = rng(0x9E37_79B9_7F4A_7C15);
        let fast = OwnedFast::new();
        for round in 0..500usize {
            let mut t = OwnedTable::new();
            let pools = (next() % 3) as usize;
            for _ in 0..pools {
                let b = (next() as usize % 128) * 0x1000;
                let e = b + (1 + next() as usize % 8) * 0x1000;
                if meeting(&t, b, e).next().is_none() {
                    t.insert(b, (e, Owner::Pool));
                }
            }
            t.recompute_bounds();
            // Exercise 0, 1, 2..=TAKEN_INLINE (inline fast path), and >TAKEN_INLINE (fallback).
            let target_taken = match round % 5 {
                0 => 0,
                1 => 1,
                2 => 2 + (next() as usize % 8),
                3 => TAKEN_INLINE,
                _ => TAKEN_INLINE + 10,
            };
            let mut taken_starts = Vec::new();
            for _ in 0..target_taken * 2 {
                if taken_starts.len() >= target_taken {
                    break;
                }
                let b = (next() as usize % 256) * 0x1000;
                let e = b + (1 + next() as usize % 3) * 0x1000;
                if t.insert_taken(b, e) {
                    taken_starts.push(b);
                }
            }
            if round % 2 == 0 && !taken_starts.is_empty() {
                let rm = taken_starts.swap_remove(next() as usize % taken_starts.len());
                assert!(t.remove_taken(rm).is_some());
            }
            let incremental = t.bounds;
            t.recompute_bounds();
            assert_eq!(incremental, t.bounds, "incremental bounds drifted on round {round}");
            fast.publish(&t);

            for _ in 0..200 {
                let at = next() as usize % (280 * 0x1000);
                let end = at + 1 + (next() as usize % 0x5000);
                let ref_owned = t.range(..=at).next_back().is_some_and(|(_, v)| end <= v.0);
                let ref_touches = meeting(&t, at, end).next().is_some();
                let ref_touches_taken = meeting(&t, at, end).any(|r| r.2 == Owner::Taken);
                let ref_in_taken = t.range(..=at).next_back().is_some_and(|(_, v)| end <= v.0 && v.1 == Owner::Taken);
                let ref_pool = t.range(..=at).next_back().filter(|(_, v)| v.1 == Owner::Pool && at < v.0).map(|(&s, v)| (s, v.0));

                if let Some(v) = fast.query_owned(at, end) {
                    assert_eq!(v, ref_owned, "owned {at:#x}..{end:#x} round {round}");
                } else {
                    assert!(
                        t.bounds.pool_count > 1 || t.bounds.taken_count > TAKEN_INLINE,
                        "unexpected owned fallback on round {round}: {:?}",
                        t.bounds
                    );
                }
                if let Some(v) = fast.query_touches_owned(at, end) {
                    assert_eq!(v, ref_touches, "touches_owned {at:#x}..{end:#x} round {round}");
                }
                if let Some(v) = fast.query_touches_taken(at, end) {
                    assert_eq!(v, ref_touches_taken, "touches_taken {at:#x}..{end:#x} round {round}");
                } else {
                    assert!(t.bounds.taken_count > TAKEN_INLINE);
                }
                if let Some(v) = fast.query_in_taken(at, end) {
                    assert_eq!(v, ref_in_taken, "in_taken {at:#x}..{end:#x} round {round}");
                } else {
                    assert!(t.bounds.taken_count > TAKEN_INLINE);
                }
                if let Some(v) = fast.query_pool_range_of(at) {
                    assert_eq!(v, ref_pool, "pool_range_of {at:#x} round {round}");
                } else {
                    assert!(t.bounds.pool_count > 1);
                }
            }
        }
    }

    #[test]
    fn owned_fast_concurrent_insert_remove_oracle() {
        let table = Arc::new(RwLock::new(OwnedTable::new()));
        let fast = Arc::new(OwnedFast::new());
        // Permanent pool and permanent taken range that stay live across all mutations.
        const PERM_POOL: (usize, usize) = (0x1000_0000, 0x1100_0000);
        const PERM_TAKEN: (usize, usize) = (0x2000_0000, 0x2001_0000);
        const NEVER_OWNED: (usize, usize) = (0x9000_0000, 0x9001_0000);
        {
            let mut g = table.write().unwrap();
            g.insert(PERM_POOL.0, (PERM_POOL.1, Owner::Pool));
            g.recompute_bounds();
            assert!(g.insert_taken(PERM_TAKEN.0, PERM_TAKEN.1));
            fast.publish(&g);
        }

        let stop = Arc::new(AtomicBool::new(false));
        let start = Arc::new(Barrier::new(9));
        let mut readers = Vec::new();
        for tid in 0..8usize {
            let table = Arc::clone(&table);
            let fast = Arc::clone(&fast);
            let stop = Arc::clone(&stop);
            let start = Arc::clone(&start);
            readers.push(std::thread::spawn(move || {
                let mut next = rng(0xC001_CAFE_0000 + tid as u64);
                let mut fast_hits = 0u64;
                let mut fallbacks = 0u64;
                start.wait();
                while !stop.load(Relaxed) {
                    // Permanent pool / taken invariants must hold on every lock-free read.
                    let p_owned = fast.query_owned(PERM_POOL.0 + 0x100, PERM_POOL.0 + 0x200).unwrap_or_else(|| {
                        fallbacks += 1;
                        let g = table.read().unwrap();
                        g.range(..=PERM_POOL.0 + 0x100).next_back().is_some_and(|(_, v)| PERM_POOL.0 + 0x200 <= v.0)
                    });
                    assert!(p_owned);

                    let t_in = fast.query_in_taken(PERM_TAKEN.0 + 0x10, PERM_TAKEN.0 + 0x20).unwrap_or_else(|| {
                        fallbacks += 1;
                        let g = table.read().unwrap();
                        g.range(..=PERM_TAKEN.0 + 0x10)
                            .next_back()
                            .is_some_and(|(_, v)| PERM_TAKEN.0 + 0x20 <= v.0 && v.1 == Owner::Taken)
                    });
                    assert!(t_in);

                    let never = fast.query_touches_owned(NEVER_OWNED.0, NEVER_OWNED.1).unwrap_or_else(|| {
                        fallbacks += 1;
                        meeting(&table.read().unwrap(), NEVER_OWNED.0, NEVER_OWNED.1).next().is_some()
                    });
                    assert!(!never);

                    let p_range = fast.query_pool_range_of(PERM_POOL.0 + 0x400).unwrap_or_else(|| {
                        fallbacks += 1;
                        let g = table.read().unwrap();
                        g.range(..=PERM_POOL.0 + 0x400)
                            .next_back()
                            .filter(|(_, v)| v.1 == Owner::Pool && PERM_POOL.0 + 0x400 < v.0)
                            .map(|(&s, v)| (s, v.0))
                    });
                    assert_eq!(p_range, Some(PERM_POOL));

                    // Random probes in the churn region: check bounds consistency when snapshot succeeds.
                    let at = 0x3000_0000 + (next() as usize % 64) * 0x10000;
                    let end = at + 0x2000;
                    if let Some((_, snap)) = fast.read_bounds() {
                        assert!(snap.pool_count >= 1);
                        assert!(snap.taken_count >= 1);
                        assert!(snap.pool_min < snap.pool_max);
                        assert!(snap.taken_min < snap.taken_max);
                        fast_hits += 1;
                    }
                    let _ = fast.query_owned(at, end);
                    let _ = fast.query_touches_taken(at, end);
                    let _ = fast.query_in_taken(at, end);
                }
                (fast_hits, fallbacks)
            }));
        }

        start.wait();
        let mut next = rng(0xBAAD_F00D_7777);
        let mut active: Vec<usize> = Vec::new();
        for _ in 0..3000 {
            let mut g = table.write().unwrap();
            if active.len() < 40 && (active.is_empty() || next() % 3 != 0) {
                let start_addr = 0x3000_0000 + (next() as usize % 64) * 0x10000;
                if g.insert_taken(start_addr, start_addr + 0x8000) {
                    active.push(start_addr);
                    fast.publish(&g);
                }
            } else if !active.is_empty() {
                let idx = next() as usize % active.len();
                let addr = active.swap_remove(idx);
                assert!(g.remove_taken(addr).is_some());
                fast.publish(&g);
            }
        }
        stop.store(true, Relaxed);
        let mut total_fast = 0u64;
        for h in readers {
            let (f, _) = h.join().unwrap();
            total_fast += f;
        }
        assert!(total_fast > 0);

        // Final quiescent verification: fast path agrees 100% with the BTreeMap oracle.
        let g = table.read().unwrap();
        for i in 0..80usize {
            let at = 0x3000_0000 + i * 0x10000;
            let end = at + 0x4000;
            let ref_owned = g.range(..=at).next_back().is_some_and(|(_, v)| end <= v.0);
            let ref_tt = meeting(&g, at, end).any(|r| r.2 == Owner::Taken);
            let ref_it = g.range(..=at).next_back().is_some_and(|(_, v)| end <= v.0 && v.1 == Owner::Taken);
            assert_eq!(fast.query_owned(at, end).unwrap_or(ref_owned), ref_owned);
            assert_eq!(fast.query_touches_taken(at, end).unwrap_or(ref_tt), ref_tt);
            assert_eq!(fast.query_in_taken(at, end).unwrap_or(ref_it), ref_it);
        }
    }

    #[test]
    fn regions_seq_ranges_fuzz_oracle() {
        let mut next = rng(0x1357_9BDF_2468_ACE0);
        let gh_fast = SeqRanges::<16>::new();
        let er_fast = SeqRanges::<8>::new();

        for round in 0..300usize {
            let mut regions: Vec<Region> = Vec::new();
            let n = (next() % 24) as usize;
            for _ in 0..n {
                let base = (next() as usize % 64) * 0x1000;
                let len = (1 + (next() as usize % 12)) * 0x1000;
                let flags = if next() % 3 == 0 { GRAPHICS_HEAP } else { 0x183 };
                let protect = if next() % 4 == 0 { GPU_EXECUTE_READ | 4 } else { 4 };
                if let Some(r) = regions.iter_mut().find(|r| r.base == base && r.len == len) {
                    r.flags = flags;
                    r.protect = protect;
                } else {
                    regions.push(Region {
                        base,
                        len,
                        kind: 0,
                        flags,
                        protect,
                        counts: [const { AtomicU64::new(0) }; COUNTS],
                    });
                }
            }
            let gh_runs = compute_graphics_heap_runs(&regions);
            gh_fast.publish(Some(&gh_runs));
            let er_exact = compute_exec_read_exact(&regions);
            er_fast.publish(er_exact.as_deref());

            // Check graphics_heap() vector equality when inline.
            if let Some(fast_vec) = gh_fast.to_u64_vec() {
                let ref_vec: Vec<(u64, u64)> = gh_runs.iter().map(|&(a, b)| (a as u64, b as u64)).collect();
                assert_eq!(fast_vec, ref_vec, "graphics_heap vec mismatch round {round}");
            }

            for _ in 0..100 {
                let at = next() as usize % (76 * 0x1000);
                let len = if next() % 10 == 0 { 0 } else { next() as usize % 0x6000 };
                let end = at.saturating_add(len);

                // Oracle for in_graphics_heap(at, end)
                let ref_gh = {
                    let mut raw: Vec<(usize, usize)> =
                        regions.iter().filter(|r| r.flags == GRAPHICS_HEAP).map(|r| (r.base, r.len)).collect();
                    raw.sort_unstable();
                    let mut reached = at;
                    for (base, rlen) in raw {
                        if base <= reached && base + rlen > reached {
                            reached = base + rlen;
                        }
                    }
                    reached >= end
                };
                let fast_gh = if at >= end {
                    true
                } else {
                    gh_fast.contains_span(at, end).unwrap_or(ref_gh)
                };
                assert_eq!(fast_gh, ref_gh, "in_graphics_heap {at:#x}..{end:#x} round {round}");

                // Oracle for in_execute_read(at, len)
                let er_end = at.saturating_add(len.max(1));
                let ref_er = match smallest(&regions, at) {
                    None => false,
                    Some(holder) => {
                        holder.protect & GPU_EXECUTE_READ != 0
                            && er_end <= holder.base + holder.len
                            && !regions.iter().any(|r| r.base > at && r.base < er_end && r.len < holder.len)
                    }
                };
                if let Some(fast_er) = er_fast.contains_span(at, er_end) {
                    assert_eq!(fast_er, ref_er, "in_execute_read {at:#x}+{len:#x} round {round}");
                }
            }
        }
    }

    #[test]
    #[ignore = "release microbench"]
    fn bench_regions_lookups() {
        use std::hint::black_box;
        use std::time::Instant;

        const ITERS_1T: usize = 2_000_000;
        const ITERS_8T: usize = 1_000_000;

        // Build representative tables matching the title's live layout:
        // 1 WC heap (2 GiB), 3 coherent heaps, 1 alias pool (512 MiB), 12 taken WC buffers,
        // 2 merged graphics-heap runs, 1 execute-read transient pool.
        let wc_rw: Arc<RwLock<Vec<(usize, usize)>>> = Arc::new(RwLock::new(vec![(0x1_0000_0000, 0x8000_0000)]));
        let wc_lf: Arc<RangeSet<8>> = Arc::new(RangeSet::new());
        wc_lf.add(0x1_0000_0000, 0x8000_0000);

        let mut owned_map_raw: BTreeMap<usize, (usize, Owner)> = BTreeMap::new();
        let mut owned_table = OwnedTable::new();
        owned_map_raw.insert(0x2_0000_0000, (0x2_2000_0000, Owner::Pool));
        owned_table.insert(0x2_0000_0000, (0x2_2000_0000, Owner::Pool));
        owned_table.recompute_bounds();
        for i in 0..12usize {
            let s = 0x1_1000_0000 + i * 0x0100_0000;
            let e = s + 0x0010_0000;
            owned_map_raw.insert(s, (e, Owner::Taken));
            owned_table.insert_taken(s, e);
        }
        let owned_rw = Arc::new(RwLock::new(owned_map_raw));
        let owned_lf = Arc::new(OwnedFast::new());
        owned_lf.publish(&owned_table);

        let mut regions_raw = Vec::new();
        regions_raw.push(Region {
            base: 0x0C00_0000,
            len: 0x0400_0000,
            kind: 0,
            flags: GRAPHICS_HEAP,
            protect: 4,
            counts: [const { AtomicU64::new(0) }; COUNTS],
        });
        regions_raw.push(Region {
            base: 0x0CE9_0000,
            len: 0x01B0_0000,
            kind: 0,
            flags: GRAPHICS_HEAP,
            protect: GPU_EXECUTE_READ | 4,
            counts: [const { AtomicU64::new(0) }; COUNTS],
        });
        let gh_runs = compute_graphics_heap_runs(&regions_raw);
        let er_runs = compute_exec_read_exact(&regions_raw);
        let regions_rw = Arc::new(RwLock::new(regions_raw));
        let gh_lf = Arc::new(SeqRanges::<16>::new());
        gh_lf.publish(Some(&gh_runs));
        let er_lf = Arc::new(SeqRanges::<8>::new());
        er_lf.publish(er_runs.as_deref());

        let queries_mix: Arc<Vec<(usize, usize)>> = Arc::new(
            (0..1024usize)
                .map(|i| match i % 4 {
                    0 => (0x0D00_0000 + (i * 0x1000), 0x100),        // graphics heap / execute-read
                    1 => (0x1_1200_0000 + (i * 0x400), 0x100),       // inside WC heap + taken bbox
                    2 => (0x2_0100_0000 + (i * 0x1000), 0x100),      // inside alias pool
                    _ => (0x3_0000_0000 + (i * 0x1000), 0x100),      // outside all
                })
                .collect(),
        );

        fn run_bench<F: Fn(usize) -> u64 + Send + Sync + 'static>(
            name: &str,
            threads: usize,
            iters: usize,
            f: Arc<F>,
        ) -> f64 {
            let barrier = Arc::new(Barrier::new(threads));
            let t0 = Instant::now();
            if threads == 1 {
                let sum = f(iters);
                black_box(sum);
            } else {
                let mut hs = Vec::with_capacity(threads);
                for _ in 0..threads {
                    let b = Arc::clone(&barrier);
                    let f = Arc::clone(&f);
                    hs.push(std::thread::spawn(move || {
                        b.wait();
                        black_box(f(iters))
                    }));
                }
                for h in hs {
                    black_box(h.join().unwrap());
                }
            }
            let elapsed_ns = t0.elapsed().as_nanos() as f64;
            let ns_per_op = elapsed_ns / (iters as f64 * threads as f64);
            let wall_ns_per_iter = elapsed_ns / (iters as f64);
            println!("{name:<38} ({threads}T): {ns_per_op:6.2} ns/op-agg | {wall_ns_per_iter:6.2} ns/call-thread");
            wall_ns_per_iter
        }

        for (threads, iters) in [(1usize, ITERS_1T), (8usize, ITERS_8T)] {
            let q = Arc::clone(&queries_mix);
            let rw = Arc::clone(&wc_rw);
            let rw_wc = run_bench("in_wc_heap [RwLock]", threads, iters, Arc::new(move |n| {
                let mut acc = 0u64;
                for i in 0..n {
                    let (at, len) = q[i & 1023];
                    let end = at + len;
                    let hit = rw.read().unwrap().iter().any(|&(b, l)| b <= at && end <= b + l);
                    acc += u64::from(hit);
                }
                acc
            }));

            let q = Arc::clone(&queries_mix);
            let lf = Arc::clone(&wc_lf);
            let lf_wc = run_bench("in_wc_heap [RangeSet lock-free]", threads, iters, Arc::new(move |n| {
                let mut acc = 0u64;
                for i in 0..n {
                    let (at, len) = q[i & 1023];
                    acc += u64::from(lf.contains(at, len));
                }
                acc
            }));

            let q = Arc::clone(&queries_mix);
            let rw = Arc::clone(&owned_rw);
            let rw_own = run_bench("owned+touches_taken [RwLock]", threads, iters, Arc::new(move |n| {
                let mut acc = 0u64;
                for i in 0..n {
                    let (at, len) = q[i & 1023];
                    let end = at + len;
                    let g = rw.read().unwrap();
                    let a = g.range(..=at).next_back().is_some_and(|(_, v)| end <= v.0);
                    let b = meeting(&g, at, end).any(|r| r.2 == Owner::Taken);
                    acc += u64::from(a) + u64::from(b);
                }
                acc
            }));

            let q = Arc::clone(&queries_mix);
            let lf = Arc::clone(&owned_lf);
            let lf_own = run_bench("owned+touches_taken [OwnedFast]", threads, iters, Arc::new(move |n| {
                let mut acc = 0u64;
                for i in 0..n {
                    let (at, len) = q[i & 1023];
                    let end = at + len;
                    let a = lf.query_owned(at, end).unwrap();
                    let b = lf.query_touches_taken(at, end).unwrap();
                    acc += u64::from(a) + u64::from(b);
                }
                acc
            }));

            let q = Arc::clone(&queries_mix);
            let rw = Arc::clone(&regions_rw);
            let rw_er = run_bench("in_execute_read [RwLock]", threads, iters, Arc::new(move |n| {
                let mut acc = 0u64;
                for i in 0..n {
                    let (at, len) = q[i & 1023];
                    let end = at + len;
                    let g = rw.read().unwrap();
                    let hit = smallest(&g, at).is_some_and(|h| {
                        h.protect & GPU_EXECUTE_READ != 0
                            && end <= h.base + h.len
                            && !g.iter().any(|r| r.base > at && r.base < end && r.len < h.len)
                    });
                    acc += u64::from(hit);
                }
                acc
            }));

            let q = Arc::clone(&queries_mix);
            let lf = Arc::clone(&er_lf);
            let lf_er = run_bench("in_execute_read [SeqRanges]", threads, iters, Arc::new(move |n| {
                let mut acc = 0u64;
                for i in 0..n {
                    let (at, len) = q[i & 1023];
                    acc += u64::from(lf.contains_span(at, at + len).unwrap());
                }
                acc
            }));

            let q = Arc::clone(&queries_mix);
            let rw = Arc::clone(&regions_rw);
            let rw_gh = run_bench("in_graphics_heap [RwLock+Vec]", threads, iters, Arc::new(move |n| {
                let mut acc = 0u64;
                for i in 0..n {
                    let (at, len) = q[i & 1023];
                    let end = at + len;
                    let g = rw.read().unwrap();
                    let mut raw: Vec<(usize, usize)> = g
                        .iter()
                        .filter(|r| r.flags == GRAPHICS_HEAP)
                        .map(|r| (r.base, r.len))
                        .collect();
                    drop(g);
                    raw.sort_unstable();
                    let mut reached = at;
                    for (base, rlen) in raw {
                        if base <= reached && base + rlen > reached {
                            reached = base + rlen;
                        }
                    }
                    acc += u64::from(reached >= end);
                }
                acc
            }));

            let q = Arc::clone(&queries_mix);
            let lf = Arc::clone(&gh_lf);
            let lf_gh = run_bench("in_graphics_heap [SeqRanges]", threads, iters, Arc::new(move |n| {
                let mut acc = 0u64;
                for i in 0..n {
                    let (at, len) = q[i & 1023];
                    acc += u64::from(lf.contains_span(at, at + len).unwrap());
                }
                acc
            }));

            println!(
                "SPEEDUP ({threads}T): in_wc_heap={:.1}x | owned+touches_taken={:.1}x | in_execute_read={:.1}x | in_graphics_heap={:.1}x",
                rw_wc / lf_wc,
                rw_own / lf_own,
                rw_er / lf_er,
                rw_gh / lf_gh
            );
        }
    }
}
