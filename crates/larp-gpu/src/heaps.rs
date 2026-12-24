//! Host buffers cut from heaps of ours, for the buffers a frame makes and
//! lets go.
//!
//! A committed buffer is an allocation of the graphics kernel's on
//! Microsoft's runtime (`crate::made`): made and freed every frame by the
//! hundred, they keep the card at paging work. A placed buffer is a piece of
//! a heap that stays: making one maps nothing, and letting it go gives its
//! piece back for the next. vkd3d-proton cuts its buffers so by itself.
//!
//! A piece is whole multiples of 64 KiB, the alignment D3D12 places a
//! buffer on; it is given back when the host destroys the buffer, by a
//! private-data object of the buffer's that the host releases then (as
//! `crate::host`'s `Gone`). The layer lets a buffer go only once the
//! submissions that name it have finished (`crate::host::retire`, a list's
//! reset), so a piece is never taken again while the card may use it.
//!
//! What a piece holds when it is taken again is what the buffer before it
//! held: a committed buffer starts zeroed, a placed one does not. So only
//! buffers whose taker writes every byte it reads later are cut here: upload
//! memory the CPU fills, read-back buffers a copy fills, ray tracing's
//! structures, scratch, decoded inputs, instance arrays and compacted sizes
//! (zeroed by their maker), and a list's indirect arguments. Host copies of
//! title memory, which are read where nothing was written, stay committed
//! (the fed graphics heap's is placed over a heap of its own, new and
//! zeroed: `Host::uav_buffer_in_heap`).
//!
//! A piece may also be taken with no buffer in it ([`Tiles`]): the memory
//! that tiles of a reserved buffer are mapped to, ray tracing's structure
//! memory and positions' pool (`crate::sparse`), whose takers write every
//! byte before it is read too.
//!
//! **Heaps go back.** A piece is taken from the fullest heap that has room
//! for it, so that pieces gather in few heaps and the others empty. A heap
//! with every piece free is released, but for one spare of each kind kept
//! empty for the next buffers: made and let go every frame, they would
//! otherwise make and release a heap at the boundary, also while the card's
//! use is past the layer's target, where it stays on a small card. So
//! memory the reserved buffers give back is the card's again, but for one
//! heap. A heap's number stays its own while it lives (pieces name it); a released
//! one's number is taken by the next heap made. Releasing is safe once every
//! piece is free: a buffer's piece is given back when the host destroys the
//! buffer, and a [`Tiles`] only once no tile is mapped to it and no
//! submission may use it.
//!
//! **The lock.** `POOLS` protects the table of heaps and their free pieces.
//! The driver call that makes a heap is made with no lock held; the heap is
//! installed under the lock afterwards, its number looked for again there
//! ([`take`]). A heap is released after the lock is let go ([`put_back`]).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// A heap's size, and the largest buffer cut from one (larger ones are
/// committed, as before).
const HEAP: u64 = 128 << 20;
const MOST: u64 = 32 << 20;
/// What a buffer is placed on (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;

/// Where a buffer's memory is and how it is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    /// The card's memory; shaders may write it.
    Card = 0,
    /// Upload memory, mapped for writing.
    Upload = 1,
    /// Read-back memory.
    ReadBack = 2,
    /// System memory the CPU maps (write-back) and shaders read and write
    /// (`Host::shared_buffer`'s).
    Shared = 3,
}

impl Kind {
    /// Where its heaps lie, for `crate::hostmem`.
    fn place(self) -> crate::hostmem::Place {
        if self == Kind::Card { crate::hostmem::Place::Card } else { crate::hostmem::Place::Pc }
    }
}

struct Heap {
    heap: ID3D12Heap,
    /// Free pieces, none touching another.
    free: Free,
    /// Their bytes.
    free_bytes: u64,
    /// The heap's own size ([`heap_size`]).
    size: u64,
    /// The bytes taken of it by lane ([`Lane`]; counted with the lanes off too, for the fill
    /// line).
    by_lane: [u64; 4],
    /// When an upload heap last became empty ([`crate::host::now_ms`]), cleared when a piece of
    /// it is taken: read by the spares' trim of `LARP_UPLOAD_HEAP_RETAIN=1` ([`second`]).
    empty_since: Option<u64>,
}

impl Heap {
    fn empty(&self) -> bool {
        self.free_bytes == self.size
    }
}

/// The bytes of a heap of `kind` made this run: [`HEAP`], but for the
/// card's with `LARP_BUFFER_HEAP_MB=<16|32|64>` (off by default, read
/// once). A heap goes back to the system only when every piece of it is
/// free, and ray tracing's structures, which are most of what the card's
/// heaps hold, come and go one by one as the world streams: a tester's
/// RTX 5050 laptop (build 54) held 150 to 415 MB free in these heaps.
/// Smaller heaps empty sooner. A buffer larger than the heap is committed
/// on its own.
fn heap_size(kind: Kind) -> u64 {
    static CARD: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    if kind != Kind::Card {
        return HEAP;
    }
    *CARD.get_or_init(|| {
        let size = heap_size_from(std::env::var("LARP_BUFFER_HEAP_MB").ok().as_deref());
        if size != HEAP {
            tracing::info!(
                "placed-buffer heaps: the card's are {} MB each (LARP_BUFFER_HEAP_MB); a larger buffer is committed",
                size >> 20
            );
        }
        size
    })
}

/// [`heap_size`] of the card's for a value of `LARP_BUFFER_HEAP_MB`.
fn heap_size_from(value: Option<&str>) -> u64 {
    value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|mb| [16, 32, 64, 128].contains(mb))
        .map_or(HEAP, |mb| mb << 20)
}

/// What lies in a heap of the card's, with `LARP_HEAP_LANES=1` ([`lanes_on`]): each lane has
/// heaps of its own. Without the switch every piece of the card is in one set of heaps, as
/// before, whatever its lane.
///
/// A heap goes back to the system only when every piece of it is free. Ray tracing's
/// structure memory is mapped a tile (64 KiB) at a time, and its tiles live as long as the
/// structures that lie in them, which come and go one by one as the world streams; streamed
/// geometry's chunks (4 MiB) live as long as a piece lies on them; placed buffers (scratch,
/// instance arrays, decoded inputs, indirect arguments) as long as a list holds them. In one
/// set of heaps a single long-lived 64 KiB tile keeps a 128 MiB heap whole: a tester's RTX
/// 4070 Ti (build 53, 12-16) held 1.0 to 1.7 GB free in these heaps for most of a 98-minute
/// play, against 0.9 to 1.5 GB of pieces in them, and a 16 GB card 0.5 to 1.2 GB (build 49).
/// Apart, each lane's heaps fill with pieces of one lifetime and empty together, and the
/// lanes whose pieces may move ([`Lane::movable`]) can be compacted (`crate::sparse` `moves`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Lane {
    /// Placed buffers (`buffer`), and every piece of the card's with the lanes off.
    Buffers = 0,
    /// Chunks of streamed geometry's reserved buffers (`crate::pieces`, 4 MiB).
    Geometry = 1,
    /// Chunks of ray tracing's positions' pool (`crate::rt`, 64 KiB to 1 MiB).
    Positions = 2,
    /// Chunks of ray tracing's structure memory (64 KiB): acceleration structures' tiles.
    Structures = 3,
}

/// Every lane, in [`Lane`]'s order, with its name in the lines.
pub(crate) const LANES: [(Lane, &str); 4] = [
    (Lane::Buffers, "placed buffers"),
    (Lane::Geometry, "geometry chunks"),
    (Lane::Positions, "positions chunks"),
    (Lane::Structures, "structure tiles"),
];

impl Lane {
    /// Whether a piece of the lane may be moved to another heap while it is in use: a chunk of a
    /// reserved buffer whose tiles are mapped elsewhere after a copy of its bytes keeps its
    /// address. Not a placed buffer (its address is its heap's), nor a structure's tile:
    /// "mapping a tile into or out of an acceleration structure invalidates that tile's
    /// contents" (the ray-tracing specification).
    pub(crate) fn movable(self) -> bool {
        matches!(self, Lane::Geometry | Lane::Positions)
    }

    /// The bytes of a heap of the lane: a placed buffer's lane keeps the card's size
    /// ([`heap_size`]); chunks of 4 MiB go in heaps of 64 MiB, tiles in heaps of 32 MiB, so
    /// that a heap holds few lifetimes and empties sooner ([`lane_sizes`]: `LARP_HEAP_LANE_MB`).
    fn heap_size(self) -> u64 {
        match self {
            Lane::Buffers => heap_size(Kind::Card),
            lane => lane_sizes()[lane as usize - 1],
        }
    }
}

/// The heaps' bytes of the geometry, positions and structure lanes: 64, 32 and 32 MiB, or
/// `LARP_HEAP_LANE_MB=<g>,<p>,<s>` (each 8 to 128 and a power of two; geometry at least 8, as
/// its chunks are 4 MiB, and positions at least 2, as its chunks may be 1 MiB). Read once.
fn lane_sizes() -> [u64; 3] {
    static SIZES: std::sync::OnceLock<[u64; 3]> = std::sync::OnceLock::new();
    *SIZES.get_or_init(|| {
        let value = std::env::var("LARP_HEAP_LANE_MB").ok();
        let sizes = lane_sizes_from(value.as_deref());
        if value.is_some() {
            tracing::info!(
                "placed-buffer heaps: the lanes' heaps are {} MB (geometry), {} MB (positions), {} MB (structure tiles) \
                 (LARP_HEAP_LANE_MB)",
                sizes[0] >> 20,
                sizes[1] >> 20,
                sizes[2] >> 20
            );
        }
        sizes
    })
}

/// [`lane_sizes`] for a value of `LARP_HEAP_LANE_MB`: a part that is not a power of two from 8
/// to 128 MiB keeps its default.
fn lane_sizes_from(value: Option<&str>) -> [u64; 3] {
    let mut sizes = [64u64 << 20, 32 << 20, 32 << 20];
    for (i, part) in value.unwrap_or("").split(',').take(3).enumerate() {
        if let Ok(mb) = part.trim().parse::<u64>()
            && (8..=128).contains(&mb)
            && mb.is_power_of_two()
        {
            sizes[i] = mb << 20;
        }
    }
    sizes
}

/// `LARP_HEAP_LANES=1` (off by default, read once): the card's heaps are kept in lanes by what
/// lies in them ([`Lane`]). Said once when on.
pub(crate) fn lanes_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = lanes_from(std::env::var("LARP_HEAP_LANES").ok().as_deref());
        if on {
            tracing::info!(
                "placed-buffer heaps: the card's kept in lanes by what lies in them (LARP_HEAP_LANES=1): placed buffers \
                 in heaps of {} MB, geometry chunks in heaps of 64 MB, positions chunks and structure tiles in heaps of \
                 32 MB each",
                heap_size(Kind::Card) >> 20
            );
        }
        on
    })
}

/// [`lanes_on`] for a value of `LARP_HEAP_LANES`.
fn lanes_from(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// The place in `POOLS` of the heaps of `kind` for pieces of `lane`: a kind's own, but for the
/// card's lanes past the first with the lanes on ([`lanes_on`]).
fn pool_index(kind: Kind, lane: Lane) -> usize {
    if kind == Kind::Card && lane != Lane::Buffers && lanes_on() { KINDS + lane as usize - 1 } else { kind as usize }
}

/// The kinds of heap (`Kind`), and the places in `POOLS`: one a kind and three more for the
/// card's lanes.
const KINDS: usize = 4;
const POOL_COUNT: usize = KINDS + 3;

/// The kind of the heaps at `index` of `POOLS`.
fn kind_of(index: usize) -> Kind {
    match index {
        1 => Kind::Upload,
        2 => Kind::ReadBack,
        3 => Kind::Shared,
        _ => Kind::Card,
    }
}

/// The lane of the heaps at `index` of `POOLS` (the card's first for every other kind).
fn lane_of(index: usize) -> Lane {
    match index {
        4 => Lane::Geometry,
        5 => Lane::Positions,
        6 => Lane::Structures,
        _ => Lane::Buffers,
    }
}

/// The bytes of a heap at `index` of `POOLS`.
fn size_of_index(index: usize) -> u64 {
    if index >= KINDS { lane_of(index).heap_size() } else { heap_size(kind_of(index)) }
}

/// Whether a heap made from now on keeps its free pieces as a bitmap of
/// pages ([`PageBits`]) and not as a map (`LARP_HEAP_FREE_BITMAP=1`, read
/// once, off by default). Either form gives every piece the same offset.
fn free_bitmap() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_HEAP_FREE_BITMAP").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("placed-buffer heaps: free pieces kept as a bitmap of pages (LARP_HEAP_FREE_BITMAP=1)");
        }
        on
    })
}

