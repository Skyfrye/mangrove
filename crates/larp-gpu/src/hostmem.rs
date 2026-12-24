//! The memory the layer takes on the host device, by pool: what each pool
//! holds now, in every build, for a log line ([`second`]) and the
//! performance panel (`crate::overlay::perf`).
//!
//! A pool is a purpose, as one tuning memory names it ([`Pool`]); the
//! maker of a resource names the pool, as a parameter of the function that
//! makes it (`Host::uav_buffer` and its kin, `crate::heaps::buffer`). Each
//! count says where the memory lies ([`Place`], from the heap's
//! properties): the card's own memory (heap types DEFAULT and GPU_UPLOAD,
//! a custom heap in pool L1) or the PC's (UPLOAD, READBACK, the custom
//! write-back heap of `Host::shared_buffer`).
//!
//! What is counted, and its bytes:
//! - A committed resource ([`committed`]): a buffer's width on 64 KiB (the
//!   step D3D12 places a buffer on), a texture's `GetResourceAllocationInfo`
//!   size.
//! - A heap used whole by one maker ([`heap`]): its size. A resource placed
//!   in it takes nothing more (`Host::uav_buffer_from`).
//! - A piece of a heap of `crate::heaps`' ([`piece`]): the piece's length,
//!   in the maker's pool; the heaps themselves ([`heap_of_pieces`]) are
//!   counted apart, and what pieces do not take of them is their free
//!   space.
//! - The textures the title places (`crate::texheap`): D3D12 Memory
//!   Allocator's own counts of its heaps and of the pieces taken, read when
//!   the account is read; the pieces are [`Pool::Streamed`], the rest of
//!   those heaps is free space.
//!
//! What is done with the account, the card's budget and what each pool
//! gives up for it, is `crate::cardmem`; its figures end the line.
//!
//! So the pools on the card and the free space of the layer's heaps there
//! are the card's memory the layer took. The system's count of the card's
//! memory in use (`Host::video_memory_groups`) less that is memory nothing
//! here names: the runtime's and the driver's own, DLSS's, the swap chain,
//! pipelines, descriptor and query heaps (not counted: small, and their
//! memory is the host's to lay out).
//!
//! A count ends when the host destroys the object: a private-data object of
//! the resource's or the heap's ([`Tag`]), which the host releases then, as
//! `crate::host`'s `Gone` and `crate::heaps`' pieces are; no release path
//! has to know of the account. A piece of `crate::heaps` is taken out by
//! that module's own private data, so a piece costs two atomic adds and
//! nothing else. The counts are atomics, read without a lock of the
//! layer's by the panel four times a second ([`now`]).

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// What memory is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Pool {
    /// The textures the title places in its memory and streams: pieces of
    /// D3D12 Memory Allocator's heaps (`crate::texheap`), the kept mip
    /// textures among them (`crate::mips`).
    Streamed = 0,
    /// The title's texture objects (its render targets and the other
    /// textures it makes as objects, `crate::resource` `host_texture`),
    /// their depth twins and the buffers copies between twins and aliased
    /// textures go through.
    Textures,
    /// Host copies of title memory (`crate::shadow`): buffers on the card,
    /// windows mapped on the card or in the PC's memory, buffer objects'
    /// copies, the hashes of copies' pieces on the card.
    Copies,
    /// The title's graphics heap fed on the card (`crate::heapfeed`,
    /// `Host::uav_buffer_in_heap`).
    FedHeap,
    /// The buffers streamed geometry is cut from (`crate::pieces`).
    Geometry,
    /// Ray tracing (`crate::rt`): structures, scratch, the positions' pool,
    /// decoded inputs, instance arrays, counts.
    RayTracing,
    /// What binding takes: the lists' scratch chunks and constants on the
    /// card, indirect work's budget and arguments, the shift table
    /// (`crate::descriptor::host`), the walks' directory and tables
    /// (`crate::memory`), buffers a list's copy goes through.
    Bind,
    /// Frame generation's own textures (`crate::dlssfg`).
    FrameGen,
    /// The sharpening pass's copy of the upscaled picture (`crate::sharpen`).
    Sharpen,
    /// DLSS Ray Reconstruction's guides (`crate::rr`).
    RayReconstruction,
    /// Upload and staging memory the CPU fills for the card to read.
    Upload,
    /// Memory the card writes for the CPU to read: read-back buffers,
    /// textures' read-back buffers (`crate::copyback`), what shaders wrote
    /// to copies fetched back, occlusion query results.
    ReadBack,
    /// Diagnostics and timing: time stamps, the pass recorder, captures.
    Diagnostics,
    /// The heaps the title's alias pool's host copies share
    /// (`crate::poolheap`); without sharing those copies are with the
    /// texture objects and the title memory copies.
    AliasPool,
}

