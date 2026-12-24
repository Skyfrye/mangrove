//! Host textures for the textures the title places, cut from heaps that
//! stay.
//!
//! A committed texture is an allocation of the graphics kernel's on
//! Microsoft's runtime, and the title places textures by the thousand a
//! second while it streams: a capture of a drive had 171,774 of them in
//! 150 s at 0.31 ms each on the title's render thread, 72% of the time of
//! its long frames. A texture placed in a heap that
//! is there already asks the kernel for nothing.
//!
//! The heaps and their pieces are D3D12 Memory Allocator's (`d3d12ma/`,
//! built by `build.rs`), behind the functions here: heaps of [`BLOCK`]
//! bytes in two pools of the layer's, by what they may hold
//! (`d3d12ma/shim.cpp` has why the pools are the layer's and their heaps of
//! one size), and a piece taken back when the host destroys the texture
//! placed in it (the piece is the texture's private data).
//!
//! Whether a heap may be made for a texture is the budget's word
//! (`crate::cardmem::may_grow`): while the card's use with one more heap is
//! at or under the target, it may; from there a texture takes free space of
//! the heaps there are, which `crate::mips` holds free by dropping kept
//! textures. A texture that finds no room there has a heap made all the
//! same, counted: it is one the title shows. A texture larger than a heap
//! has a heap of its own, counted.
//!
//! A texture that takes 128 KiB or less at the default 64 KiB is placed
//! on 4 KiB instead where the host allows it and it then takes less
//! (`d3d12ma/shim.cpp` `on_4k`): the title streams tens of thousands of
//! textures smaller than 64 KiB, and at the default each takes that. They
//! have heaps of their own, so that their coming and going leaves the
//! larger textures' heaps whole spaces.
//! Counted with the budget's line (`crate::cardmem`).
//!
//! The layer lets a texture go only once the submissions that name
//! it have finished, so a piece is not taken again while the card may use
//! it. A piece holds what the texture before it held: the levels a
//! placement shows are uploaded before they are read
//! (`crate::texevents`).

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::core::{HRESULT, Interface};

unsafe extern "C" {
    fn larp_d3d12ma_create(device: *mut c_void, adapter: *mut c_void, block: u64, heaps: *mut *mut c_void) -> HRESULT;
    fn larp_d3d12ma_texture(
        heaps: *mut c_void,
        device: *mut c_void,
        desc: *const D3D12_RESOURCE_DESC,
        state: i32,
        grow: i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
        how: *mut u32,
        saved: *mut u64,
    ) -> HRESULT;
    fn larp_d3d12ma_bytes(heaps: *mut c_void, all: *mut u64, taken: *mut u64);
    fn larp_d3d12ma_blocks(heaps: *mut c_void, count: *mut u64, bytes: *mut u64);
    fn larp_d3d12ma_heap_of(texture: *mut c_void) -> u64;
    fn larp_d3d12ma_relocate(
        heaps: *mut c_void,
        device: *mut c_void,
        desc: *const D3D12_RESOURCE_DESC,
        state: i32,
        avoid: u64,
        texture: *mut *mut c_void,
        bytes: *mut u64,
        heap: *mut u64,
    ) -> HRESULT;
    fn larp_d3d12ma_sort(heaps: *mut c_void);
    fn larp_d3d12ma_pool_stats(heaps: *mut c_void, blocks: *mut u64, block_bytes: *mut u64, taken: *mut u64);
    fn larp_d3d12ma_give_back(on: i32);
    fn larp_d3d12ma_missed_lookup(on: i32);
    fn larp_d3d12ma_keep_empty(bytes: u64);
}