/// A heap's free pieces, in one of two forms that answer alike: for the same
/// pieces taken and given back, [`Free::fit`] names the same offset.
enum Free {
    /// Offset to length, none touching another (the form of every build so
    /// far).
    Map(BTreeMap<u64, u64>),
    /// A bit a page (`LARP_HEAP_FREE_BITMAP=1`).
    Bits(Box<PageBits>),
}

impl Free {
    /// A new heap's, all free but its first `len` bytes.
    fn whole_but(bits: bool, size: u64, len: u64) -> Self {
        if bits {
            let mut pages = Box::new(PageBits::whole());
            // Pages past a heap smaller than [`HEAP`] are never free.
            pages.set(PageBits::pages(size), PAGES - PageBits::pages(size), false);
            pages.set(0, PageBits::pages(len), false);
            return Self::Bits(pages);
        }
        let mut free = BTreeMap::new();
        if size > len {
            free.insert(len, size - len);
        }
        Self::Map(free)
    }

    /// Where the lowest free piece of at least `len` bytes starts.
    fn fit(&self, len: u64) -> Option<u64> {
        match self {
            Self::Map(free) => free.iter().find(|&(_, &n)| n >= len).map(|(&at, _)| at),
            Self::Bits(pages) => pages.fit(PageBits::pages(len)).map(|page| page as u64 * STEP),
        }
    }

    /// How many whole pieces of `most` bytes its free pieces hold, counted up to `want` at most
    /// (`LARP_HEAP_GROW_ONE`'s look at the upload heaps' room, [`needs_room`]).
    fn chunks(&self, most: u64, want: u64) -> u64 {
        let mut n = 0;
        match self {
            Self::Map(free) => {
                for &len in free.values() {
                    n += len / most;
                    if n >= want {
                        break;
                    }
                }
            }
            Self::Bits(pages) => {
                let per = PageBits::pages(most).max(1);
                let mut at = 0;
                while n < want
                    && let Some(start) = pages.next_free(at)
                {
                    let end = pages.next_taken(start);
                    n += ((end - start) / per) as u64;
                    at = end;
                }
            }
        }
        n.min(want)
    }

    /// Takes `len` bytes at `at`, the start of a free piece that long
    /// ([`Free::fit`]'s answer).
    fn cut(&mut self, at: u64, len: u64) {
        match self {
            Self::Map(free) => {
                if let Some(n) = free.remove(&at)
                    && n > len
                {
                    free.insert(at + len, n - len);
                }
            }
            Self::Bits(pages) => pages.set((at / STEP) as usize, PageBits::pages(len), false),
        }
    }

    /// `len` bytes at `at` free again, joined with the free pieces beside
    /// them.
    fn put(&mut self, mut at: u64, mut len: u64) {
        match self {
            Self::Map(free) => {
                if let Some((&before, &n)) = free.range(..at).next_back()
                    && before + n == at
                {
                    free.remove(&before);
                    at = before;
                    len += n;
                }
                if let Some(&n) = free.get(&(at + len)) {
                    free.remove(&(at + len));
                    len += n;
                }
                free.insert(at, len);
            }
            Self::Bits(pages) => pages.set((at / STEP) as usize, PageBits::pages(len), true),
        }
    }
}

/// Pages of [`STEP`] bytes in a heap (every piece is whole pages and starts
/// on one: [`buffer`] and [`tiles`] hand out nothing finer), and the words
/// their bits fill.
const PAGES: usize = (HEAP / STEP) as usize;
const WORDS: usize = PAGES / 64;
const _: () = assert!(HEAP.is_multiple_of(STEP) && PAGES.is_multiple_of(64) && WORDS <= 32);

/// A heap's free pages as bits (set: free), with two summaries a word wide:
/// the words with a free page and the words all free. Finding room is a few
/// word operations per word of 64 pages whatever the number of free pieces;
/// freeing sets bits, and pieces beside each other are joined by that alone.
struct PageBits {
    words: [u64; WORDS],
    /// Bit `i`: `words[i]` has a free page.
    any: u32,
    /// Bit `i`: `words[i]` is all free.
    all: u32,
}

impl PageBits {
    fn whole() -> Self {
        Self { words: [!0; WORDS], any: Self::EVERY as u32, all: Self::EVERY as u32 }
    }

    /// A summary with a bit for every word.
    const EVERY: u64 = (1 << WORDS) - 1;

    /// The pages `len` bytes take.
    fn pages(len: u64) -> usize {
        len.div_ceil(STEP) as usize
    }

    /// The first page of the lowest run of `n` free pages.
    fn fit(&self, n: usize) -> Option<usize> {
        if n > PAGES {
            return None;
        }
        if n <= 64 {
            // A run this short that starts in a word ends in it or in the
            // next: both as one number, whose bit `b` is left set where
            // pages `b .. b + n` are free (a run of `run` and one `k <= run`
            // further on make a run of `run + k`).
            let mut left = self.any;
            while left != 0 {
                let i = left.trailing_zeros() as usize;
                left &= left - 1;
                let next = if i + 1 < WORDS { self.words[i + 1] } else { 0 };
                let mut starts = u128::from(self.words[i]) | u128::from(next) << 64;
                let mut run = 1;
                while run < n {
                    let k = run.min(n - run);
                    starts &= starts >> k;
                    run += k;
                }
                let starts = starts as u64;
                if starts != 0 {
                    return Some(i * 64 + starts.trailing_zeros() as usize);
                }
            }
            return None;
        }
        // Longer: run by run, the summaries stepping over words with no free
        // page and words all free.
        let mut at = 0;
        while let Some(start) = self.next_free(at) {
            let end = self.next_taken(start);
            if end - start >= n {
                return Some(start);
            }
            at = end;
        }
        None
    }

    /// The first free page at or after `at`.
    fn next_free(&self, at: usize) -> Option<usize> {
        if at >= PAGES {
            return None;
        }
        let i = at / 64;
        let here = self.words[i] & (!0 << (at % 64));
        if here != 0 {
            return Some(i * 64 + here.trailing_zeros() as usize);
        }
        let later = u64::from(self.any) >> (i + 1) << (i + 1);
        if later == 0 {
            return None;
        }
        let j = later.trailing_zeros() as usize;
        Some(j * 64 + self.words[j].trailing_zeros() as usize)
    }

    /// The first taken page at or after `at`, or [`PAGES`].
    fn next_taken(&self, at: usize) -> usize {
        if at >= PAGES {
            return PAGES;
        }
        let i = at / 64;
        let here = !self.words[i] & (!0 << (at % 64));
        if here != 0 {
            return i * 64 + here.trailing_zeros() as usize;
        }
        let later = (!u64::from(self.all) & Self::EVERY) >> (i + 1) << (i + 1);
        if later == 0 {
            return PAGES;
        }
        let j = later.trailing_zeros() as usize;
        j * 64 + (!self.words[j]).trailing_zeros() as usize
    }

    /// Marks `n` pages from `at` free or taken.
    fn set(&mut self, at: usize, n: usize, free: bool) {
        let end = (at + n).min(PAGES);
        let mut page = at;
        while page < end {
            let i = page / 64;
            let upto = end.min((i + 1) * 64);
            let mask = (!0u64 >> (64 - (upto - page))) << (page % 64);
            debug_assert!(if free { self.words[i] & mask == 0 } else { self.words[i] & mask == mask });
            if free {
                self.words[i] |= mask;
            } else {
                self.words[i] &= !mask;
            }
            let bit = 1u32 << i;
            self.any = if self.words[i] != 0 { self.any | bit } else { self.any & !bit };
            self.all = if self.words[i] == !0 { self.all | bit } else { self.all & !bit };
            page = upto;
        }
    }
}

/// How long heap creation of a kind pauses after it ran out of memory,
/// for the pressure to ease before another 128 MiB is asked for.
const HEAP_RETRY_DELAY: Duration = Duration::from_secs(1);

/// Whether heaps of a kind may be made (larp #4620). Out of memory pauses
/// creation for [`HEAP_RETRY_DELAY`], after which one creation at a time is
/// tried until one succeeds; any other failure refuses creation for good,
/// as every failure did before. Each pause starts a new epoch: a creation
/// begun in an older one cannot move the deadline or reopen creation,
/// whichever order the outstanding ones finish in.
enum HeapCreation {
    Ready(u64),
    Cooling(u64, Instant),
    Retrying(u64),
    Refused,
}

#[derive(Debug, PartialEq, Eq)]
enum CreationNotice {
    OutOfMemory,
    Refused,
}

/// `HRESULT_FROM_WIN32(ERROR_NOT_ENOUGH_MEMORY)` and `HRESULT_FROM_WIN32(ERROR_COMMITMENT_LIMIT)`: the refusals of
/// Windows' commit limit, which a heap creation can meet with a full page file.
const HR_NOT_ENOUGH_MEMORY: i32 = 0x8007_0008_u32 as i32;
const HR_COMMITMENT_LIMIT: i32 = 0x8007_05AF_u32 as i32;

/// `LARP_COMMIT_GIVE_BACK=1` (off by default): a heap creation refused for the commit limit
/// (`ERROR_NOT_ENOUGH_MEMORY`, `ERROR_COMMITMENT_LIMIT`) is treated as `E_OUTOFMEMORY` is: creation of that kind
/// pauses and then admits one retry, where any other HRESULT marks the kind refused for the whole run. Only the
/// classification of recompdev/tequila b96613af87 (larp-more-better v0.7.0, GPL-3.0-or-later) is taken; its
/// synchronous reclaim pass before the retry is not.
fn commit_give_back() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_COMMIT_GIVE_BACK").is_ok_and(|v| v.trim() == "1"))
}

/// Whether `error` is a refusal for want of memory, which pauses creation (see [`commit_give_back`]).
fn is_memory_refusal(error: HRESULT) -> bool {
    error == HRESULT(crate::object::E_OUTOFMEMORY)
        || (commit_give_back() && matches!(error.0, HR_NOT_ENOUGH_MEMORY | HR_COMMITMENT_LIMIT))
}

impl HeapCreation {
    /// The epoch of a creation that may start now, if one may; one retry
    /// is opened once the pause is over. Under the pool lock.
    fn begin(&mut self, now: impl FnOnce() -> Instant) -> Option<u64> {
        match *self {
            Self::Ready(epoch) => Some(epoch),
            Self::Cooling(epoch, until) if now() >= until => {
                *self = Self::Retrying(epoch);
                Some(epoch)
            }
            _ => None,
        }
    }

    /// A creation of epoch `attempt` failed with `error`: what to say, if
    /// anything (each pause and the refusal are said once).
    fn failed(&mut self, attempt: u64, error: Option<HRESULT>, now: impl FnOnce() -> Instant) -> Option<CreationNotice> {
        if matches!(self, Self::Refused) {
            return None;
        }
        if !error.is_some_and(is_memory_refusal) {
            *self = Self::Refused;
            return Some(CreationNotice::Refused);
        }
        let notice = match *self {
            Self::Ready(epoch) if epoch == attempt => Some(CreationNotice::OutOfMemory),
            Self::Retrying(epoch) if epoch == attempt => None,
            _ => return None,
        };
        *self = Self::Cooling(attempt.wrapping_add(1), now() + HEAP_RETRY_DELAY);
        notice
    }

    /// A creation of epoch `attempt` succeeded: whether it was the retry
    /// that reopens creation.
    fn succeeded(&mut self, attempt: u64) -> bool {
        if matches!(*self, Self::Retrying(epoch) if epoch == attempt) {
            *self = Self::Ready(attempt);
            true
        } else {
            false
        }
    }
}