/// Every pool, in [`Pool`]'s order.
pub(crate) const POOLS: [Pool; 14] = [
    Pool::Streamed,
    Pool::Textures,
    Pool::Copies,
    Pool::FedHeap,
    Pool::Geometry,
    Pool::RayTracing,
    Pool::Bind,
    Pool::FrameGen,
    Pool::Sharpen,
    Pool::RayReconstruction,
    Pool::Upload,
    Pool::ReadBack,
    Pool::Diagnostics,
    Pool::AliasPool,
];
const N: usize = POOLS.len();

impl Pool {
    /// Its name in the log line and on the panel (20 characters at most).
    pub(crate) fn name(self) -> &'static str {
        match self {
            Pool::Streamed => "streamed textures",
            Pool::Textures => "texture objects",
            Pool::Copies => "title memory copies",
            Pool::FedHeap => "fed graphics heap",
            Pool::Geometry => "geometry pieces",
            Pool::RayTracing => "ray tracing",
            Pool::Bind => "bind scratch, tables",
            Pool::FrameGen => "frame generation",
            Pool::Sharpen => "sharpening",
            Pool::RayReconstruction => "ray reconstruction",
            Pool::Upload => "upload, staging",
            Pool::ReadBack => "read-backs",
            Pool::Diagnostics => "diagnostics",
            Pool::AliasPool => "alias pool, shared",
        }
    }
}

/// Where memory lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Place {
    /// The card's own memory.
    Card = 0,
    /// The PC's memory.
    Pc = 1,
}

/// Where a heap of `heap`'s properties lies.
pub(crate) fn place_of(heap: &D3D12_HEAP_PROPERTIES) -> Place {
    match heap.Type {
        D3D12_HEAP_TYPE_DEFAULT | D3D12_HEAP_TYPE_GPU_UPLOAD => Place::Card,
        D3D12_HEAP_TYPE_CUSTOM if heap.MemoryPoolPreference == D3D12_MEMORY_POOL_L1 => Place::Card,
        _ => Place::Pc,
    }
}

