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
#[derive(Clone, Copy, PartialEq, Eq)]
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
        if error != Some(HRESULT(crate::object::E_OUTOFMEMORY)) {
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

static POOLS: Mutex<[Pool; 4]> =
    Mutex::new([const { Pool { heaps: Vec::new(), creation: HeapCreation::Ready(0) } }; 4]);

/// Buffers placed, buffers given back, pieces lost (a buffer that took no
/// private data), heaps released.
static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn pools() -> std::sync::MutexGuard<'static, [Pool; 4]> {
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
#[track_caller]
fn take(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let size = heap_size(kind);
    if len > size {
        return None;
    }
    let attempt = {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        let fullest = pool
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let at = h.free.fit(len)?;
                Some((h.free_bytes, i, at))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, at)) = fullest
            && let Some(h) = pool.heaps[i].as_mut()
        {
            h.free.cut(at, len);
            h.free_bytes -= len;
            return Some((h.heap.clone(), i, at));
        }
        pool.creation.begin(Instant::now)?
    };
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
    let made = unsafe { device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        // Before the pools' lock: it may end the run.
        if let Err(e) = &made
            && crate::host::creation_lost(e, "a heap of placed buffers' creation")
        {
            return None;
        }
        let error = made.err().map(|e| e.code());
        let notice = pools()[kind as usize].creation.failed(attempt, error, Instant::now);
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
    let made = Heap { heap: heap.clone(), free: Free::whole_but(free_bitmap(), size, len), free_bytes: size - len, size };
    let mut pools = pools();
    let pool = &mut pools[kind as usize];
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
fn give(kind: usize, heap: usize, at: u64, len: u64) {
    put_back(kind, heap, at, len);
    COUNT[1].fetch_add(1, Ordering::Relaxed);
}

/// A piece free again: joined with the free pieces beside it. A heap it
/// leaves empty is released unless it is its kind's spare (module comment,
/// "Heaps go back").
fn put_back(kind: usize, heap: usize, at: u64, len: u64) {
    let released = {
        let mut pools = pools();
        let pool = &mut pools[kind];
        let Some(Some(h)) = pool.heaps.get_mut(heap) else { return };
        h.free_bytes += len;
        h.free.put(at, len);
        // Empty heaps kept besides this one: one of each kind, more upload ones
        // with `LARP_UPLOAD_SPARE_HEAPS=n` (a load's mip landings let 128 MiB
        // upload heaps go and make them again by the dozen, each creation
        // holding the driver's lock that every other creation waits for).
        // None of the card's in give-back mode (`crate::cardmem::giving_back`).
        let spare = if kind == Kind::Upload as usize {
            upload_spares()
        } else if kind == Kind::Card as usize && crate::cardmem::giving_back() {
            0
        } else {
            1
        };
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
        let place = if kind == Kind::Card as usize { crate::hostmem::Place::Card } else { crate::hostmem::Place::Pc };
        crate::hostmem::heap_of_pieces_gone(place, h.size);
        COUNT[3].fetch_add(1, Ordering::Relaxed);
        drop(h);
    }
}

/// Lets go every empty heap of the card's (the spare too), for give-back mode
/// (`crate::cardmem::giving_back`, which also keeps [`put_back`] from keeping
/// a spare while it runs): their bytes.
pub(crate) fn let_go_card_spares() -> u64 {
    let gone: Vec<Heap> = {
        let mut pools = pools();
        let pool = &mut pools[Kind::Card as usize];
        pool.heaps.iter_mut().filter(|h| h.as_ref().is_some_and(Heap::empty)).filter_map(Option::take).collect()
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
            give(piece.kind as usize, piece.heap, piece.at, piece.len);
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
    let (heap, number, at) = take(device, kind, len)?;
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
        give(kind as usize, number, at, len);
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
}

impl Drop for Tiles {
    fn drop(&mut self) {
        crate::hostmem::piece_back(self.pool, self.kind.place(), self.len);
        put_back(self.kind as usize, self.number, self.at, self.len);
    }
}

/// A piece of `len` bytes (whole 64 KiB tiles, at most the largest piece a buffer is cut from)
/// of a heap of `kind` for `pool`, with no buffer in it; `None` where it is larger or no heap
/// has room and none can be made.
pub(crate) fn tiles(device: &ID3D12Device, kind: Kind, pool: crate::hostmem::Pool, len: u64) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) || len > MOST {
        return None;
    }
    let (heap, number, at) = take(device, kind, len)?;
    crate::hostmem::piece(pool, kind.place(), len);
    Some(Tiles { heap, number, at, len, kind, pool })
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

/// [`fill_line`]'s words for the card's heaps of `free` free bytes each.
fn fill_words(free: &[u64], size: u64) -> String {
    let mb = |b: u64| b >> 20;
    let by = fill_buckets(free, size);
    format!(
        "placed-buffer heaps on the card (LARP_HEAP_FILL_LOG=1): {} heaps of {} MB, {} MB free in them: under a quarter \
         full {} heaps ({} MB free), a quarter to a half {} ({}), a half to three quarters {} ({}), three quarters and \
         over {} ({}); {} wholly empty; a heap goes back to the system only when it is empty",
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
    let free: Vec<u64> = pools()[Kind::Card as usize].heaps.iter().flatten().map(|h| h.free_bytes).collect();
    Some(fill_words(&free, heap_size(Kind::Card)))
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
        let line = fill_words(&[HEAP / 2, HEAP / 8], HEAP);
        assert!(line.contains("2 heaps of 128 MB, 80 MB free in them"));
        assert!(line.contains("a half to three quarters 1 (64)"));
        assert!(line.contains("three quarters and over 1 (16)"));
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