struct Pool {
    /// By number; `None`: released, the number free for the next heap made.
    heaps: Vec<Option<Heap>>,
    creation: HeapCreation,
}
// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Pool {}

static POOLS: Mutex<[Pool; POOL_COUNT]> =
    Mutex::new([const { Pool { heaps: Vec::new(), creation: HeapCreation::Ready(0) } }; POOL_COUNT]);

/// Buffers placed, buffers given back, pieces lost (a buffer that took no
/// private data), heaps released.
static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn pools() -> std::sync::MutexGuard<'static, [Pool; POOL_COUNT]> {
    POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

/// A piece of `len` bytes of a heap of `kind`: the heap, its number and the
/// offset. Taken from the fullest heap with a free piece that long (module
/// comment, "Heaps go back"), first fit within it; a heap is made when none
/// has room.
///
/// `POOLS` protects the table only: the heap is made with no lock held, so
/// that a creation (a driver call of 128 MiB) never holds up the buffers the
/// host gives back ([`put_back`]) or another take that finds room. The made
/// heap is then installed under the lock, in a free number looked for again
/// (one may have been released meanwhile), with its first piece cut from it.
/// A heap is in `POOLS` only once installed, so nothing cuts from it or
/// releases it before. Two takes short of room at once make a heap each; one
/// that empties goes by the rule for empty heaps, as any other. Out of memory
/// pauses creation of that kind and then admits one retry at a time
/// ([`HeapCreation`]); a piece freed meanwhile is taken as ever.
///
/// `index` is the place of the heaps in `POOLS` ([`pool_index`]). With `avoid`, never that
/// heap, and no heap is made: a piece for a move out of `avoid` (`crate::sparse` `moves`).
#[track_caller]
fn take(device: &ID3D12Device, index: usize, lane: Lane, len: u64, avoid: Option<usize>) -> Option<(ID3D12Heap, usize, u64)> {
    if len > size_of_index(index) {
        return None;
    }
    if avoid.is_none() && heap_grow_one() {
        return take_growing_one(device, index, lane, len);
    }
    take_or_make(device, index, lane, len, avoid)
}

/// A piece of `len` bytes cut from the fullest heap at `index` that has room (module comment,
/// "Heaps go back"), never `avoid`; `None` when none has. Under the pools' lock.
fn cut_in(pool: &mut Pool, lane: Lane, len: u64, avoid: Option<usize>) -> Option<(ID3D12Heap, usize, u64)> {
    let fullest = pool
        .heaps
        .iter()
        .enumerate()
        .filter(|&(i, _)| Some(i) != avoid)
        .filter_map(|(i, h)| {
            let h = h.as_ref()?;
            let at = h.free.fit(len)?;
            Some((h.free_bytes, i, at))
        })
        .min_by_key(|&(free, ..)| free);
    let (_, i, at) = fullest?;
    let h = pool.heaps[i].as_mut()?;
    h.free.cut(at, len);
    h.free_bytes -= len;
    h.by_lane[lane as usize] += len;
    h.empty_since = None;
    Some((h.heap.clone(), i, at))
}

/// [`take`] as before the port: a piece cut where a heap has room, else a heap made for it (two
/// takes short of room at once make a heap each).
#[track_caller]
fn take_or_make(device: &ID3D12Device, index: usize, lane: Lane, len: u64, avoid: Option<usize>) -> Option<(ID3D12Heap, usize, u64)> {
    let size = size_of_index(index);
    if len > size {
        return None;
    }
    let attempt = {
        let mut pools = pools();
        let pool = &mut pools[index];
        if let Some(hit) = cut_in(pool, lane, len, avoid) {
            return Some(hit);
        }
        if avoid.is_some() {
            return None;
        }
        pool.creation.begin(Instant::now)?
    };
    make_heap(device, index, lane, len, attempt)
}

/// Makes a heap at `index` with its first `len` bytes cut for `lane`, and installs it: the heap,
/// its number and 0. With `len` 0 a whole spare is installed (`LARP_HEAP_GROW_ONE`'s upload heap
/// made ahead), whose failure changes nothing of the kind's creation state: a speculative heap
/// must never keep the buffers that need one from having one.
#[track_caller]
fn make_heap(device: &ID3D12Device, index: usize, lane: Lane, len: u64, attempt: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let kind = kind_of(index);
    let size = size_of_index(index);
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: size,
        Properties: match kind {
            Kind::Card => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Kind::Upload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Kind::ReadBack => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            Kind::Shared => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let began = low_ram_test().then(Instant::now);
    let made = unsafe { device.CreateHeap(&desc, &mut heap) };
    if let Some(began) = began.filter(|_| matches!(kind, Kind::Upload)) {
        tracing::info!(mb = size >> 20, ms = began.elapsed().as_secs_f32() * 1000.0, needed = len != 0, "LARP_LOW_RAM_TEST: upload heap made");
    }
    let Some(heap) = made.as_ref().ok().and(heap) else {
        // Before the pools' lock: it may end the run.
        if let Err(e) = &made
            && crate::host::creation_lost(e, "a heap of placed buffers' creation")
        {
            return None;
        }
        if len == 0 {
            return None;
        }
        let error = made.err().map(|e| e.code());
        let notice = pools()[index].creation.failed(attempt, error, Instant::now);
        match notice {
            Some(CreationNotice::OutOfMemory) => tracing::warn!(
                kind = kind as usize,
                pause = ?HEAP_RETRY_DELAY,
                "out of memory making a heap for placed buffers: buffers of this kind are committed until a retry after the pause makes one"
            ),
            Some(CreationNotice::Refused) => tracing::warn!(
                kind = kind as usize,
                ?error,
                "no heap for placed buffers: buffers of this kind are committed from now on"
            ),
            None => (),
        }
        return None;
    };
    crate::made::at("heap of placed buffers", size);
    crate::hostmem::heap_of_pieces(kind.place(), size);
    crate::residency::set_heap(
        device,
        &heap,
        if kind == Kind::Card { crate::residency::Priority::Critical } else { crate::residency::Priority::Low },
    );
    crate::host::name(&heap, || "a heap of placed buffers".into());
    let mut by_lane = [0; 4];
    by_lane[lane as usize] = len;
    let made = Heap {
        heap: heap.clone(),
        free: Free::whole_but(free_bitmap(), size, len),
        free_bytes: size - len,
        size,
        by_lane,
        empty_since: (len == 0).then(crate::host::now_ms),
    };
    let mut pools = pools();
    let pool = &mut pools[index];
    let number = match pool.heaps.iter().position(Option::is_none) {
        Some(i) => {
            pool.heaps[i] = Some(made);
            i
        }
        None => {
            pool.heaps.push(Some(made));
            pool.heaps.len() - 1
        }
    };
    let recovered = pool.creation.succeeded(attempt);
    drop(pools);
    if recovered {
        tracing::info!(kind = kind as usize, "heaps for placed buffers are made again after running out of memory");
    }
    Some((heap, number, 0))
}

/// `LARP_HEAP_GROW_ONE=1` (off by default; port of VODKA 0.8.1's, on there): one thread at a time
/// makes a heap of a kind, and the others short of room wait for it and take a piece of the heap
/// made (each made one of its own before: a load's burst of misses made a 128 MiB heap per
/// thread, each creation holding the driver's lock the others wait for, and the extra heaps went
/// back empty); the upload heaps' next one is made ahead on a thread of its own when their room
/// runs low ([`request_growth`]), so the translator thread short of room does not wait for the
/// driver.
fn heap_grow_one() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::vodka_opt_in(&ON, "LARP_HEAP_GROW_ONE", "one heap creation per kind at a time, upload heaps ahead")
}

/// [`heap_grow_one`]'s gates: one a place in `POOLS`, and the upload heaps', which a waiter leaves
/// after [`UPLOAD_WAIT`] for a committed buffer, and which the thread that makes upload heaps
/// ahead shares.
static GROWTH: [Mutex<()>; POOL_COUNT] = [const { Mutex::new(()) }; POOL_COUNT];
static UPLOAD_GROWTH: crate::refill::Refill = crate::refill::Refill::new();
const UPLOAD_WAIT: Duration = Duration::from_secs(2);

/// [`take`] with [`heap_grow_one`].
#[track_caller]
fn take_growing_one(device: &ID3D12Device, index: usize, lane: Lane, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let upload = kind_of(index) == Kind::Upload;
    let size = size_of_index(index);
    let (hit, low) = {
        let mut pools = pools();
        let pool = &mut pools[index];
        let hit = cut_in(pool, lane, len, None);
        let low = upload && hit.is_some() && needs_room(pool);
        (hit, low)
    };
    let mut ahead = low;
    let piece = match hit {
        Some(hit) => Some(hit),
        None if upload => {
            let permit = UPLOAD_GROWTH.begin(UPLOAD_WAIT);
            // Looked at again even after a timeout: a piece may have come back.
            let again = {
                let mut pools = pools();
                cut_in(&mut pools[index], lane, len, None)
            };
            match again {
                Some(hit) => Some(hit),
                None => {
                    // A timeout, or this thread making one already: committed, as at a refusal.
                    let _permit = permit?;
                    let made = take_or_make(device, index, lane, len, None);
                    ahead = made.is_some() && size - len < 2 * MOST;
                    made
                }
            }
        }
        None => {
            let _gate = GROWTH[index].lock().unwrap_or_else(|e| e.into_inner());
            // Looked at again under the gate: the heap another thread made has room.
            take_or_make(device, index, lane, len, None)
        }
    };
    if upload && ahead && piece.is_some() && upload_growth_allowed() {
        request_growth(device, index);
    }
    piece
}

/// Whether the upload heaps at `index` have fewer than two free pieces of [`MOST`] (VODKA: any size
/// of take sets the next heap going, so that small list scratch pieces cannot drain them and have a
/// translator thread make a 128 MiB heap). Under the pools' lock.
fn needs_room(pool: &Pool) -> bool {
    if !matches!(pool.creation, HeapCreation::Ready(_)) {
        return false;
    }
    let mut chunks = 0;
    for h in pool.heaps.iter().flatten() {
        if h.free_bytes < MOST {
            continue;
        }
        chunks += h.free.chunks(MOST, 2 - chunks);
        if chunks >= 2 {
            return false;
        }
    }
    true
}

/// Asks the thread that makes upload heaps ahead (`larp-upload-heaps`, started at the first ask)
/// for a whole spare at `index`, unless it has an ask already.
fn request_growth(device: &ID3D12Device, index: usize) {
    use std::sync::{OnceLock, mpsc};
    static WORKER: OnceLock<Option<mpsc::SyncSender<()>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        let device = device.clone();
        let work = move || {
            while rx.recv().is_ok() {
                let Some(_growth) = UPLOAD_GROWTH.begin(UPLOAD_WAIT) else { continue };
                let attempt = {
                    let mut pools = pools();
                    let pool = &mut pools[index];
                    if !needs_room(pool) || !upload_growth_allowed() {
                        continue;
                    }
                    let Some(attempt) = pool.creation.begin(Instant::now) else { continue };
                    attempt
                };
                if make_heap(&device, index, Lane::Buffers, 0, attempt).is_some() {
                    AHEAD.fetch_add(1, Ordering::Relaxed);
                }
            }
        };
        std::thread::Builder::new().name("larp-upload-heaps".into()).spawn(work).ok().map(|_| tx)
    });
    if let Some(tx) = worker {
        let _ = tx.try_send(());
    }
}

/// Upload heaps made ahead ([`request_growth`]).
static AHEAD: AtomicU64 = AtomicU64::new(0);

/// `LARP_UPLOAD_HEAP_RETAIN=1` (off by default; port of VODKA 0.8.1's, on there): the empty upload
/// heaps kept ([`upload_spares`]) are a bounded reserve: once a second ([`second`]) one empty for
/// [`UPLOAD_IDLE_MS`] is let go while more than two are empty, and with little RAM left (commit or
/// physical under 2 GiB, 3 to leave that state) at most one is kept (none under 1 GiB), as none
/// is while the PC memory the card shares is three quarters used. Before: every one of them kept
/// for the run, up to 1 GiB, whatever the PC had left.
fn upload_heap_retain() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::vodka_opt_in(&ON, "LARP_UPLOAD_HEAP_RETAIN", "bounded upload heap reserve")
}