/// Bytes alive by pool and place: committed resources, heaps used whole,
/// pieces of `crate::heaps`' heaps (not `crate::texheap`'s, read at
/// [`now`]).
static BYTES: [[AtomicU64; 2]; N] = [const { [const { AtomicU64::new(0) }; 2] }; N];
/// `crate::heaps`' heaps by place, and the bytes of their pieces taken.
static HEAPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static IN_HEAPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Of [`IN_HEAPS`] on the card, by pool (for `LARP_HEAP_FILL_LOG`'s line).
static CARD_PIECES: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

/// The pieces of the card's heaps of placed buffers by pool, in MB, and the
/// bytes of the host copies' own heaps beside the copies alive in them.
fn card_pieces_words() -> String {
    let pools: Vec<String> = POOLS
        .iter()
        .filter_map(|&p| {
            let b = CARD_PIECES[p as usize].load(Ordering::Relaxed);
            (b > 0).then(|| format!("{} {}", p.name(), b >> 20))
        })
        .collect();
    let (owned, owned_kept) = crate::ownedslab::counts();
    let (objects, objects_kept) = crate::ownedslab::object_counts();
    let [.., released] = crate::heaps::counts();
    // Mirrored copies placed in shared heaps (`LARP_SHADOW_SLABS=1`), only when there are some.
    let (mirrored, mirrored_kept) = crate::ownedslab::shared_counts();
    let mut mirrored = if mirrored_kept > 0 {
        format!(", mirrored copies {} MB in {} MB of the PC's", mirrored >> 20, mirrored_kept >> 20)
    } else {
        String::new()
    };
    // Standing pieces for them (`LARP_COPY_SLABS=1`), only when there are some.
    let (slab_heaps, slab_bytes, _, slab_used, slab_released) = crate::copyslab::summary();
    if slab_heaps > 0 {
        mirrored += &format!(
            ", standing pieces {slab_used} in use in {slab_heaps} heaps of {} MB ({slab_released} heaps released)",
            slab_bytes >> 20
        );
    }
    format!(
        "{released} heaps released since the start; pieces in those heaps, MB: {}; owned copies {} MB in {} MB of heaps of their own, buffer objects' {} in {}{mirrored}",
        pools.join(", "),
        owned >> 20,
        owned_kept >> 20,
        objects >> 20,
        objects_kept >> 20
    )
}
/// Objects that took no private data, so are not counted (said once).
static UNTAGGED: AtomicU64 = AtomicU64::new(0);
/// Counted objects and pieces alive by pool and place (for the memory
/// report, `crate::memreport`).
static OBJECTS: [[AtomicU64; 2]; N] = [const { [const { AtomicU64::new(0) }; 2] }; N];

/// Counted objects and pieces alive by pool and place.
pub(crate) fn objects() -> [[u64; 2]; N] {
    std::array::from_fn(|p| [0, 1].map(|i| OBJECTS[p][i].load(Ordering::Relaxed)))
}

fn add(pool: Pool, place: Place, bytes: u64) {
    BYTES[pool as usize][place as usize].fetch_add(bytes, Ordering::Relaxed);
}

fn sub(pool: usize, place: usize, bytes: u64) {
    BYTES[pool][place].fetch_sub(bytes, Ordering::Relaxed);
}

/// `resource`, made committed in a heap of `heap`'s properties, is counted
/// into `pool` until the host destroys it.
pub(crate) fn committed(pool: Pool, heap: &D3D12_HEAP_PROPERTIES, resource: &ID3D12Resource) {
    // SAFETY: a plain query of a live resource.
    let desc = unsafe { resource.GetDesc() };
    let bytes = if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        desc.Width.next_multiple_of(64 << 10)
    } else {
        let Some(host) = crate::host::host() else { return };
        // SAFETY: a plain query on a live device.
        unsafe { host.device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes }
    };
    let key = crate::pieces::census_on().then(|| {
        format!(
            "{} {:?} {}x{}x{} levels {} format {} flags {:#x}",
            pool.name(),
            place_of(heap),
            desc.Width,
            desc.Height,
            desc.DepthOrArraySize,
            desc.MipLevels,
            desc.Format.0,
            desc.Flags.0
        )
    });
    if let Some(k) = &key {
        census_note(k.clone(), bytes, true);
    }
    if bytes >= 4 << 20 && crate::pieces::census_on() {
        tracing::info!(
            "census: a committed object of {} MB for {} ({:?}): {}x{}x{} levels {} format {} flags {:#x}",
            bytes >> 20,
            pool.name(),
            place_of(heap),
            desc.Width,
            desc.Height,
            desc.DepthOrArraySize,
            desc.MipLevels,
            desc.Format.0,
            desc.Flags.0
        );
    }
    tag(resource, pool, place_of(heap), bytes, key);
}