/// `LARP_KEEP_EMPTY_HEAPS=1` (off by default): while give-back mode runs under card-memory pressure
/// ([`give_back`]), the allocator keeps empty heaps of the pools up to half the room the card still has (at most 1 GiB)
/// instead of letting each go at once. The claim of the forks (LinkoArts-build c376cb7d95, VIvidia bbbc09be80, GPL-3.0)
/// is that the title reads a range seconds after its heap went back, which removes the device; not shown for our
/// own removals. More spill on 8 GB cards is the cost.
pub(crate) fn keep_empty_asked() -> bool {
    std::env::var("LARP_KEEP_EMPTY_HEAPS").is_ok_and(|v| v.trim() == "1")
}

/// The bytes of empty heaps to keep for `room` bytes the card still has: half of it, at most 1 GiB.
pub(crate) fn keep_empty_ceiling(room: u64) -> u64 {
    (room / 2).min(1 << 30)
}

/// Keeps empty heaps up to `bytes` in give-back mode (0: keeps none, as when the mode is on without this). Under
/// Windows commit pressure with `LARP_COMMIT_PRESSURE_HEAPS=1` no more than two heaps ([`crate::commitpressure`]).
pub(crate) fn keep_empty(bytes: u64) {
    ASKED_EMPTY.store(bytes, std::sync::atomic::Ordering::Relaxed);
    keep_empty_cut(bytes);
}

/// What [`keep_empty`] was last asked for.
static ASKED_EMPTY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn keep_empty_cut(bytes: u64) {
    let bytes = crate::commitpressure::empty_heaps_under(bytes, 2 * block(), crate::commitpressure::stored_heap_level());
    // SAFETY: a store to an atomic of the allocator's.
    unsafe { larp_d3d12ma_keep_empty(bytes) };
}

/// The level of Windows commit pressure changed: the heaps kept are cut or let back to what was asked.
pub(crate) fn recut_empty() {
    let asked = ASKED_EMPTY.load(std::sync::atomic::Ordering::Relaxed);
    if asked > 0 {
        keep_empty_cut(asked);
    }
}

#[cfg(test)]
mod keep_empty_tests {
    use super::keep_empty_ceiling;

    #[test]
    fn half_the_room_but_not_over_a_gibibyte() {
        assert_eq!(keep_empty_ceiling(0), 0);
        assert_eq!(keep_empty_ceiling(600 << 20), 300 << 20);
        assert_eq!(keep_empty_ceiling(8 << 30), 1 << 30);
    }
}

/// `LARP_TLSF_MISSED_LOOKUP=1` (off by default): the allocator's free-list search (TLSF) ends its worst-case walk
/// when the lookup of the larger bucket finds nothing, instead of walking every list again from list 1. The
/// result is the same, found sooner; it costs processor time while textures stream into fragmented heaps (160
/// lists walked against none in the fork's two-holes test, no milliseconds shown). Port of
/// clearfieldswimming_com/leonida 60f1bde54d, GPL-3.0.
fn missed_lookup_asked() -> bool {
    std::env::var("LARP_TLSF_MISSED_LOOKUP").is_ok_and(|v| v.trim() == "1")
}

/// Give-back mode (`crate::cardmem` `give_back`) begins or ends: while it
/// runs, a heap of the allocator's that empties is let go at once (it keeps
/// one empty heap a pool otherwise, but when the system's own budget is
/// passed).
pub(crate) fn give_back(on: bool) {
    if !on {
        keep_empty(0);
    }
    // SAFETY: a store to an atomic of the allocator's.
    unsafe { larp_d3d12ma_give_back(on.into()) };
}

/// The size of a heap of the pools': textures of up to this are cut from
/// such heaps (the allocator's own default size for its heaps).
pub(crate) const BLOCK: u64 = 64 << 20;
/// The heaps' size on a card whose budget is under
/// `crate::cardmem::SMALL_CARD`: a heap goes back to the system only when
/// it is empty, and a tester's 8 GB laptop (12-10) had 403 MB free in 20
/// part-filled heaps of 64 MB while its use stayed over the budget, until
/// the system moved memory out to the PC's and the card took 110 ms a frame.
/// Smaller heaps empty and go sooner.
const SMALL_BLOCK: u64 = 32 << 20;
/// The heaps' size this run ([`BLOCK`], [`SMALL_BLOCK`] on a small card,
/// or `LARP_TEXHEAP_MB`), set with the allocator.
static BLOCK_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(BLOCK);
/// The heaps' size this run.
pub(crate) fn block() -> u64 {
    BLOCK_NOW.load(std::sync::atomic::Ordering::Relaxed)
}