/// `LARP_UPLOAD_KEEP_LAST=1` (with [`upload_heap_retain`]): with little of the PC's memory left the
/// last empty upload heaps stay (two, one under 1 GiB), the heap a thread will be short of is made
/// ahead as at other times, and a heap let go is released off the presenting thread. Before, the
/// one spare went after 10 s without a use and was made again at the next streamed texture, on the
/// thread that needed it: 128 MiB of new pages, when they are hardest to get. The owner's session
/// of 12-23 (490 to 2,000 MB free for six minutes): six frames of 41 to 129 ms (median 78) in which
/// one was made, seven of 41 to 57 in which one was let go.
fn upload_keep_last() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::vodka_opt_in(&ON, "LARP_UPLOAD_KEEP_LAST", "the last empty upload heaps stay when the PC's memory is short")
}

/// `LARP_LOW_RAM_TEST=1`, a test's: the PC counts as short of memory (1.5 GiB left).
fn low_ram_test() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_LOW_RAM_TEST").is_ok_and(|v| v.trim() == "1"))
}

/// How long an empty upload heap waits before [`second`] lets it go.
const UPLOAD_IDLE_MS: u64 = 10_000;
/// The upload spares kept now with [`upload_heap_retain`] (`usize::MAX`: [`upload_spares`]), and
/// whether the PC's memory was low at the last look ([`second`]).
static UPLOAD_SPARES_NOW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);
static LOW_RAM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether an upload heap may be made ahead: not while the PC's memory is low ([`second`]).
fn upload_growth_allowed() -> bool {
    (!LOW_RAM.load(Ordering::Relaxed) || upload_keep_last()) && UPLOAD_SPARES_NOW.load(Ordering::Relaxed) != 0
}

/// [`ram_headroom`] for a log line: a device removal can be Windows refusing the graphics kernel
/// memory (the removals of 12-11 to 12-19).
pub(crate) fn memory_note() -> String {
    ram_headroom().map_or_else(
        || "Windows' memory: not known".to_owned(),
        |(commit, free)| format!("Windows' memory: {} MB free, {} MB left to commit", free >> 20, commit >> 20),
    )
}

/// Windows' commit left and physical memory available, in bytes.
fn ram_headroom() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data; the length set as the call asks.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a structure of ours.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some((m.ullAvailPageFile, m.ullAvailPhys))
}

/// Whether the PC's memory is low: the least of commit and physical left under 2 GiB, or under
/// 3 GiB once low (VODKA, adapted from JamesCicada's #1675). A failed look keeps the last answer.
fn ram_pressure(previous: bool, headroom: Option<(u64, u64)>) -> bool {
    let Some((commit, physical)) = headroom else { return previous };
    commit.min(physical) < if previous { 3 << 30 } else { 2 << 30 }
}

/// The upload spares to keep: `full` unless the shared memory group is three quarters used (none)
/// or the PC's memory is low (one while 1 GiB is left, else none; a failed look keeps at most one).
fn upload_spares_under(full: usize, ram: bool, headroom: Option<(u64, u64)>, video: Option<[u64; 4]>, previous: usize) -> usize {
    if video.is_some_and(|[_, _, budget, used]| budget > 0 && used > budget / 4 * 3) {
        return 0;
    }
    if !ram {
        return full;
    }
    headroom.map_or(previous.min(1), |(commit, physical)| usize::from(commit.min(physical) >= 1 << 30))
}

/// [`upload_spares_under`] with [`upload_keep_last`]: short of memory, two stay while 1 GiB is left,
/// else one; none still while the shared memory group is three quarters used.
fn upload_spares_kept(full: usize, ram: bool, headroom: Option<(u64, u64)>, video: Option<[u64; 4]>, previous: usize) -> usize {
    match upload_spares_under(full, ram, headroom, video, previous) {
        n if !ram || video.is_some_and(|[_, _, budget, used]| budget > 0 && used > budget / 4 * 3) => n,
        _ => headroom.map_or(previous.clamp(1, 2), |(commit, physical)| if commit.min(physical) >= 1 << 30 { 2 } else { 1 }).min(full),
    }
}

/// [`trim_upload`] with [`upload_keep_last`]: past the spares kept (two at most) and idle for
/// [`UPLOAD_IDLE_MS`]; every one with none kept.
fn trim_upload_kept(empty: usize, since: Option<u64>, now: u64, limit: usize) -> bool {
    limit == 0 || (empty > limit.min(2) && since.is_some_and(|t| now.saturating_sub(t) >= UPLOAD_IDLE_MS))
}

/// Whether an empty upload heap is let go now: every one with no spare kept; with one kept, all
/// but the newest unless idle; else only past two empty and idle for [`UPLOAD_IDLE_MS`].
fn trim_upload(empty: usize, since: Option<u64>, now: u64, limit: usize, newest: bool) -> bool {
    match limit {
        0 => true,
        1 => !newest || since.is_none_or(|t| now.saturating_sub(t) >= UPLOAD_IDLE_MS),
        _ => empty > 2 && since.is_some_and(|t| now.saturating_sub(t) >= UPLOAD_IDLE_MS),
    }
}

/// Once a second (`crate::host`'s second line): with [`heap_grow_one`] or [`upload_heap_retain`]
/// the PC's memory is looked at; with the latter the upload spares are trimmed, one cold one a
/// second, all past the limit under pressure.
pub(crate) fn second() {
    let retain = upload_heap_retain();
    if !retain && !heap_grow_one() {
        return;
    }
    let headroom = if low_ram_test() { Some((3 << 29, 3 << 29)) } else { ram_headroom() };
    let ram = ram_pressure(LOW_RAM.load(Ordering::Relaxed), headroom);
    LOW_RAM.store(ram, Ordering::Relaxed);
    if !retain {
        return;
    }
    let full = upload_spares();
    let video = crate::host::host().and_then(|h| h.video_memory());
    let previous = UPLOAD_SPARES_NOW.load(Ordering::Relaxed).min(full);
    let keep = upload_keep_last();
    let limit = if keep { upload_spares_kept(full, ram, headroom, video, previous) } else { upload_spares_under(full, ram, headroom, video, previous) };
    UPLOAD_SPARES_NOW.store(limit, Ordering::Relaxed);
    // One a second, but with none to keep all at once (as before under any pressure).
    let pressure = if keep { limit == 0 } else { limit < full };
    let now = crate::host::now_ms();
    let index = pool_index(Kind::Upload, Lane::Buffers);
    let mut retired = Vec::new();
    {
        let mut pools = pools();
        let pool = &mut pools[index];
        let empties: Vec<(usize, Option<u64>)> =
            pool.heaps.iter().enumerate().filter_map(|(i, h)| h.as_ref().filter(|h| h.empty()).map(|h| (i, h.empty_since))).collect();
        let empty = empties.len();
        let newest = empties.iter().max_by_key(|&&(_, since)| since).map(|&(i, _)| i);
        for &(i, since) in &empties {
            let go = if keep { trim_upload_kept(empty, since, now, limit) } else { trim_upload(empty, since, now, limit, newest == Some(i)) };
            if go {
                if let Some(heap) = pool.heaps[i].take() {
                    retired.push(heap);
                }
                if !pressure {
                    break;
                }
            }
        }
    }
    let gone = retired.len();
    let began = Instant::now();
    for h in retired {
        release_heap(Kind::Upload, h);
    }
    if gone != 0 && low_ram_test() {
        tracing::info!(gone, ms = began.elapsed().as_secs_f32() * 1000.0, limit, "LARP_LOW_RAM_TEST: upload heaps let go");
    }
}

/// A heap let go (`put_back`, [`second`]), after the pools' lock: counted, then released here or,
/// with `LARP_HEAP_RELEASE_BG=1`, on a thread of its own ([`retire_heaps`]).
fn release_heap(kind: Kind, h: Heap) {
    crate::hostmem::heap_of_pieces_gone(kind.place(), h.size);
    COUNT[3].fetch_add(1, Ordering::Relaxed);
    retire_heaps(h);
}

/// `LARP_HEAP_RELEASE_BG=1` (off by default; VODKA 0.8.1 does it always): an empty heap let go is
/// released by a thread of its own at below-normal priority, not by the thread that gave its last
/// piece back: the graphics kernel's destruction of a 128 MiB heap can hold that thread (a list
/// translator, the title's render thread) for tens of milliseconds. Only while there is room: at
/// most [`MAX_DEFERRED_BYTES`] waiting, not while the PC's memory is low or the card is past its
/// target, else released here as before.
fn release_bg() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::vodka_opt_in(&ON, "LARP_HEAP_RELEASE_BG", "empty placed-buffer heaps released by a thread of their own")
}

/// The most bytes of heaps waiting for [`retire_heaps`]' thread.
const MAX_DEFERRED_BYTES: u64 = 256 << 20;
/// The bytes of heaps waiting for it.
static DEFERRED_BYTES: AtomicU64 = AtomicU64::new(0);

/// Whether `bytes` more may wait for the release thread, reserved if so ([`release_bg`]).
fn reserve_release(pending: &AtomicU64, bytes: u64, low_ram: bool, card: Option<crate::cardmem::Figures>) -> bool {
    if low_ram || card.is_some_and(|f| f.budget != 0 && f.used >= f.target()) {
        return false;
    }
    pending
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| used.checked_add(bytes).filter(|&t| t <= MAX_DEFERRED_BYTES))
        .is_ok()
}

/// Releases `h` ([`release_bg`]).
fn retire_heaps(h: Heap) {
    use std::sync::{OnceLock, mpsc};
    static REAPER: OnceLock<Option<mpsc::SyncSender<Heap>>> = OnceLock::new();
    if !release_bg() {
        drop(h);
        return;
    }
    let bytes = h.size;
    // Short of memory it is released here at once, unless the few that go then may wait too
    // ([`upload_keep_last`]): a release holds the presenting thread for 40 to 57 ms.
    let low = LOW_RAM.load(Ordering::Relaxed) && !upload_keep_last();
    if !reserve_release(&DEFERRED_BYTES, bytes, low, crate::cardmem::figures()) {
        drop(h);
        return;
    }
    let worker = REAPER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Heap>(8);
        std::thread::Builder::new()
            .name("larp-heap-release".into())
            .spawn(move || {
                // SAFETY: lowers this thread's own priority: a heap's teardown never takes a core from the
                // title's threads or the translators.
                unsafe {
                    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                for h in rx {
                    let size = h.size;
                    drop(h);
                    DEFERRED_BYTES.fetch_sub(size, Ordering::Relaxed);
                }
            })
            .ok()
            .map(|_| tx)
    });
    let refused = match worker {
        Some(tx) => tx.try_send(h).err().map(|e| match e {
            mpsc::TrySendError::Full(h) | mpsc::TrySendError::Disconnected(h) => h,
        }),
        None => Some(h),
    };
    if let Some(h) = refused {
        DEFERRED_BYTES.fetch_sub(bytes, Ordering::Relaxed);
        drop(h);
    }
}

/// Empty upload heaps kept (`LARP_UPLOAD_SPARE_HEAPS`): defaults to 4 (512 MiB)
/// on tight-memory machines (`<= 32 GiB` RAM or `<= 8 GB` VRAM) and 8 (1 GiB) on
/// larger machines (up1/up2 had no second-long frame after the load, which 4 of 8
/// runs with 1 had).
fn upload_spares() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        let n = upload_spares_from(
            std::env::var("LARP_UPLOAD_SPARE_HEAPS").ok().as_deref(),
            crate::host::tight_memory(),
        );
        tracing::info!(
            spares = n,
            mb = (n as u64 * HEAP) >> 20,
            "upload heaps: empty spares kept (LARP_UPLOAD_SPARE_HEAPS)"
        );
        n
    })
}

fn upload_spares_from(value: Option<&str>, tight: bool) -> usize {
    let default = if tight { 4 } else { 8 };
    value
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(default)
}