/// The census (`LARP_PIECES_CENSUS=1`): objects and heap pieces made since
/// the start, by kind: (count, bytes).
static CENSUS: std::sync::Mutex<Option<std::collections::HashMap<String, (u64, u64, i64, i64)>>> =
    std::sync::Mutex::new(None);

fn census_note(key: String, bytes: u64, made: bool) {
    let mut g = CENSUS.lock().unwrap_or_else(|e| e.into_inner());
    let e = g.get_or_insert_with(Default::default).entry(key).or_default();
    if made {
        e.0 += 1;
        e.1 += bytes;
        e.2 += 1;
        e.3 += bytes as i64;
    } else {
        e.2 -= 1;
        e.3 -= bytes as i64;
    }
}

/// The census's largest kinds by bytes made since the start, one line.
fn census_line() -> String {
    let g = CENSUS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(m) = g.as_ref() else { return String::new() };
    let mut v: Vec<_> = m.iter().collect();
    v.sort_by(|a, b| b.1.3.cmp(&a.1.3));
    v.iter()
        .take(45)
        .map(|(k, (n, b, ln, lb))| format!("{k}: {ln} alive {} MB ({n} made, {} MB)", lb >> 20, b >> 20))
        .collect::<Vec<_>>()
        .join("; ")
}

/// `heap`, made for `pool` and used whole by it, is counted into it until
/// the host destroys it.
pub(crate) fn heap(pool: Pool, heap: &ID3D12Heap) {
    // SAFETY: a plain query of a live heap.
    let desc = unsafe { heap.GetDesc() };
    if desc.SizeInBytes >= 4 << 20 && crate::pieces::census_on() {
        tracing::info!("census: a heap of {} MB for {} ({:?})", desc.SizeInBytes >> 20, pool.name(), place_of(&desc.Properties));
    }
    let key = crate::pieces::census_on().then(|| format!("{} {:?} heap of {} MB", pool.name(), place_of(&desc.Properties), desc.SizeInBytes >> 20));
    if let Some(k) = &key {
        census_note(k.clone(), desc.SizeInBytes, true);
    }
    tag(heap, pool, place_of(&desc.Properties), desc.SizeInBytes, key);
}

/// A heap of `crate::heaps`' of `bytes` was made at `place`;
/// [`heap_of_pieces_gone`] when it is released.
pub(crate) fn heap_of_pieces(place: Place, bytes: u64) {
    HEAPS[place as usize].fetch_add(bytes, Ordering::Relaxed);
}

/// The bytes of `crate::heaps`' heaps at `place`.
pub(crate) fn heaps_of_pieces(place: Place) -> u64 {
    HEAPS[place as usize].load(Ordering::Relaxed)
}

/// A heap [`heap_of_pieces`] counted was released.
pub(crate) fn heap_of_pieces_gone(place: Place, bytes: u64) {
    HEAPS[place as usize].fetch_sub(bytes, Ordering::Relaxed);
}

/// A piece of `bytes` of a heap of `crate::heaps`' at `place` was taken for
/// `pool`; [`piece_back`] when it is given back.
pub(crate) fn piece(pool: Pool, place: Place, bytes: u64) {
    if crate::pieces::census_on() {
        census_note(format!("{} {:?} piece of {} KiB", pool.name(), place, bytes >> 10), bytes, true);
    }
    add(pool, place, bytes);
    OBJECTS[pool as usize][place as usize].fetch_add(1, Ordering::Relaxed);
    IN_HEAPS[place as usize].fetch_add(bytes, Ordering::Relaxed);
    if place == Place::Card {
        CARD_PIECES[pool as usize].fetch_add(bytes, Ordering::Relaxed);
    }
}