/// The allocator and its pools (the shim's `Heaps`), kept for the run.
struct Allocator(*mut c_void);
// SAFETY: D3D12 Memory Allocator's allocator is made for use from any
// thread (its own locks).
unsafe impl Send for Allocator {}
// SAFETY: as above.
unsafe impl Sync for Allocator {}

/// The base rest after a failed allocator make; repeated failures back off
/// exponentially (so a failure that does not go away costs one try a minute).
const RETRY_AFTER_MS: u64 = 1000;
/// The rest stops growing at a minute.
const MAX_RETRY_AFTER_MS: u64 = 60_000;

/// The rest after `failures` failed makes in a row.
fn retry_delay_ms(failures: u32) -> u64 {
    let shift = failures.saturating_sub(1).min(6);
    RETRY_AFTER_MS.saturating_mul(1u64 << shift).min(MAX_RETRY_AFTER_MS)
}

/// Whether a make may be tried at `now_ms`: the last failure was at `last_fail_ms`
/// (0: never failed).
fn retry_due(last_fail_ms: u64, failures: u32, now_ms: u64) -> bool {
    last_fail_ms == 0 || now_ms.saturating_sub(last_fail_ms) >= retry_delay_ms(failures)
}

/// Whether the current run of failed makes was already said at error level: the
/// retries say it at debug level, and a make that works lets the next failure be
/// loud again.
static MAKE_FAILURE_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The allocator: made at the first texture, kept for the run. A make that fails is
/// tried again after a rest ([`retry_delay_ms`]) instead of being cached as no
/// allocator for the whole run (a card short of memory at that moment would
/// otherwise get no placed texture ever). Makes are one at a time, and a placement
/// that asks while one runs waits for it, as it did behind the `OnceLock`.
///
/// Ported from larpcity/larp 47207067 (#4950), without its nonblocking asks.
struct AllocatorCell {
    allocator: OnceLock<Allocator>,
    making: std::sync::Mutex<()>,
    last_fail_ms: std::sync::atomic::AtomicU64,
    failures: std::sync::atomic::AtomicU32,
}

impl AllocatorCell {
    const fn new() -> Self {
        Self {
            allocator: OnceLock::new(),
            making: std::sync::Mutex::new(()),
            last_fail_ms: std::sync::atomic::AtomicU64::new(0),
            failures: std::sync::atomic::AtomicU32::new(0),
        }
    }

    fn get(&self) -> Option<&Allocator> {
        self.allocator.get()
    }

    /// The allocator, made now if it is not and the rest after a failure is over.
    fn get_or_make(&self, now: impl Fn() -> u64, make: impl FnOnce() -> Option<Allocator>) -> Option<&Allocator> {
        use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
        if let Some(a) = self.get() {
            return Some(a);
        }
        let due = || retry_due(self.last_fail_ms.load(Acquire), self.failures.load(Relaxed), now());
        if !due() {
            return None;
        }
        let _making = self.making.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(a) = self.get() {
            return Some(a);
        }
        if !due() {
            return None;
        }
        match make() {
            Some(a) => {
                self.failures.store(0, Relaxed);
                self.last_fail_ms.store(0, Release);
                let _ = self.allocator.set(a);
                self.get()
            }
            None => {
                self.failures.fetch_add(1, Relaxed);
                self.last_fail_ms.store(now().max(1), Release);
                None
            }
        }
    }
}

static ALLOCATOR: AllocatorCell = AllocatorCell::new();