/// Gives a placed buffer's piece back ([`put_back`]), counted.
fn give(index: usize, heap: usize, at: u64, len: u64) {
    put_back(index, Lane::Buffers, heap, at, len);
    COUNT[1].fetch_add(1, Ordering::Relaxed);
}

/// Empty heaps kept at `index` of `POOLS` besides the one a piece just left: one of each kind
/// and lane, more upload ones with `LARP_UPLOAD_SPARE_HEAPS=n` (a load's mip landings let
/// 128 MiB upload heaps go and make them again by the dozen, each creation holding the driver's
/// lock that every other creation waits for). None of the card's in give-back mode
/// (`crate::cardmem::giving_back`), and none of a movable lane's while its compaction runs
/// (`crate::sparse` `compacting`): the heap a move empties goes back.
fn spares(index: usize) -> usize {
    let kind = kind_of(index);
    if kind == Kind::Upload {
        // With `LARP_UPLOAD_HEAP_RETAIN=1`, the reserve as the last look at the PC's memory left it.
        upload_spares().min(if upload_heap_retain() { UPLOAD_SPARES_NOW.load(Ordering::Relaxed) } else { usize::MAX })
    } else if kind == Kind::Card
        && (crate::cardmem::giving_back()
            || (lane_of(index).movable() && crate::sparse::compacting())
            || (lanes_on() && crate::sparse::near_now()))
    {
        0
    } else {
        1
    }
}

/// A piece free again: joined with the free pieces beside it. A heap it
/// leaves empty is released unless it is its kind's (and lane's) spare
/// (module comment, "Heaps go back"; [`spares`]).
fn put_back(index: usize, lane: Lane, heap: usize, at: u64, len: u64) {
    let spare = spares(index);
    let released = {
        let mut pools = pools();
        let pool = &mut pools[index];
        let Some(Some(h)) = pool.heaps.get_mut(heap) else { return };
        h.free_bytes += len;
        h.free.put(at, len);
        h.by_lane[lane as usize] = h.by_lane[lane as usize].saturating_sub(len);
        if h.empty() {
            h.empty_since = Some(crate::host::now_ms());
        }
        let other_empty =
            || pool.heaps.iter().enumerate().filter(|(i, h)| *i != heap && h.as_ref().is_some_and(Heap::empty)).count() >= spare;
        if pool.heaps[heap].as_ref().is_some_and(Heap::empty) && other_empty() {
            pool.heaps[heap].take()
        } else {
            None
        }
    };
    // Dropped outside the lock: the host's release of the heap.
    if let Some(h) = released {
        release_heap(kind_of(index), h);
    }
}

/// Lets go every empty heap of the card's (the spare too), for give-back mode
/// (`crate::cardmem::giving_back`, which also keeps [`put_back`] from keeping
/// a spare while it runs): their bytes.
pub(crate) fn let_go_card_spares() -> u64 {
    let gone: Vec<Heap> = {
        let mut pools = pools();
        let mut gone = Vec::new();
        for index in (0..POOL_COUNT).filter(|&i| kind_of(i) == Kind::Card) {
            let pool = &mut pools[index];
            gone.extend(pool.heaps.iter_mut().filter(|h| h.as_ref().is_some_and(Heap::empty)).filter_map(Option::take));
        }
        gone
    };
    let bytes = gone.iter().map(|h| h.size).sum();
    for h in gone {
        crate::hostmem::heap_of_pieces_gone(crate::hostmem::Place::Card, h.size);
        COUNT[3].fetch_add(1, Ordering::Relaxed);
        drop(h);
    }
    bytes
}

/// The piece a placed buffer lies in, given back when the host destroys the
/// buffer: private data of the buffer, a minimal COM object (its first
/// field the table of `IUnknown`'s three methods). Its bytes are counted in
/// `pool` (`crate::hostmem`) while it is taken.
#[repr(C)]
struct Piece {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: crate::hostmem::Pool,
    kind: Kind,
    /// The place of its heaps in `POOLS` ([`pool_index`]).
    index: usize,
    heap: usize,
    at: u64,
    len: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Piece::query, add_ref: Piece::add_ref, release: Piece::release };

/// The key of a [`Piece`] in a buffer's private data.
const KEY: GUID = GUID::from_u128(0x8f3a_2c51_6d0b_4e7a_9c14_5b2e_71d8_a6f3);