/// A piece [`piece`] counted was given back.
pub(crate) fn piece_back(pool: Pool, place: Place, bytes: u64) {
    if crate::pieces::census_on() {
        census_note(format!("{} {:?} piece of {} KiB", pool.name(), place, bytes >> 10), bytes, false);
    }
    sub(pool as usize, place as usize, bytes);
    OBJECTS[pool as usize][place as usize].fetch_sub(1, Ordering::Relaxed);
    IN_HEAPS[place as usize].fetch_sub(bytes, Ordering::Relaxed);
    if place == Place::Card {
        CARD_PIECES[pool as usize].fetch_sub(bytes, Ordering::Relaxed);
    }
}

/// Counts `bytes` at `place` into `pool` until the host destroys `object`.
fn tag(object: &ID3D12Object, pool: Pool, place: Place, bytes: u64, census: Option<String>) {
    let tag = Box::into_raw(Box::new(Tag { methods: &METHODS, refs: AtomicU32::new(1), pool, place, bytes, census }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(tag.cast()) };
    // Counted first: the host may release the tag at once on a refusal.
    add(pool, place, bytes);
    OBJECTS[pool as usize][place as usize].fetch_add(1, Ordering::Relaxed);
    // SAFETY: a plain call on a live object; the host takes a reference of
    // its own and releases it when it destroys the object.
    if let Err(e) = unsafe { object.SetPrivateDataInterface(&KEY, &unknown) } {
        // `unknown` goes here and takes the bytes out again.
        if UNTAGGED.fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::warn!(error = %e, pool = pool.name(), bytes, "memory account: a host object takes no private data and is not counted (said once; counted)");
        }
    }
}

/// A counted object's pool, place and bytes: private data of the object, a
/// minimal COM object (its first field the table of `IUnknown`'s three
/// methods) whose last release takes the bytes out.
#[repr(C)]
struct Tag {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: Pool,
    place: Place,
    bytes: u64,
    /// The census's kind (`LARP_PIECES_CENSUS=1`).
    census: Option<String>,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Tag::query, add_ref: Tag::add_ref, release: Tag::release };

/// The key of a [`Tag`] in an object's private data.
const KEY: GUID = GUID::from_u128(0x2b7e_41c9_d305_4a86_b1f2_6c0e_93a5_d71b);