/// Whether the allocator is made. Not while the first make is under way, nor
/// during the rest after a failed one.
pub(crate) fn allocator_ready() -> bool {
    ALLOCATOR.get().is_some()
}

/// Whether the pools take the small heaps ([`SMALL_BLOCK`]): a small card, or one with under
/// 4 GiB of its budget free when the first texture is made. A 10-12 GiB card that starts
/// crowded saw its budget fall below 10 GiB while streaming (11,175 -> 9,864 MB with 10,195 MB
/// in use), with the large heaps already chosen for the run. Port of vodka ad61e45 (#871),
/// GPL-3.0.
fn crowded_at_start(budget: u64, used: u64) -> bool {
    crate::cardmem::small_system(budget) || budget.saturating_sub(used) < 4 << 30
}

fn allocator(host: &crate::host::Host) -> Option<&'static Allocator> {
    ALLOCATOR.get_or_make(crate::host::now_ms, || {
        let asked = std::env::var("LARP_TEXHEAP_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        let small = host.video_memory().is_some_and(|[budget, used, ..]| crowded_at_start(budget, used));
        let size = match asked {
            Some(mb) if (4..=256).contains(&mb) => mb << 20,
            _ if small => SMALL_BLOCK,
            _ => BLOCK,
        };
        BLOCK_NOW.store(size, std::sync::atomic::Ordering::Relaxed);
        // SAFETY: plain queries and object creation; the allocator
        // holds the device and the adapter it is given.
        let made = unsafe {
            (|| -> windows::core::Result<Allocator> {
                let adapter: IDXGIAdapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
                    .EnumAdapterByLuid(host.device.GetAdapterLuid())?;
                let mut allocator = std::ptr::null_mut();
                if missed_lookup_asked() {
                    larp_d3d12ma_missed_lookup(1);
                }
                larp_d3d12ma_create(host.device.as_raw(), adapter.as_raw(), block(), &mut allocator).ok()?;
                Ok(Allocator(allocator))
            })()
        };
        match made {
            Ok(allocator) => {
                MAKE_FAILURE_LOGGED.store(false, std::sync::atomic::Ordering::Relaxed);
                tracing::info!(
                    "placed textures: host textures cut from D3D12 Memory Allocator's heaps of {} MB in the \
                     layer's pools, a heap made while the card's budget allows (LARP_TEXHEAP_MB sets the size)",
                    block() >> 20
                );
                Some(allocator)
            }
            Err(e) => {
                if MAKE_FAILURE_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    tracing::debug!(error = %e, "placed textures: no allocator for their host textures: none is made");
                } else {
                    tracing::error!(error = %e, "placed textures: no allocator for their host textures: none is made");
                }
                None
            }
        }
    })
}

/// A host texture of `desc` (the host's layout) in `state`, placed in a
/// piece of a heap of the allocator's (module comment: whether one may be
/// made for it). `None`, said once, if the allocator or the host refuses
/// it.
#[track_caller]
pub(crate) fn texture(
    host: &crate::host::Host,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    if crate::host::lost() {
        return None;
    }
    let allocator = allocator(host)?;
    let mut texture = std::ptr::null_mut();
    let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
    let grow = crate::cardmem::may_grow(block());
    // SAFETY: the allocator and the device are live; `desc` is a whole
    // description the caller holds; the out pointers are ours.
    let made = unsafe {
        larp_d3d12ma_texture(
            allocator.0,
            host.device.as_raw(),
            desc,
            state.0,
            grow.into(),
            &mut texture,
            &mut bytes,
            &mut how,
            &mut saved,
        )
    };
    if made.is_err() || texture.is_null() {
        // The allocator answered out of memory on a removed device: the
        // device's removal reason is asked.
        if made.is_err() && crate::host::creation_lost(&made.into(), "a placed texture's creation") {
            return None;
        }
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                error = %windows::core::Error::from(made),
                bytes,
                "placed textures: a host texture could not be placed in a heap: none is made (said once)"
            );
        });
        return None;
    }
    match how & 3 {
        1 => crate::cardmem::add(crate::cardmem::PAST_TARGET, 1),
        2 => crate::cardmem::add(crate::cardmem::OWN_HEAP, 1),
        _ => {}
    }
    crate::cardmem::add(crate::cardmem::PLACED, 1);
    if how & 4 != 0 {
        crate::cardmem::add(crate::cardmem::PLACED_SMALL, 1);
        crate::cardmem::add(crate::cardmem::PLACED_SMALL_SAVED, saved);
    }
    crate::made::at("texture placed in a heap", bytes);
    // SAFETY: a reference the call gave us.
    Some(unsafe { ID3D12Resource::from_raw(texture) })
}