impl Piece {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Piece`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Piece::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        unsafe { &*this.cast::<Piece>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        let left = unsafe { &*this.cast::<Piece>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `buffer`.
            let piece = unsafe { Box::from_raw(this.cast::<Piece>()) };
            crate::hostmem::piece_back(piece.pool, piece.kind.place(), piece.len);
            give(piece.index, piece.heap, piece.at, piece.len);
        }
        left
    }
}

/// The state a placed buffer of `kind` is created in where `asked` is wanted:
/// `UPLOAD` `GENERIC_READ`, `READBACK` `COPY_DEST`, a ray-tracing structure on
/// the card its own state, every other `COMMON`, which D3D12 gives a buffer
/// whatever is asked (ported from larpcity/larp df50b06c).
fn placed_state(kind: Kind, asked: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_STATES {
    match kind {
        Kind::Upload => D3D12_RESOURCE_STATE_GENERIC_READ,
        Kind::ReadBack => D3D12_RESOURCE_STATE_COPY_DEST,
        Kind::Card if asked == D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE => asked,
        Kind::Card | Kind::Shared => D3D12_RESOURCE_STATE_COMMON,
    }
}

/// A buffer of `size` bytes of `kind` for `pool`, placed in a heap of ours,
/// starting in `state` with `flags`; `None` where it is too large for one
/// or no heap can be made (the caller makes a committed one, as before).
/// Its bytes are not zeroed.
#[track_caller]
pub(crate) fn buffer(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    let len = size.max(1).next_multiple_of(STEP);
    if len > MOST || crate::host::lost() {
        return None;
    }
    let index = pool_index(kind, Lane::Buffers);
    let (heap, number, at) = take(device, index, Lane::Buffers, len, None)?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a heap of ours and a piece of it nothing else lies in.
    let placed = unsafe { device.CreatePlacedResource(&heap, at, &desc, placed_state(kind, state), None, &mut made) };
    let Some(buffer) = placed.as_ref().ok().and(made) else {
        give(index, number, at, len);
        // On a removed device the caller's committed buffer is not made
        // either (`crate::host::lost`).
        if let Err(e) = &placed
            && crate::host::creation_lost(e, "a placed buffer's creation")
        {
            return None;
        }
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = ?placed.err(),
                size,
                kind = kind as usize,
                "a buffer could not be placed in a heap of ours: committed instead (said once)"
            );
        });
        return None;
    };
    let piece = Box::into_raw(Box::new(Piece {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        pool,
        kind,
        index,
        heap: number,
        at,
        len,
    }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(piece.cast()) };
    // SAFETY: a plain call on a live buffer; the host takes a reference of
    // its own, and releases it when it destroys the buffer.
    if unsafe { buffer.SetPrivateDataInterface(&KEY, &unknown) }.is_err() {
        // The piece is given back when `unknown` goes, right here: keep it
        // out of the heap instead, so that nothing else is placed in it
        // while this buffer lives.
        std::mem::forget(unknown);
        COUNT[2].fetch_add(1, Ordering::Relaxed);
    }
    // Counted while taken; a lost piece stays counted, as it stays taken.
    crate::hostmem::piece(pool, kind.place(), len);
    COUNT[0].fetch_add(1, Ordering::Relaxed);
    Some(buffer)
}

/// A piece of a heap of ours with no buffer placed in it: memory that tiles of a reserved
/// resource are mapped to (`crate::sparse`). Counted in its pool (`crate::hostmem`) while it is
/// held, and given back when it is dropped: its holder drops it only once no tile is mapped to
/// it and no submission that may use it is running, so a piece is never another buffer's while
/// the card may reach it through a mapping.
/// A piece that was one buffer's is another's only in a later submission: D3D12 needs no
/// aliasing barrier there ("the synchronization definition of ExecuteCommandLists is equivalent
/// to an aliasing barrier", `CreatePlacedResource`), and a buffer needs no initialization.
pub(crate) struct Tiles {
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    len: u64,
    kind: Kind,
    /// The place of its heaps in `POOLS` ([`pool_index`]).
    index: usize,
    lane: Lane,
    pool: crate::hostmem::Pool,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Tiles {}
// SAFETY: as above.
unsafe impl Sync for Tiles {}

impl Tiles {
    /// The heap it lies in.
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        &self.heap
    }

    /// Its offset in the heap, in bytes (on 64 KiB, a tile's size).
    pub(crate) fn at(&self) -> u64 {
        self.at
    }

    /// Whether it lies in the heap `number` of `lane`'s heaps of the card.
    pub(crate) fn in_heap(&self, lane: Lane, number: usize) -> bool {
        self.kind == Kind::Card && self.index == pool_index(Kind::Card, lane) && self.number == number
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        crate::hostmem::piece_back(self.pool, self.kind.place(), self.len);
        put_back(self.index, self.lane, self.number, self.at, self.len);
    }
}

/// A piece of `len` bytes (whole 64 KiB tiles, at most the largest piece a buffer is cut from)
/// of a heap of `kind` for `pool`, with no buffer in it, in `lane`'s heaps ([`Lane`]; one set of
/// heaps for every lane with the lanes off); `None` where it is larger or no heap has room and
/// none can be made.
pub(crate) fn tiles(device: &ID3D12Device, kind: Kind, lane: Lane, pool: crate::hostmem::Pool, len: u64) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) || len > MOST {
        return None;
    }
    let index = pool_index(kind, lane);
    let (heap, number, at) = take(device, index, lane, len, None)?;
    crate::hostmem::piece(pool, kind.place(), len);
    Some(Tiles { heap, number, at, len, kind, index, lane, pool })
}

/// A piece of `len` bytes of the card's heaps of `lane` for `pool`, as [`tiles`], but never in
/// heap `avoid` and never in a heap made for it: where the tiles of a chunk in `avoid` move to
/// (`crate::sparse` `moves`). `None` where no other heap of the lane has the room.
pub(crate) fn tiles_elsewhere(
    device: &ID3D12Device,
    lane: Lane,
    pool: crate::hostmem::Pool,
    len: u64,
    avoid: usize,
) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) || len > MOST {
        return None;
    }
    let index = pool_index(Kind::Card, lane);
    let (heap, number, at) = take(device, index, lane, len, Some(avoid))?;
    crate::hostmem::piece(pool, Kind::Card.place(), len);
    Some(Tiles { heap, number, at, len, kind: Kind::Card, index, lane, pool })
}

/// The card's heaps of `lane` ([`lanes_on`]: the lane's own; else every heap of the card's):
/// each heap's number and free bytes, and the bytes of one heap.
pub(crate) fn lane_heaps(lane: Lane) -> (Vec<(usize, u64)>, u64) {
    let index = pool_index(Kind::Card, lane);
    let heaps = pools()[index].heaps.iter().enumerate().filter_map(|(i, h)| Some((i, h.as_ref()?.free_bytes))).collect();
    (heaps, size_of_index(index))
}

/// The heap a move empties: of `heaps` (number, free bytes) of `size` bytes each, the one with
/// the most free bytes that still holds a piece, if it has at least a quarter of its size free
/// and the others of the lane that hold a piece have room for what it holds (an empty heap's
/// room does not count: filling it gives nothing back). `None` where none is worth it.
pub(crate) fn victim(heaps: &[(usize, u64)], size: u64) -> Option<usize> {
    let (number, free) = heaps.iter().copied().filter(|&(_, f)| f < size).max_by_key(|&(n, f)| (f, std::cmp::Reverse(n)))?;
    let held = size - free;
    let room: u64 = heaps.iter().filter(|&&(n, f)| n != number && f < size).map(|&(_, f)| f).sum();
    (free >= size / 4 && room >= held).then_some(number)
}

/// `LARP_HEAP_FILL_LOG` as set: on with `1` only.
fn fill_log_from(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// `LARP_HEAP_FILL_LOG=1` (off by default): [`fill_line`] is said with the
/// memory account's line (`crate::hostmem`). Read once.
fn fill_log() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| fill_log_from(std::env::var("LARP_HEAP_FILL_LOG").ok().as_deref()))
}

/// The heaps of `free` (each heap's free bytes) by how full they are: under
/// a quarter, a quarter to a half, a half to three quarters, three quarters
/// and over; of each its heaps and their free bytes.
fn fill_buckets(free: &[u64], size: u64) -> [(u64, u64); 4] {
    let mut by = [(0u64, 0u64); 4];
    for &f in free {
        let taken = size.saturating_sub(f);
        let b = (taken * 4 / size).min(3) as usize;
        by[b].0 += 1;
        by[b].1 += f;
    }
    by
}

/// [`fill_line`]'s words for the card's heaps of `free` free bytes each (of `lane`'s heaps with
/// the lanes on, `None`: every heap of the card's), `by` their pieces' bytes by lane.
fn fill_words(lane: Option<Lane>, free: &[u64], by: &[[u64; 4]], size: u64) -> String {
    let mb = |b: u64| b >> 20;
    let lanes = lane_words(free, by, size);
    let by = fill_buckets(free, size);
    format!(
        "placed-buffer heaps on the card{} (LARP_HEAP_FILL_LOG=1): {} heaps of {} MB, {} MB free in them: under a \
         quarter full {} heaps ({} MB free), a quarter to a half {} ({}), a half to three quarters {} ({}), three \
         quarters and over {} ({}); {} wholly empty; a heap goes back to the system only when it is empty; {lanes}",
        lane.map_or(String::new(), |l| format!(", lane of the {}", LANES[l as usize].1)),
        free.len(),
        mb(size),
        mb(free.iter().sum()),
        by[0].0,
        mb(by[0].1),
        by[1].0,
        mb(by[1].1),
        by[2].0,
        mb(by[2].1),
        by[3].0,
        mb(by[3].1),
        free.iter().filter(|&&f| f == size).count(),
    )
}

/// With `LARP_HEAP_FILL_LOG=1`: how full the card's heaps of placed buffers
/// are, for a line beside the memory account's (once a minute). The free
/// space of these heaps is card memory the system counts as in use, and it
/// stays until a heap is empty: a tester's 16 GB card (build 49, 12-15) held
/// 500 to 1,180 MB so. Few heaps nearly empty are pieces to move or to keep
/// apart by lifetime; free space spread over full heaps is not to be had.
pub(crate) fn fill_line() -> Option<String> {
    if !fill_log() {
        return None;
    }
    let pools = pools();
    let mut parts = Vec::new();
    for index in (0..POOL_COUNT).filter(|&i| kind_of(i) == Kind::Card) {
        let heaps: Vec<&Heap> = pools[index].heaps.iter().flatten().collect();
        if heaps.is_empty() && index != 0 {
            continue;
        }
        let free: Vec<u64> = heaps.iter().map(|h| h.free_bytes).collect();
        let by: Vec<[u64; 4]> = heaps.iter().map(|h| h.by_lane).collect();
        let lane = if lanes_on() { Some(lane_of(index)) } else { None };
        parts.push(fill_words(lane, &free, &by, size_of_index(index)));
    }
    Some(parts.join("; "))
}

/// For [`fill_line`]: of heaps holding pieces of `by` (each heap's bytes by lane) with `free`
/// free bytes each, the pieces by lane in all and in the heaps under half full (what keeps a
/// sparse heap from going back), and the heaps that hold one lane only.
fn lane_words(free: &[u64], by: &[[u64; 4]], size: u64) -> String {
    let mb = |b: u64| b >> 20;
    let mut all = [0u64; 4];
    let mut sparse = [0u64; 4];
    let mut sparse_free = 0u64;
    let mut only = [0u64; 4];
    for (f, b) in free.iter().zip(by) {
        for l in 0..4 {
            all[l] += b[l];
        }
        if size.saturating_sub(*f) * 2 < size && *f < size {
            sparse_free += f;
            for l in 0..4 {
                sparse[l] += b[l];
            }
        }
        let held: Vec<usize> = (0..4).filter(|&l| b[l] > 0).collect();
        if held.len() == 1 {
            only[held[0]] += 1;
        }
    }
    let list = |v: &[u64; 4]| LANES.iter().map(|(l, n)| format!("{n} {}", mb(v[*l as usize]))).collect::<Vec<_>>().join(", ");
    format!(
        "pieces by what lies in them, MB: {}; in the heaps under half full ({} MB free in them): {}; heaps of one lane \
         only: {}",
        list(&all),
        mb(sparse_free),
        list(&sparse),
        LANES.iter().map(|(l, n)| format!("{n} {}", only[*l as usize])).collect::<Vec<_>>().join(", ")
    )
}

#[cfg(test)]
mod fill_tests {
    use super::{Free, HEAP, STEP, fill_buckets, fill_log_from, fill_words, heap_size_from};

    #[test]
    fn off_unless_asked_for() {
        assert!(!fill_log_from(None));
        assert!(!fill_log_from(Some("0")));
        assert!(!fill_log_from(Some("")));
        assert!(fill_log_from(Some(" 1 ")));
    }

    /// A heap is counted by what is taken of it, with its free bytes.
    #[test]
    fn heaps_are_counted_by_how_full_they_are() {
        let q = HEAP / 4;
        // Empty, a piece taken, just under a quarter, a quarter, a half,
        // three quarters, full.
        let free = [HEAP, HEAP - 65_536, HEAP - q + 1, HEAP - q, HEAP / 2, q, 0];
        let by = fill_buckets(&free, HEAP);
        assert_eq!(by[0], (3, HEAP + HEAP - 65_536 + HEAP - q + 1));
        assert_eq!(by[1], (1, HEAP - q));
        assert_eq!(by[2], (1, HEAP / 2));
        assert_eq!(by[3], (2, q));
        assert_eq!(by.iter().map(|b| b.0).sum::<u64>(), free.len() as u64);
        assert_eq!(by.iter().map(|b| b.1).sum::<u64>(), free.iter().sum::<u64>());
        assert_eq!(fill_buckets(&[], HEAP), [(0, 0); 4]);
    }

    /// A heap smaller than [`HEAP`] hands out nothing past its end, in both
    /// forms of its free pieces.
    #[test]
    fn a_smaller_heap_ends_where_it_says() {
        for bits in [false, true] {
            let size = 32 << 20;
            let mut free = Free::whole_but(bits, size, STEP);
            assert_eq!(free.fit(size - STEP), Some(STEP));
            assert_eq!(free.fit(size), None);
            free.cut(STEP, size - STEP);
            assert_eq!(free.fit(STEP), None);
            free.put(0, STEP);
            free.put(STEP, size - STEP);
            assert_eq!(free.fit(size), Some(0));
            assert_eq!(free.fit(size + STEP), None);
        }
        assert_eq!([heap_size_from(None), heap_size_from(Some("32")), heap_size_from(Some("33"))], [HEAP, 32 << 20, HEAP]);
    }

    #[test]
    fn the_line_says_the_heaps_and_their_free_space() {
        let m = 1u64 << 20;
        let by = [[0, 60 * m, 0, 4 * m], [8 * m, 0, 0, 104 * m]];
        let line = fill_words(None, &[HEAP / 2, HEAP / 8], &by, HEAP);
        assert!(line.contains("2 heaps of 128 MB, 80 MB free in them"));
        assert!(line.contains("a half to three quarters 1 (64)"));
        assert!(line.contains("three quarters and over 1 (16)"));
        assert!(line.contains("placed buffers 8, geometry chunks 60, positions chunks 0, structure tiles 108"));
        // The first heap is half full, not under half: no sparse heap.
        assert!(line.contains("in the heaps under half full (0 MB free in them)"));
        assert!(line.contains("heaps of one lane only: placed buffers 0, geometry chunks 0"));
        let line = fill_words(Some(super::Lane::Geometry), &[HEAP - 4 * m], &[[0, 4 * m, 0, 0]], HEAP);
        assert!(line.contains("lane of the geometry chunks"));
        assert!(line.contains("in the heaps under half full (124 MB free in them): placed buffers 0, geometry chunks 4"));
        assert!(line.contains("heaps of one lane only: placed buffers 0, geometry chunks 1"));
    }
}

#[cfg(test)]
mod lane_tests {
    use super::*;

    #[test]
    fn lane_sizes_take_powers_of_two_from_8_to_128() {
        let m = 1u64 << 20;
        assert_eq!(lane_sizes_from(None), [64 * m, 32 * m, 32 * m]);
        assert_eq!(lane_sizes_from(Some("32,16,16")), [32 * m, 16 * m, 16 * m]);
        assert_eq!(lane_sizes_from(Some(" 128 , 8")), [128 * m, 8 * m, 32 * m]);
        assert_eq!(lane_sizes_from(Some("4,24,256")), [64 * m, 32 * m, 32 * m]);
        assert_eq!(lane_sizes_from(Some(",,16")), [64 * m, 32 * m, 16 * m]);
    }

    #[test]
    fn lanes_are_off_unless_asked_for() {
        assert!(!lanes_from(None));
        assert!(!lanes_from(Some("0")));
        assert!(lanes_from(Some(" 1")));
    }

    /// Every place of `POOLS` has a kind, a lane and a heap size that hands out the largest
    /// piece; the lanes past the first are the card's.
    #[test]
    fn places_name_their_kind_and_lane() {
        for i in 0..POOL_COUNT {
            assert!(size_of_index(i) >= MOST || lane_of(i) != Lane::Buffers);
            assert!(size_of_index(i).is_multiple_of(STEP * 64));
        }
        assert_eq!([4, 5, 6].map(kind_of), [Kind::Card; 3]);
        assert_eq!([4, 5, 6].map(lane_of), [Lane::Geometry, Lane::Positions, Lane::Structures]);
        assert_eq!([0, 1, 2, 3].map(lane_of), [Lane::Buffers; 4]);
        assert!(Lane::Geometry.movable() && Lane::Positions.movable());
        assert!(!Lane::Structures.movable() && !Lane::Buffers.movable());
        // A chunk of geometry (4 MiB) and of positions (up to 1 MiB) fits its lane's heap whole.
        assert!(Lane::Geometry.heap_size().is_multiple_of(4 << 20));
        assert!(Lane::Positions.heap_size().is_multiple_of(1 << 20));
    }

    #[test]
    fn the_victim_is_the_emptiest_heap_whose_pieces_fit_elsewhere() {
        let m = 1u64 << 20;
        let size = 64 * m;
        // Heap 2 is the emptiest with a piece; heap 3 is empty (not a victim).
        let heaps = [(0, 8 * m), (1, 20 * m), (2, 56 * m), (3, size)];
        assert_eq!(victim(&heaps, size), Some(2));
        // Not when the others lack the room for its 8 MB, an empty heap's room not counted.
        assert_eq!(victim(&[(0, 4 * m), (2, 56 * m)], size), None);
        assert_eq!(victim(&[(0, 4 * m), (2, 56 * m), (3, size)], size), None);
        // Not under a quarter free.
        assert_eq!(victim(&[(0, 60 * m), (1, 12 * m)], size), Some(0));
        assert_eq!(victim(&[(0, 12 * m), (1, 12 * m)], size), None);
        assert_eq!(victim(&[], size), None);
        assert_eq!(victim(&[(0, size)], size), None);
        // A tie goes to the lower number.
        assert_eq!(victim(&[(5, 40 * m), (1, 40 * m)], size), Some(1));
    }
}

/// For the line of `crate::made`: buffers placed and given back since the
/// start, pieces lost, heaps held, heaps released since the start.
pub(crate) fn counts() -> [u64; 5] {
    let heaps = pools().iter().map(|p| p.heaps.iter().flatten().count() as u64).sum();
    [
        COUNT[0].load(Ordering::Relaxed),
        COUNT[1].load(Ordering::Relaxed),
        COUNT[2].load(Ordering::Relaxed),
        heaps,
        COUNT[3].load(Ordering::Relaxed),
    ]
}

#[cfg(test)]
mod upload_spare_tests {
    use super::upload_spares_from;

    #[test]
    fn upload_spares_scales_by_memory_tier_and_honors_override() {
        assert_eq!(upload_spares_from(None, false), 8);
        assert_eq!(upload_spares_from(None, true), 4);
        assert_eq!(upload_spares_from(Some("6"), true), 6);
        assert_eq!(upload_spares_from(Some("2"), false), 2);
        assert_eq!(upload_spares_from(Some("0"), true), 4);
    }
}

/// The out-of-memory pause and retry of heap creation (larp #4620).
#[cfg(test)]
mod creation_retry_tests {
    use super::*;

    const OOM: Option<HRESULT> = Some(HRESULT(crate::object::E_OUTOFMEMORY));

    fn unexpected_clock() -> Instant {
        panic!("this creation state should not need the clock");
    }

    #[test]
    fn out_of_memory_allows_one_retry_per_pause_until_recovered() {
        let start = Instant::now();
        let mut creation = HeapCreation::Ready(0);
        let attempt = creation.begin(unexpected_clock).unwrap();
        assert_eq!(creation.begin(unexpected_clock), Some(attempt));
        assert_eq!(creation.failed(attempt, OOM, || start), Some(CreationNotice::OutOfMemory));

        // Nothing before the pause is over; then one retry, and only one.
        let due = start + HEAP_RETRY_DELAY;
        assert_eq!(creation.begin(|| due - Duration::from_millis(1)), None);
        let retry = creation.begin(|| due).unwrap();
        assert_eq!(creation.begin(unexpected_clock), None);

        // A failed retry pauses again, quietly, from when it failed.
        let failed_at = due + HEAP_RETRY_DELAY;
        assert_eq!(creation.failed(retry, OOM, || failed_at), None);
        let next_due = failed_at + HEAP_RETRY_DELAY;
        assert_eq!(creation.begin(|| next_due - Duration::from_millis(1)), None);
        let retry = creation.begin(|| next_due).unwrap();
        assert_eq!(creation.begin(unexpected_clock), None);
        assert!(creation.succeeded(retry));

        // Open again: creations run at once, and a later failure is said again.
        let successful = creation.begin(unexpected_clock).unwrap();
        let attempt = creation.begin(unexpected_clock).unwrap();
        assert_eq!(successful, attempt);
        assert!(!creation.succeeded(successful));
        assert_eq!(creation.failed(attempt, OOM, || next_due), Some(CreationNotice::OutOfMemory));
    }

    #[test]
    fn outstanding_creations_cannot_change_a_newer_epoch() {
        let start = Instant::now();
        let mut creation = HeapCreation::Ready(0);
        let attempt = creation.begin(unexpected_clock).unwrap();
        let early_oom = creation.begin(unexpected_clock).unwrap();
        let early_ok = creation.begin(unexpected_clock).unwrap();
        let late_ok = creation.begin(unexpected_clock).unwrap();
        let late_oom = creation.begin(unexpected_clock).unwrap();
        let after_recovery_oom = creation.begin(unexpected_clock).unwrap();
        assert_eq!(creation.failed(attempt, OOM, || start), Some(CreationNotice::OutOfMemory));
        assert_eq!(creation.failed(early_oom, OOM, unexpected_clock), None);
        assert!(!creation.succeeded(early_ok));

        let retry = creation.begin(|| start + HEAP_RETRY_DELAY).unwrap();
        assert!(!creation.succeeded(late_ok));
        assert_eq!(creation.failed(late_oom, OOM, unexpected_clock), None);
        assert_eq!(creation.begin(unexpected_clock), None);
        assert!(creation.succeeded(retry));
        assert_eq!(creation.failed(after_recovery_oom, OOM, unexpected_clock), None);
        assert_eq!(creation.begin(unexpected_clock), Some(retry));
    }

    /// Any other failure (or a creation that returned no heap) refuses the
    /// kind for good, as every failure did before, even during a retry.
    #[test]
    fn a_failure_other_than_out_of_memory_refuses_for_good() {
        let start = Instant::now();
        let invalid = Some(HRESULT(crate::object::E_INVALIDARG));
        for failure in [invalid, None] {
            let [mut creation, mut other_kind] = [HeapCreation::Ready(0), HeapCreation::Ready(0)];
            let attempt = creation.begin(unexpected_clock).unwrap();
            let will_refuse = creation.begin(unexpected_clock).unwrap();
            let second_refusal = creation.begin(unexpected_clock).unwrap();
            assert_eq!(creation.failed(attempt, OOM, || start), Some(CreationNotice::OutOfMemory));
            let retry = creation.begin(|| start + HEAP_RETRY_DELAY).unwrap();
            assert_eq!(creation.failed(will_refuse, failure, unexpected_clock), Some(CreationNotice::Refused));
            assert!(!creation.succeeded(retry));
            assert_eq!(creation.failed(second_refusal, failure, unexpected_clock), None);
            assert_eq!(creation.begin(|| start + 10 * HEAP_RETRY_DELAY), None);
            assert_eq!(other_kind.begin(unexpected_clock), Some(0));
        }
        let mut creation = HeapCreation::Ready(0);
        let attempt = creation.begin(unexpected_clock).unwrap();
        assert_eq!(creation.failed(attempt, invalid, unexpected_clock), Some(CreationNotice::Refused));
        assert_eq!(creation.begin(unexpected_clock), None);
    }
}

/// The two forms of a heap's free pieces (`LARP_HEAP_FREE_BITMAP`) answer
/// alike, and the map form is what it was before the switch.
#[cfg(test)]
mod free_form_tests {
    use super::*;

    /// The free pieces as build 49 kept them, word for word: what both
    /// forms are held to.
    #[derive(Default)]
    struct Before(BTreeMap<u64, u64>);

    impl Before {
        fn whole_but(len: u64) -> Self {
            let mut free = BTreeMap::new();
            if HEAP > len {
                free.insert(len, HEAP - len);
            }
            Self(free)
        }

        fn fit(&self, len: u64) -> Option<(u64, u64)> {
            self.0.iter().find(|&(_, &n)| n >= len).map(|(&at, &n)| (at, n))
        }

        fn cut(&mut self, at: u64, n: u64, len: u64) {
            self.0.remove(&at);
            if n > len {
                self.0.insert(at + len, n - len);
            }
        }

        fn put(&mut self, mut at: u64, mut len: u64) {
            if let Some((&before, &n)) = self.0.range(..at).next_back()
                && before + n == at
            {
                self.0.remove(&before);
                at = before;
                len += n;
            }
            if let Some(&n) = self.0.get(&(at + len)) {
                self.0.remove(&(at + len));
                len += n;
            }
            self.0.insert(at, len);
        }
    }

    /// A bitmap's free runs as the map would hold them.
    fn runs(pages: &PageBits) -> BTreeMap<u64, u64> {
        let mut out = BTreeMap::new();
        let mut at = 0;
        while let Some(start) = pages.next_free(at) {
            let end = pages.next_taken(start);
            out.insert(start as u64 * STEP, (end - start) as u64 * STEP);
            at = end;
        }
        // The summaries say what the words say.
        for (i, &w) in pages.words.iter().enumerate() {
            assert_eq!(pages.any >> i & 1 == 1, w != 0);
            assert_eq!(pages.all >> i & 1 == 1, w == !0);
        }
        out
    }

    fn pieces(free: &Free) -> BTreeMap<u64, u64> {
        match free {
            Free::Map(map) => map.clone(),
            Free::Bits(pages) => runs(pages),
        }
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        /// A piece's length: mostly a page or a few, some up to the
        /// largest piece a buffer is cut from.
        fn len(&mut self) -> u64 {
            let pages = match self.next() % 16 {
                0..=7 => 1,
                8..=11 => 2 + self.next() % 7,
                12..=13 => 9 + self.next() % 56,
                14 => 65 + self.next() % 128,
                _ => 1 + self.next() % (MOST / STEP),
            };
            pages * STEP
        }
    }

    /// One heap in the three forms, with the bytes `take` and `put_back`
    /// count free.
    struct Three {
        before: Before,
        map: Free,
        bits: Free,
        free_bytes: u64,
    }

    /// `take`'s choice among heaps (the fullest with room, the first of
    /// equals) and its cut, in the three forms; a heap is made when none
    /// has room. The heap and offset each form gave.
    fn take_from(heaps: &mut Vec<Option<Three>>, len: u64) -> (usize, u64) {
        let before = heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (at, n) = h.before.fit(len)?;
                Some((h.free_bytes, i, at, n))
            })
            .min_by_key(|&(free, ..)| free);
        for form in [0, 1] {
            let chosen = heaps
                .iter()
                .enumerate()
                .filter_map(|(i, h)| {
                    let h = h.as_ref()?;
                    let at = if form == 0 { h.map.fit(len)? } else { h.bits.fit(len)? };
                    Some((h.free_bytes, i, at))
                })
                .min_by_key(|&(free, ..)| free);
            assert_eq!(chosen, before.map(|(free, i, at, _)| (free, i, at)), "form {form}, {len} bytes");
        }
        if let Some((_, i, at, n)) = before {
            let h = heaps[i].as_mut().unwrap();
            h.before.cut(at, n, len);
            h.map.cut(at, len);
            h.bits.cut(at, len);
            h.free_bytes -= len;
            return (i, at);
        }
        let made = Three {
            before: Before::whole_but(len),
            map: Free::whole_but(false, HEAP, len),
            bits: Free::whole_but(true, HEAP, len),
            free_bytes: HEAP - len,
        };
        match heaps.iter().position(Option::is_none) {
            Some(i) => {
                heaps[i] = Some(made);
                (i, 0)
            }
            None => {
                heaps.push(Some(made));
                (heaps.len() - 1, 0)
            }
        }
    }

    fn same(h: &Three) {
        assert_eq!(pieces(&h.map), h.before.0);
        assert_eq!(pieces(&h.bits), h.before.0);
        assert_eq!(h.before.0.values().sum::<u64>(), h.free_bytes);
        if let Free::Bits(pages) = &h.bits {
            let free: u64 = pages.words.iter().map(|w| u64::from(w.count_ones())).sum();
            assert_eq!(free * STEP, h.free_bytes);
            assert_eq!(pages.all == PageBits::EVERY as u32, h.free_bytes == HEAP);
        }
    }

    /// 100,000 takes and gives of mixed lengths over several heaps: both
    /// forms give the heap and offset build 49's map gave, hold the same
    /// free pieces and count the same free bytes; a heap is empty in one
    /// when it is in the other, and is released then, its number taken by
    /// the next made. (Every piece is on 64 KiB: the file hands out no
    /// other alignment.)
    #[test]
    fn both_forms_follow_the_map_of_before_through_a_random_history() {
        assert!(matches!(Free::whole_but(false, HEAP, STEP), Free::Map(_)));
        assert!(matches!(Free::whole_but(true, HEAP, STEP), Free::Bits(_)));
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let mut heaps: Vec<Option<Three>> = Vec::new();
        let mut held: Vec<(usize, u64, u64)> = Vec::new();
        let (mut takes, mut released, mut most_pieces) = (0u32, 0u32, 0usize);
        for step in 0..100_000u32 {
            // Phases that fill and phases that drain, so that heaps fill
            // up, break into many pieces, empty and are released.
            let filling = (step / 5_000).is_multiple_of(2);
            let take = held.is_empty() || rng.next() % 100 < if filling { 58 } else { 42 };
            if take {
                let len = rng.len();
                let (i, at) = take_from(&mut heaps, len);
                held.push((i, at, len));
                takes += 1;
            } else {
                let (i, at, len) = held.swap_remove((rng.next() % held.len() as u64) as usize);
                let h = heaps[i].as_mut().unwrap();
                h.before.put(at, len);
                h.map.put(at, len);
                h.bits.put(at, len);
                h.free_bytes += len;
                most_pieces = most_pieces.max(h.before.0.len());
                if h.free_bytes == HEAP {
                    same(h);
                    heaps[i] = None;
                    released += 1;
                }
            }
            if step.is_multiple_of(64) {
                heaps.iter().flatten().for_each(same);
            }
        }
        heaps.iter().flatten().for_each(same);
        // The history did what it is for.
        assert!(takes > 40_000 && released > 10 && most_pieces > 50, "{takes} takes, {released} released, {most_pieces} pieces");
        // Everything given back: every heap is empty, one whole piece.
        for (i, at, len) in held.drain(..) {
            let h = heaps[i].as_mut().unwrap();
            h.before.put(at, len);
            h.map.put(at, len);
            h.bits.put(at, len);
            h.free_bytes += len;
        }
        for h in heaps.iter().flatten() {
            same(h);
            assert_eq!(h.free_bytes, HEAP);
            assert_eq!(pieces(&h.bits), BTreeMap::from([(0, HEAP)]));
        }
    }

    /// A full heap has room for nothing, in either form; a run that would
    /// pass the heap's end is no room; the last page is found.
    #[test]
    fn a_full_heap_refuses_and_an_emptied_one_is_whole() {
        for bits in [false, true] {
            let mut free = Free::whole_but(bits, HEAP, MOST);
            let mut taken = vec![(0, MOST)];
            while let Some(at) = free.fit(MOST) {
                free.cut(at, MOST);
                taken.push((at, MOST));
            }
            assert_eq!(taken.len() as u64, HEAP / MOST);
            for len in [STEP, 2 * STEP, 65 * STEP, MOST] {
                assert_eq!(free.fit(len), None);
            }
            assert!(pieces(&free).is_empty());
            // The last page alone, then the last two.
            free.put(HEAP - STEP, STEP);
            assert_eq!(free.fit(STEP), Some(HEAP - STEP));
            assert_eq!(free.fit(2 * STEP), None);
            free.put(HEAP - 2 * STEP, STEP);
            assert_eq!(free.fit(2 * STEP), Some(HEAP - 2 * STEP));
            assert_eq!(free.fit(3 * STEP), None);
            free.cut(HEAP - 2 * STEP, 2 * STEP);
            for (at, len) in taken {
                free.put(at, len);
            }
            assert_eq!(pieces(&free), BTreeMap::from([(0, HEAP)]));
            assert_eq!(free.fit(MOST), Some(0));
        }
    }

    /// Runs that cross words, of every length up to the largest piece: the
    /// lowest run long enough is the one found, not a shorter one before it.
    #[test]
    fn the_lowest_run_long_enough_is_found_across_words() {
        for n in (1..=130).chain([191, 192, 193, 255, 256, 257, 511, 512]) {
            for start in [1usize, 62, 63, 64, 65, 127, 700] {
                let mut pages = PageBits::whole();
                pages.set(0, PAGES, false);
                if start + 2 * n >= 1400 {
                    continue;
                }
                // A run one page short, lower; then the run; then a longer one.
                if n > 1 {
                    pages.set(start, n - 1, true);
                }
                let at = start + n;
                pages.set(at, n, true);
                pages.set(1400, 600, true);
                assert_eq!(pages.fit(n), Some(at), "{n} pages from {start}");
                assert_eq!(pages.fit(601), None);
                assert_eq!(pages.fit(600), Some(1400));
            }
        }
    }

    /// Timing on a heap in many pieces (every other page free, one longer
    /// run at its end): printed, not asserted. `--nocapture` shows it.
    #[test]
    fn timing_on_a_heap_in_many_pieces() {
        let build = |bits: bool| {
            let mut free = Free::whole_but(bits, HEAP, HEAP - 16 * STEP);
            for page in (0..PAGES as u64 - 18).step_by(2) {
                free.put(page * STEP, STEP);
            }
            free
        };
        let mut line = String::new();
        for bits in [false, true] {
            let mut free = build(bits);
            assert_eq!(pieces(&free).len(), (PAGES - 18) / 2 + 1);
            const ROUNDS: u32 = 30_000;
            let mut sum = 0u64;
            // A search that finds nothing.
            let t = Instant::now();
            for _ in 0..ROUNDS {
                sum += std::hint::black_box(&free).fit(std::hint::black_box(17 * STEP)).unwrap_or(1);
            }
            let fails = t.elapsed();
            // A piece of two pages taken past every single page, and given back.
            let t = Instant::now();
            for _ in 0..ROUNDS {
                let at = std::hint::black_box(&free).fit(std::hint::black_box(2 * STEP)).unwrap();
                free.cut(at, 2 * STEP);
                free.put(at, 2 * STEP);
                sum += at;
            }
            let far = t.elapsed();
            // A single page taken and given back in the middle of the pieces.
            let t = Instant::now();
            for i in 0..ROUNDS {
                let at = u64::from(i % 1000) * 2 * STEP;
                free.cut(at, STEP);
                free.put(at, STEP);
                sum += at;
            }
            let single = t.elapsed();
            std::hint::black_box(sum);
            line += &format!(
                "\n  {}: failed search {:.1} ns, far fit with take and give {:.1} ns, one page taken and given {:.1} ns",
                if bits { "bitmap" } else { "map   " },
                fails.as_nanos() as f64 / f64::from(ROUNDS),
                far.as_nanos() as f64 / f64::from(ROUNDS),
                single.as_nanos() as f64 / f64::from(ROUNDS),
            );
        }
        println!("free pieces of a heap in 1,016 pieces, per operation over 30,000:{line}");
    }
}

#[cfg(test)]
mod placed_state_tests {
    use super::*;

    #[test]
    fn placed_buffers_are_created_as_d3d12_gives_them() {
        let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let rtas = D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE;
        assert_eq!(placed_state(Kind::Card, uav), D3D12_RESOURCE_STATE_COMMON);
        assert_eq!(placed_state(Kind::Card, rtas), rtas);
        assert_eq!(placed_state(Kind::Shared, rtas), D3D12_RESOURCE_STATE_COMMON);
        assert_eq!(placed_state(Kind::Upload, D3D12_RESOURCE_STATE_COMMON), D3D12_RESOURCE_STATE_GENERIC_READ);
        assert_eq!(placed_state(Kind::ReadBack, D3D12_RESOURCE_STATE_COMMON), D3D12_RESOURCE_STATE_COPY_DEST);
    }
}

#[cfg(test)]
mod memory_refusal_tests {
    use super::*;

    /// Out of memory pauses creation; the commit-limit codes do only with `LARP_COMMIT_GIVE_BACK=1`
    /// (the test reads the switch as the process has it); nothing else does.
    #[test]
    fn only_memory_refusals_pause_creation() {
        assert!(is_memory_refusal(HRESULT(crate::object::E_OUTOFMEMORY)));
        assert_eq!(is_memory_refusal(HRESULT(HR_COMMITMENT_LIMIT)), commit_give_back());
        assert_eq!(is_memory_refusal(HRESULT(HR_NOT_ENOUGH_MEMORY)), commit_give_back());
        assert!(!is_memory_refusal(HRESULT(0x887A_0005_u32 as i32)));
        if std::env::var_os("LARP_COMMIT_GIVE_BACK").is_none() {
            assert!(!commit_give_back());
        }
    }
}

/// VODKA 0.8.1's tests of the upload reserve (`LARP_UPLOAD_HEAP_RETAIN`) and of the upload heaps'
/// room (`LARP_HEAP_GROW_ONE`), on this module's forms.
#[cfg(test)]
mod vodka_port_tests {
    use super::*;

    #[test]
    fn ram_pressure_has_hysteresis_and_keeps_the_last_answer_without_a_look() {
        assert!(!ram_pressure(false, Some((4 << 30, 4 << 30))));
        assert!(ram_pressure(false, Some((1 << 30, 8 << 30))));
        assert!(ram_pressure(false, Some((8 << 30, (2 << 30) - 1))));
        // Low until 3 GiB are left again.
        assert!(ram_pressure(true, Some(((5 << 29), 8 << 30))));
        assert!(!ram_pressure(true, Some((3 << 30, 3 << 30))));
        assert!(ram_pressure(true, None));
        assert!(!ram_pressure(false, None));
    }

    #[test]
    fn upload_spares_shrink_under_pressure_and_shared_memory_use() {
        assert_eq!(upload_spares_under(8, false, Some((8 << 30, 8 << 30)), None, 8), 8);
        assert_eq!(upload_spares_under(8, false, None, Some([0, 0, 100, 76]), 8), 0);
        assert_eq!(upload_spares_under(8, false, None, Some([0, 0, 100, 75]), 8), 8);
        assert_eq!(upload_spares_under(8, true, Some((1 << 30, 4 << 30)), None, 8), 1);
        assert_eq!(upload_spares_under(8, true, Some(((1 << 30) - 1, 4 << 30)), None, 8), 0);
        assert_eq!(upload_spares_under(8, true, None, None, 8), 1);
        assert_eq!(upload_spares_under(8, true, None, None, 0), 0);
    }

    #[test]
    fn cold_spares_go_one_by_one_and_the_newest_stays_at_one() {
        let now = 100_000;
        let cold = Some(now - UPLOAD_IDLE_MS);
        let warm = Some(now - 1);
        assert!(trim_upload(1, warm, now, 0, true));
        assert!(trim_upload(2, warm, now, 1, false));
        assert!(!trim_upload(2, warm, now, 1, true));
        assert!(trim_upload(2, cold, now, 1, true));
        assert!(!trim_upload(2, cold, now, 8, false));
        assert!(trim_upload(3, cold, now, 8, false));
        assert!(!trim_upload(3, warm, now, 8, false));
        assert!(!trim_upload(3, None, now, 8, false));
    }

    #[test]
    fn the_last_spares_stay_when_memory_is_short() {
        const G: u64 = 1 << 30;
        let kept = |ram, left: u64, video, previous| upload_spares_kept(4, ram, Some((left, 8 * G)), video, previous);
        assert_eq!((kept(false, 8 * G, None, 4), kept(true, 2 * G - 1, None, 4), kept(true, G - 1, None, 2)), (4, 2, 1));
        assert_eq!(kept(true, G, Some([0, 0, 100, 76]), 2), 0);
        assert_eq!(kept(false, 8 * G, Some([0, 0, 100, 76]), 2), 0);
        assert_eq!((upload_spares_kept(4, true, None, None, 0), upload_spares_kept(4, true, None, None, 4)), (1, 2));
        let (now, cold, warm) = (100_000, Some(100_000 - UPLOAD_IDLE_MS), Some(99_999));
        // The one spare of a PC with less than 1 GiB left, cold or not, stays; so do two above that.
        assert!(!trim_upload_kept(1, cold, now, 1) && !trim_upload_kept(2, cold, now, 2) && !trim_upload_kept(2, cold, now, 4));
        assert!(trim_upload_kept(2, cold, now, 1) && trim_upload_kept(3, cold, now, 2) && trim_upload_kept(3, cold, now, 4));
        assert!(!trim_upload_kept(3, warm, now, 1) && !trim_upload_kept(3, None, now, 4));
        assert!(trim_upload_kept(1, warm, now, 0));
    }

    #[test]
    fn deferred_releases_are_bounded_and_refused_under_pressure() {
        let pending = AtomicU64::new(0);
        assert!(reserve_release(&pending, 128 << 20, false, None));
        assert!(reserve_release(&pending, 128 << 20, false, None));
        assert!(!reserve_release(&pending, 1, false, None));
        assert_eq!(pending.load(Ordering::Relaxed), MAX_DEFERRED_BYTES);
        pending.store(0, Ordering::Relaxed);
        assert!(!reserve_release(&pending, 1, true, None));
        let full = crate::cardmem::Figures { budget: 1000, system: 1000, used: 1000, shared: 0 };
        assert!(!reserve_release(&pending, 1, false, Some(full)));
        assert_eq!(pending.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn free_chunks_count_whole_pieces_in_either_form() {
        for bits in [false, true] {
            let mut free = Free::whole_but(bits, HEAP, 0);
            assert_eq!(free.chunks(MOST, 2), 2, "bits {bits}");
            assert_eq!(free.chunks(MOST, 8), HEAP / MOST, "bits {bits}");
            // Take all but one and a half pieces of MOST.
            free.cut(0, HEAP - MOST - MOST / 2);
            assert_eq!(free.chunks(MOST, 2), 1, "bits {bits}");
            // A hole of MOST at the start joins nothing: two.
            free.put(0, MOST);
            assert_eq!(free.chunks(MOST, 2), 2, "bits {bits}");
        }
    }
}