impl Tag {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Tag`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Tag::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Tag`.
        unsafe { &*this.cast::<Tag>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Tag`.
        let left = unsafe { &*this.cast::<Tag>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `tag`.
            let tag = unsafe { Box::from_raw(this.cast::<Tag>()) };
            sub(tag.pool as usize, tag.place as usize, tag.bytes);
            if let Some(k) = tag.census {
                census_note(k, tag.bytes, false);
            }
            OBJECTS[tag.pool as usize][tag.place as usize].fetch_sub(1, Ordering::Relaxed);
        }
        left
    }
}

/// The account as it stands.
pub(crate) struct Account {
    /// Bytes by pool and place.
    pub(crate) pools: [[u64; 2]; N],
    /// The free space of the layer's heaps by place, and of it what is in
    /// the streamed textures' heaps (on the card).
    pub(crate) free: [u64; 2],
    pub(crate) streamed_free: u64,
}

impl Account {
    /// What the layer took at `place`: its pools and its heaps' free space.
    pub(crate) fn total(&self, place: Place) -> u64 {
        self.pools.iter().map(|p| p[place as usize]).sum::<u64>() + self.free[place as usize]
    }

    /// The pools at `place` with bytes, largest first.
    pub(crate) fn largest(&self, place: Place) -> Vec<(Pool, u64)> {
        let mut pools: Vec<(Pool, u64)> =
            POOLS.iter().map(|&p| (p, self.pools[p as usize][place as usize])).filter(|&(_, b)| b > 0).collect();
        pools.sort_by_key(|&(_, b)| std::cmp::Reverse(b));
        pools
    }
}

/// Reads the account: atomics, and D3D12 Memory Allocator's own counts
/// (`crate::texheap::bytes`, under the allocator's budget lock, which it
/// writes only when it asks the system for the budget; no lock of the
/// layer's).
pub(crate) fn now() -> Account {
    let mut pools = [[0u64; 2]; N];
    for (p, bytes) in pools.iter_mut().zip(&BYTES) {
        *p = [0, 1].map(|i| bytes[i].load(Ordering::Relaxed));
    }
    let free_of = |i: usize| HEAPS[i].load(Ordering::Relaxed).saturating_sub(IN_HEAPS[i].load(Ordering::Relaxed));
    let mut free = [free_of(0), free_of(1)];
    let [heaps, taken] = crate::texheap::bytes().unwrap_or_default();
    let streamed_free = heaps.saturating_sub(taken);
    pools[Pool::Streamed as usize][Place::Card as usize] += taken;
    free[Place::Card as usize] += streamed_free;
    Account { pools, free, streamed_free }
}

/// When the line of [`after_reset`] is due (ms of `crate::host::now_ms`; 0: none), and the
/// alias pool's heaps' MB when the title's frame reset began.
static RESET_LINE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The resets seen.
static RESETS: AtomicU64 = AtomicU64::new(0);

fn alias_pool_mb() -> u64 {
    BYTES[Pool::AliasPool as usize][Place::Card as usize].load(Ordering::Relaxed) >> 20
}

/// The title's frame reset begins (a graphics setting or the upscaler's mode changed, or the start).
pub(crate) fn frame_reset(now_ms: u64) {
    RESETS.fetch_add(1, Ordering::Relaxed);
    RESET_LINE[1].store(alias_pool_mb(), Ordering::Relaxed);
    RESET_LINE[0].store(now_ms.max(1) + 10_000, Ordering::Relaxed);
}

/// Asked at a submission: 10 s after a frame reset, once, what the alias pool's shared heaps hold.
/// More than one pool's worth, and more at each reset, is an old pool that something still keeps
/// (`LARP_ALIAS_POOL_EVICT=1` clears what does).
pub(crate) fn after_reset(now_ms: u64) {
    let due = RESET_LINE[0].load(Ordering::Relaxed);
    if due == 0 || now_ms < due || RESET_LINE[0].compare_exchange(due, 0, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let heaps = OBJECTS[Pool::AliasPool as usize][Place::Card as usize].load(Ordering::Relaxed);
    tracing::info!(
        "frame reset {}: 10 s later the alias pool's shared heaps hold {} MB in {heaps} heaps, {} MB as it began",
        RESETS.load(Ordering::Relaxed),
        alias_pool_mb(),
        RESET_LINE[1].load(Ordering::Relaxed)
    );
}

/// The title's write-combined heap's allocator object, 0 until named
/// ([`title_wc_heap`]).
static TITLE_WC_HEAP: AtomicU64 = AtomicU64::new(0);

/// Names the title's write-combined heap's allocator (the object's address;
/// `larp_game::hooks::Capacities::wc_heap_allocator`), for the line's
/// reading of how full that heap is: the title stops at a break when an
/// allocation finds no room in it.
pub fn title_wc_heap(allocator: usize) {
    TITLE_WC_HEAP.store(allocator as u64, Ordering::Relaxed);
}

/// The title's write-combined heap as its allocator counts it: bytes
/// handed out, the heap's size, and the largest allocation made so far.
/// Zeros before the title made the heap.
fn title_wc_heap_use() -> Option<[u64; 3]> {
    let allocator = TITLE_WC_HEAP.load(Ordering::Relaxed) as usize;
    if allocator == 0 {
        return None;
    }
    // SAFETY: a static object of the title's image, named by the build's
    // table; three aligned u64 fields the title writes under its own lock,
    // read here as figures for a log line.
    Some([88, 48, 128].map(|at| unsafe { ((allocator + at) as *const u64).read_volatile() }))
}

/// How often the line is written.
const EVERY: Duration = Duration::from_secs(30);
/// How often it is written at INFO where `LARP_MEM_LOG` is not set.
const EVERY_UNASKED: Duration = Duration::from_secs(60);

/// When the line was last written, in milliseconds from [`START`]; whether
/// the card's use was above its budget at the last look.
static START: OnceLock<Instant> = OnceLock::new();
static WRITTEN: AtomicU64 = AtomicU64::new(0);
static OVER: AtomicBool = AtomicBool::new(false);

/// `LARP_MEM_LOG`: emit the host-memory pool breakdown at `INFO` level every
/// `n` seconds (`1` = 30 s, `<n>` = `n.max(5)` s; `0` = DEBUG-only). Unset:
/// every [`EVERY_UNASKED`], so a tester's log has where the card's memory
/// went.
fn info_every_ms() -> Option<u64> {
    static CADENCE: OnceLock<Option<u64>> = OnceLock::new();
    *CADENCE.get_or_init(|| {
        let Ok(v) = std::env::var("LARP_MEM_LOG") else {
            return Some(EVERY_UNASKED.as_millis() as u64);
        };
        let n = v.trim().parse::<u64>().ok()?;
        if n == 0 {
            return None;
        }
        let secs = if n == 1 { EVERY.as_secs() } else { n.max(5) };
        Some(secs.saturating_mul(1000))
    })
}

/// Once a second (the frame line's): writes the account's line every
/// [`EVERY`] (or `LARP_MEM_LOG` seconds at INFO), and at once when the card's
/// use first passes its budget.
pub(crate) fn second() {
    let info_ms = info_every_ms();
    let debug_on = tracing::enabled!(tracing::Level::DEBUG);
    let groups = crate::host::host().and_then(|h| h.video_memory_groups());
    // The reservation and the watch of what the system moved off the card
    // (`crate::cardmem::second`): a move, or the window going out of front
    // or coming back, writes the line at once and at INFO.
    let asked = crate::cardmem::second(groups, self::now().total(Place::Pc));
    if info_ms.is_none() && !debug_on && !asked {
        return;
    }
    let start = *START.get_or_init(Instant::now);
    let now = start.elapsed().as_millis() as u64;
    let over = groups.is_some_and(|[own, _]| own[1] > own[0]);
    let was_over = OVER.swap(over, Ordering::Relaxed);
    let passed = over && !was_over;
    let cadence = info_ms.unwrap_or(EVERY.as_millis() as u64);
    if !passed && !asked && now < WRITTEN.load(Ordering::Relaxed) + cadence {
        return;
    }
    WRITTEN.store(now, Ordering::Relaxed);
    line(groups, passed, info_ms.is_some() || asked || passed);
}

/// `LARP_MEM_DETAIL=1` (off): beside the account's line, what ray tracing's
/// memory and the alias pool's heaps are made of (`=2`: also each member of the
/// alias pool's layout with the pages under it, `crate::poolheap`).
fn detail_on() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var("LARP_MEM_DETAIL").is_ok_and(|v| v == "1" || v == "2"));
    *ON
}

/// The account's line. The kept mip textures' bytes in it are read under
/// the mip handles' lock (`crate::mips::kept_bytes`): once a line, not by
/// the panel.
fn line(groups: Option<[[u64; 4]; 2]>, passed: bool, as_info: bool) {
    if detail_on() {
        tracing::info!("memory detail, MB: {}; {}", crate::rt::memory_detail(), crate::poolheap::memory_detail());
    }
    let mb = |b: u64| b >> 20;
    let a = now();
    let kept = crate::mips::kept_bytes();
    let list = |place: Place| {
        a.largest(place)
            .iter()
            .map(|&(p, b)| {
                if p == Pool::Streamed {
                    format!("{} {} (kept mip textures {})", p.name(), mb(b), mb(kept))
                } else {
                    format!("{} {}", p.name(), mb(b))
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let card = a.total(Place::Card);
    let system = groups.map_or_else(
        || "the system reports no figures".to_owned(),
        |[own, shared]| {
            format!(
                "the system's count: the card's own memory in use {} of a budget of {}, the PC's shared with the card in \
                 use {} of {}; on the card and in no pool (the runtime's and the driver's, DLSS's, the swap chain, \
                 pipelines, descriptor heaps): {}",
                mb(own[1]),
                mb(own[0]),
                mb(shared[1]),
                mb(shared[0]),
                (own[1] as i64 - card as i64) / (1 << 20)
            )
        },
    );
    let msg = format!(
        "the layer's memory on the host device, MB{}: on the card {}: {}; free in the layer's heaps there {} (of it in the \
         streamed textures' heaps {}); in the PC's memory {}: {}; free in the layer's heaps there {}; {}{}{}{}",
        if passed { ", as the card's use passes its budget" } else { "" },
        mb(card),
        list(Place::Card),
        mb(a.free[0]),
        mb(a.streamed_free),
        mb(a.total(Place::Pc)),
        list(Place::Pc),
        mb(a.free[1]),
        system,
        match title_wc_heap_use() {
            Some([used, size, largest]) if size > 0 => format!(
                "; the title's write-combined heap: {} of {} handed out, its largest allocation {}{}",
                mb(used),
                mb(size),
                mb(largest),
                match crate::wcdemand::figures() {
                    Some(([now, most, outside, refused], [commits, commit_ms, decommits, decommit_ms])) => format!(
                        ", committed for it {} (at most {}), {outside} pages committed for an access outside an \
                         allocation, {refused} commits refused, {commits:.1} commits ({commit_ms:.3} ms) and \
                         {decommits:.1} decommits ({decommit_ms:.3} ms) a frame",
                        mb(now),
                        mb(most)
                    ),
                    None => ", committed whole".to_owned(),
                }
            ),
            _ => String::new(),
        },
        match UNTAGGED.load(Ordering::Relaxed) {
            0 => String::new(),
            n => format!("; {n} objects not counted (they took no private data)"),
        },
        crate::cardmem::line(&a, kept)
    );
    if as_info {
        tracing::info!("{msg}");
        if let Some(fill) = crate::heaps::fill_line() {
            tracing::info!("{fill}");
            tracing::info!("{}", card_pieces_words());
        }
        let moves = crate::sparse::moves_words();
        if !moves.is_empty() {
            tracing::info!("{moves}");
        }
        if crate::pieces::census_on()
            && let Some(c) = crate::pieces::census()
        {
            tracing::info!("{c}");
            let (live, kept) = crate::ownedslab::counts();
            tracing::info!("census: owned copies placed in shared heaps: {} MB alive, {} MB of heaps kept", live >> 20, kept >> 20);
            let used: Vec<u64> = crate::host::SCRATCH_USED.iter().map(|a| a.load(Ordering::Relaxed)).collect();
            let alive: Vec<u64> = crate::host::ALIVE.iter().map(|a| a.load(Ordering::Relaxed)).collect();
            tracing::info!(
                "census: list scratch: chunks alive {} ({} MB), of them kept for the next list {} ({} MB); lists' use \
                 at their reset so far: {} none, {} <= 64 KiB, {} <= 256 KiB, {} <= 4 MiB, {} more, the most {} KiB",
                alive[1],
                alive[2] >> 20,
                alive[3],
                alive[4] >> 20,
                used[0],
                used[1],
                used[2],
                used[3],
                used[4],
                used[5] >> 10
            );
            if crate::ownedslab::bufobj() {
                let (live, kept) = crate::ownedslab::object_counts();
                tracing::info!("census: buffer objects' copies placed in their heaps: {} MB alive, {} MB of heaps kept", live >> 20, kept >> 20);
            }
            tracing::info!("census: alive now, the largest kinds: {}", census_line());
        }
    } else {
        tracing::debug!("{msg}");
    }
}