/// The bytes of the heaps on the card and, of them, those in pieces taken
/// (the allocator's own counts); `None` before the first texture. A piece
/// given back is free space of its heap, for the next texture: the heap
/// itself goes back to the system only when it is empty, so letting
/// textures go lowers the second figure and, as a rule, not the card's
/// memory in use.
pub(crate) fn bytes() -> Option<[u64; 2]> {
    let allocator = ALLOCATOR.get()?;
    let (mut heaps, mut taken) = (0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe { larp_d3d12ma_bytes(allocator.0, &mut heaps, &mut taken) };
    Some([heaps, taken])
}

/// The pools' heaps, their count and bytes, and the bytes of all the
/// allocator's heaps (the rest are heaps of one texture); `None` before
/// the first texture. A pass over the heaps: for a line, not a frame.
pub(crate) fn blocks() -> Option<[u64; 3]> {
    let allocator = ALLOCATOR.get()?;
    let (mut count, mut pooled, mut all, mut taken) = (0u64, 0u64, 0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe {
        larp_d3d12ma_blocks(allocator.0, &mut count, &mut pooled);
        larp_d3d12ma_bytes(allocator.0, &mut all, &mut taken);
    }
    Some([count, pooled, all])
}

/// The heap of the allocator's that `texture` was cut from (its identity,
/// for `crate::texevents` `compact`); 0 for a texture that is not one of
/// the allocator's. A call into the runtime (the texture's private data):
/// once a texture.
pub(crate) fn heap_of(texture: &ID3D12Resource) -> u64 {
    // SAFETY: a live texture; the shim reads its private data only.
    unsafe { larp_d3d12ma_heap_of(texture.as_raw()) }
}

/// A texture of `desc` (the description, placement alignment included, of
/// the texture it is to replace) in the copy destination state, cut from
/// the free space of a heap there is of the same pool other than `avoid`:
/// with its bytes and its heap. `None`: no such room (no heap is made for
/// it), a target, or a texture larger than a heap. For the heaps'
/// compaction (`crate::texevents` `compact`; port of larpcity/larp PR
/// #5238 part 1); not counted with the placed textures.
pub(crate) fn relocate(
    host: &crate::host::Host,
    desc: &D3D12_RESOURCE_DESC,
    avoid: u64,
) -> Option<(ID3D12Resource, u64, u64)> {
    let allocator = ALLOCATOR.get()?;
    let mut texture = std::ptr::null_mut();
    let (mut bytes, mut heap) = (0u64, 0u64);
    // SAFETY: the allocator and the device are live; `desc` is a whole
    // description; the out pointers are ours.
    let made = unsafe {
        larp_d3d12ma_relocate(
            allocator.0,
            host.device.as_raw(),
            desc,
            windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COPY_DEST.0,
            avoid,
            &mut texture,
            &mut bytes,
            &mut heap,
        )
    };
    if made.is_err() || texture.is_null() {
        return None;
    }
    // SAFETY: a reference the call gave us.
    Some((unsafe { ID3D12Resource::from_raw(texture) }, bytes, heap))
}

/// Per pool (`[0]` textures that are no targets, `[1]` targets, `[2]` those
/// on 4 KiB): its heaps' count and bytes, and the bytes of the pieces taken
/// in them. `None` before the first texture. A pass over the heaps.
pub(crate) fn pool_stats() -> Option<[[u64; 3]; 3]> {
    let allocator = ALLOCATOR.get()?;
    let (mut blocks, mut bytes, mut taken) = ([0u64; 3], [0u64; 3], [0u64; 3]);
    // SAFETY: the allocator is live; three of each, ours.
    unsafe { larp_d3d12ma_pool_stats(allocator.0, blocks.as_mut_ptr(), bytes.as_mut_ptr(), taken.as_mut_ptr()) };
    Some(std::array::from_fn(|i| [blocks[i], bytes[i], taken[i]]))
}

/// Sorts the heaps of the pools a relocation cuts from by their free space,
/// least first, as the allocator looks at them (it keeps them only roughly
/// so): before a batch of [`relocate`], so that the heap being emptied is
/// looked at last.
pub(crate) fn sort_for_relocation() {
    let Some(allocator) = ALLOCATOR.get() else { return };
    // SAFETY: the allocator is live.
    unsafe { larp_d3d12ma_sort(allocator.0) };
}

#[cfg(test)]
mod crowded_tests {
    use super::crowded_at_start;

    #[test]
    fn crowded_cards_take_the_small_heaps() {
        const GIB: u64 = 1 << 30;
        // A 16 GB card with room: the large heaps.
        assert!(!crowded_at_start(15 * GIB, 2 * GIB));
        // A 12 GB card that starts with 8.5 GiB in use: the small heaps.
        assert!(crowded_at_start(11 * GIB, 8 * GIB + GIB / 2));
        // An 8 GB card: always small.
        assert!(crowded_at_start(7 * GIB, 0));
    }
}

/// A failed allocator make is tried again after a rest, not cached for the run
/// (ported from larpcity/larp 47207067, #4950).
#[cfg(test)]
mod retry_tests {
    use super::{AllocatorCell, Allocator, MAX_RETRY_AFTER_MS, RETRY_AFTER_MS, retry_delay_ms, retry_due};
    use std::cell::Cell;

    #[test]
    fn the_rest_doubles_to_a_minute() {
        assert_eq!(retry_delay_ms(0), RETRY_AFTER_MS);
        assert_eq!(retry_delay_ms(1), RETRY_AFTER_MS);
        assert_eq!(retry_delay_ms(2), 2 * RETRY_AFTER_MS);
        assert_eq!(retry_delay_ms(4), 8 * RETRY_AFTER_MS);
        assert_eq!(retry_delay_ms(7), MAX_RETRY_AFTER_MS);
        assert_eq!(retry_delay_ms(u32::MAX), MAX_RETRY_AFTER_MS);
        assert!(retry_due(0, 5, 0));
        assert!(!retry_due(10, 1, 10 + RETRY_AFTER_MS - 1));
        assert!(retry_due(10, 1, 10 + RETRY_AFTER_MS));
    }

    #[test]
    fn a_failed_make_is_tried_again_after_the_rest_and_a_made_one_is_kept() {
        let cell = AllocatorCell::new();
        let tries = Cell::new(0);
        let now = Cell::new(5_000u64);
        let fail = || {
            tries.set(tries.get() + 1);
            None
        };
        assert!(cell.get_or_make(|| now.get(), fail).is_none());
        assert_eq!(tries.get(), 1);
        // In the rest: no try.
        now.set(5_000 + RETRY_AFTER_MS - 1);
        assert!(cell.get_or_make(|| now.get(), || panic!("tried during the rest")).is_none());
        // After it: tried, and works.
        now.set(5_000 + RETRY_AFTER_MS);
        assert!(cell.get_or_make(|| now.get(), || Some(Allocator(std::ptr::null_mut()))).is_some());
        assert!(cell.get().is_some());
        // Made: never made again.
        assert!(cell.get_or_make(|| now.get(), || panic!("made twice")).is_some());
    }
}
