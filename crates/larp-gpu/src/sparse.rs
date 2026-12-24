//! Buffers whose card memory follows their use: ray tracing's structure memory and positions'
//! pool (`crate::rt`) and the buffers of streamed geometry's pieces (`crate::pieces`), named by
//! addresses that must not change but used in a part of their size.
//!
//! A [`Sparse`] is a D3D12 reserved buffer (`CreateReservedResource`): its address range is its
//! whole size, and card memory is mapped into it chunk by chunk, a chunk a whole number of
//! 64 KiB tiles (`ID3D12CommandQueue::UpdateTileMappings`, whose ranges count "in tiles (not
//! bytes)"; a reserved resource may "have tiles from multiple heaps"). The memory of a chunk is
//! a piece of a heap of `crate::heaps` (kind `Card`, [`crate::heaps::Tiles`]), counted in the
//! memory account (`crate::hostmem`, the pool of the buffer's [`Class`]) while the chunk holds
//! it and back in the heaps when it does not. A buffer's layout is row-major, reserved or not, so its bytes
//! are where a whole buffer's are.
//!
//! Reserved resources need tiled resources tier 1 (`D3D12_FEATURE_D3D12_OPTIONS`); below it
//! they "cannot be used, not even for buffers". There, or where the creation fails,
//! [`Sparse::new`] makes nothing and the caller makes the buffer whole.
//!
//! "Mappings start off all NULL when a resource is initially created", and on tier 1 "GPU
//! reads or writes to NULL mappings are undefined": nothing may touch a chunk that is not
//! mapped. So what uses bytes of a buffer holds a [`Span`] of them ([`Sparse::span`]): each
//! chunk it touches counts one more user, and a chunk with no memory takes its piece then, at
//! the call, so that a want of heap memory is known where the work can still be refused. The
//! span's drop counts the users down. A chunk is unmapped (no memory), taken (its piece, the
//! mapping not yet on a queue) or mapped. A taken chunk whose users go to none gives its piece
//! back at once: nothing on a queue maps it. A mapped chunk with no user for [`IDLE_US`] is
//! unmapped: a structure freed and another built in its place a frame later costs no queue
//! operation. Idle chunks are unmapped together, at most every [`UNMAP_BATCH_US`] unless
//! [`IDLE_FLUSH_THRESHOLD`] of them stand idle: each send that unmaps waits the graphics queue
//! behind every compute flight in the air (`Host::tiles_send`), and chunks going idle one by
//! one cost such a wait each (DelusionFix #615).
//!
//! Acceleration structures (the ray-tracing specification, "Acceleration structure memory
//! restrictions"): "if a tile is ever mapped into an ASB and a non-ASB simultaneously ... this
//! is an error", so a piece is in one buffer at a time: it goes back to the heaps only after
//! its mapping to NULL has run ([`send`]), and a buffer that ends maps its chunks to NULL
//! before its pieces go. "Mapping a tile into or out of an acceleration structure invalidates
//! that tile's contents": a chunk is mapped before the first build into it, and unmapped only
//! with no user, so with no structure that lies in it.
//!
//! The queue operations ([`send`], from `Host::submit` beside the layer's other sends, ahead of
//! the submission's lists and under the submission lock): every taken chunk is mapped, on the
//! graphics queue, the send marked so that every compute submission from here on goes behind
//! it; every chunk to be unmapped is mapped to NULL there, behind every compute flight in the
//! air, and its piece goes back once the submission has finished (`crate::host::retire`). All
//! of a buffer's mappings go to the one queue, so they run in the order they were decided. A
//! span taken while a list is recorded has its chunks mapped at the start of the next
//! submission, whichever it is, ahead of that submission's lists; the list is submitted then or
//! later, behind the mapping in the graphics queue's order or by the compute queue's wait for
//! the sends.
//!
//! The pieces' buffers ([`Class::Geometry`]) are written from the copy queue (a piece's bytes
//! going up, `Host::pieces_send`), which nothing above orders against the graphics queue. So
//! every send that maps a chunk of theirs is followed by a signal of a fence of its own on the
//! graphics queue (`Host::geometry_tiles_sent`), and the copy queue waits for it before the
//! copies of that submission or any later one (`Host::copies_behind_tiles`): a copy into a
//! piece runs with the piece's chunks mapped. An unmapping needs no such wait: a chunk is
//! unmapped only when no piece holds it, and one a piece takes after that is mapped anew, behind
//! the unmapping on the same queue. A copy queued for a piece released since
//! may run with its chunk unmapped, and is dropped there: such a buffer is reserved only from
//! tier 2, where "writes to NULL mappings are discarded" and reads of them give zeros (a read
//! rounded up past a piece's end may reach a chunk with no memory).
//!
//! Lock order: [`SPARSE`] is taken under any of `crate::rt`'s locks (a span dropped with a
//! structure's record, a range of the positions' pool, what a top level holds or what a heap
//! slot shows, under the lock of what held it) and under `crate::pieces`' state (a piece's
//! span taken and dropped), never before one; under it only the heaps'
//! lock is taken (a chunk's piece taken or given back), and under that the list of what was
//! made (`crate::made`, a new heap). The submission lock is held around
//! [`send`] and never taken under [`SPARSE`]; nothing is retired under it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

/// D3D12's tile.
const TILE: u64 = D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES as u64;

/// How long a mapped chunk stands with no user before it is unmapped, in microseconds.
const IDLE_US: u64 = 2_000_000;

/// The least time between two sends that unmap idle chunks, in microseconds (module comment).
const UNMAP_BATCH_US: u64 = 500_000;

/// Idle chunks queued from which those due are unmapped at the next send, without waiting
/// for [`UNMAP_BATCH_US`].
const IDLE_FLUSH_THRESHOLD: usize = 64;

/// What a buffer is for, for the counts.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// The positions' pool.
    Positions = 0,
    /// The title's structure memory.
    Structures = 1,
    /// The buffers of streamed geometry's pieces.
    Geometry = 2,
}

/// How many [`Class`]es there are.
const CLASSES: usize = 3;

impl Class {
    /// The pool of the memory account its chunks' memory is counted in.
    fn pool(self) -> crate::hostmem::Pool {
        match self {
            Class::Positions | Class::Structures => crate::hostmem::Pool::RayTracing,
            Class::Geometry => crate::hostmem::Pool::Geometry,
        }
    }

    /// The lane of the card's heaps its chunks' memory is taken from (`crate::heaps::Lane`).
    fn lane(self) -> crate::heaps::Lane {
        match self {
            Class::Positions => crate::heaps::Lane::Positions,
            Class::Structures => crate::heaps::Lane::Structures,
            Class::Geometry => crate::heaps::Lane::Geometry,
        }
    }

    /// The least tiled resources tier a buffer of it is reserved at: where nothing touches a
    /// chunk that is not mapped, the first; where a read or a late write may (module comment,
    /// the pieces' buffers), the second.
    fn tier(self) -> i32 {
        match self {
            Class::Positions | Class::Structures => D3D12_TILED_RESOURCES_TIER_1.0,
            Class::Geometry => D3D12_TILED_RESOURCES_TIER_2.0,
        }
    }
}

/// A reserved buffer, mapped where it is used. Its memory is let go when the last holder drops
/// it: the owner and every [`Span`] of it.
pub(crate) struct Sparse {
    id: u64,
    resource: ID3D12Resource,
    width: u64,
    /// A chunk's bytes: whole tiles.
    chunk: u64,
    class: Class,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Sparse {}
// SAFETY: as above.
unsafe impl Sync for Sparse {}

/// Chunks `first` to `last` of a [`Sparse`] in use: mapped from the next submission on, and not
/// unmapped while the span is held.
pub(crate) struct Span {
    sparse: Arc<Sparse>,
    first: u32,
    last: u32,
}

/// A chunk with memory: its users, its piece, whether its mapping was sent, and since when it
/// has had no user (the time its last user went, in [`crate::host::now_us`]'s microseconds).
struct Chunk {
    users: u32,
    tiles: crate::heaps::Tiles,
    mapped: bool,
    idle_at: Option<u64>,
}

/// A buffer alive, by its id: its chunks with memory, by index. `dead`: its owner and spans are
/// gone; its mapped chunks are mapped to NULL at the next [`send`], then it goes.
struct Entry {
    resource: ID3D12Resource,
    chunk: u64,
    width: u64,
    class: Class,
    chunks: BTreeMap<u32, Chunk>,
    dead: bool,
}

/// The buffers alive and the work for the next [`send`]: chunks taken (to be mapped), chunks
/// whose last user went (by that time, oldest first; one used again since is passed over), and
/// buffers ended with chunks mapped; when the last send that unmapped idle chunks ran.
struct Registry {
    buffers: BTreeMap<u64, Entry>,
    next: u64,
    to_map: BTreeSet<(u64, u32)>,
    idle: VecDeque<(u64, u64, u32)>,
    dead: Vec<u64>,
    last_idle_flush: u64,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Registry {}

static SPARSE: Mutex<Registry> = Mutex::new(Registry {
    buffers: BTreeMap::new(),
    next: 0,
    to_map: BTreeSet::new(),
    idle: VecDeque::new(),
    dead: Vec::new(),
    last_idle_flush: 0,
});

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    SPARSE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether [`send`] has work at once (chunks to map, buffers ended): set under [`SPARSE`]'s
/// lock, read without it.
static WORK_PENDING: AtomicBool = AtomicBool::new(false);

/// When [`send`] next unmaps idle chunks, in [`crate::host::now_us`]'s microseconds
/// ([`idle_due`]; `u64::MAX`: none idle): set under [`SPARSE`]'s lock, read without it, so a
/// submission with nothing due takes no lock.
static NEXT_IDLE_US: AtomicU64 = AtomicU64::new(u64::MAX);

/// When the idle chunks `idle` (oldest first) are next to be unmapped: the oldest's due time,
/// but not before [`UNMAP_BATCH_US`] after the last send that unmapped some (at
/// `last_flush`), unless [`IDLE_FLUSH_THRESHOLD`] stand idle. `u64::MAX` with none.
fn idle_due(idle: &VecDeque<(u64, u64, u32)>, last_flush: u64) -> u64 {
    idle.front().map_or(u64::MAX, |&(at, _, _)| {
        let due = at.saturating_add(IDLE_US);
        if idle.len() >= IDLE_FLUSH_THRESHOLD { due } else { due.max(last_flush.saturating_add(UNMAP_BATCH_US)) }
    })
}

/// The device's tiled resources tier, asked once (-1: not yet).
static TIER: AtomicI32 = AtomicI32::new(-1);

/// Per [`Class`]: reserved buffers alive, their bytes, bytes of chunks with memory, chunks
/// mapped; buffers made whole in place of reserved ones and spans refused for want of heap
/// memory, since the start; chunks mapped and unmapped since the last report.
static BUFFERS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static RESERVED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static HELD: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static MAPPED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static WHOLE: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static REFUSED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static MAPS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static UNMAPS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];

/// The device's tiled resources tier (0 where it is not known).
fn tier(device: &ID3D12Device) -> i32 {
    let known = TIER.load(Ordering::Relaxed);
    if known >= 0 {
        return known;
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a struct of its size.
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32)
    };
    let mut tier = if asked.is_ok() { options.TiledResourcesTier.0 } else { 0 };
    // `LARP_RT_WHOLE`: the buffers are made whole whatever the device has, for a frame
    // capture: a replay builds the structures again in buffers it maps itself, and one of a
    // capture with reserved buffers stopped the card in a structure build (NVIDIA Nsight
    // Graphics 2026.4 under Proton; whether the mappings are why is not shown).
    if tier >= D3D12_TILED_RESOURCES_TIER_1.0 && std::env::var_os("LARP_RT_WHOLE").is_some() {
        tracing::info!(
            tier,
            "LARP_RT_WHOLE: ray tracing's structure memory and positions' pool are made whole although the host \
             device has tiled resources"
        );
        tier = 0;
        TIER.store(tier, Ordering::Relaxed);
        return tier;
    }
    TIER.store(tier, Ordering::Relaxed);
    if tier < D3D12_TILED_RESOURCES_TIER_1.0 {
        tracing::warn!(
            tier,
            "no tiled resources on the host device: ray tracing's structure memory and positions' pool and the buffers of \
             streamed geometry are made whole"
        );
    } else {
        tracing::info!(
            tier,
            "tiled resources on the host device: ray tracing's structure memory and positions' pool are reserved buffers, \
             mapped where they are used; the buffers of streamed geometry too from tier 2"
        );
    }
    tier
}

/// A buffer of `class` was made whole where a reserved one was asked for (counted).
pub(crate) fn whole(class: Class) {
    WHOLE[class as usize].fetch_add(1, Ordering::Relaxed);
}

impl Sparse {
    /// A reserved buffer of `size` bytes (on `chunk`, whole tiles) starting in `state`, with
    /// unordered access, nothing mapped. `None` below the tiled resources tier its class needs
    /// ([`Class::tier`]) or where it cannot be made (said once): the caller makes the buffer
    /// whole.
    pub(crate) fn new(size: u64, chunk: u64, state: D3D12_RESOURCE_STATES, class: Class) -> Option<Arc<Sparse>> {
        let host = crate::host::host()?;
        if tier(&host.device) < class.tier() || chunk == 0 || !chunk.is_multiple_of(TILE) {
            return None;
        }
        let width = size.max(1).next_multiple_of(chunk);
        if width / chunk > u64::from(u32::MAX) {
            return None;
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: width,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer.
        let r = unsafe { host.device.CreateReservedResource(&desc, state, None, &mut made) };
        let Some(resource) = r.as_ref().ok().and(made) else {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(error = ?r.err(), size, "a reserved buffer could not be made: made whole instead (said once)");
            });
            return None;
        };
        let id = {
            let mut r = registry();
            let id = r.next;
            r.next += 1;
            r.buffers.insert(
                id,
                Entry { resource: resource.clone(), chunk, width, class, chunks: BTreeMap::new(), dead: false },
            );
            id
        };
        BUFFERS[class as usize].fetch_add(1, Ordering::Relaxed);
        RESERVED[class as usize].fetch_add(width, Ordering::Relaxed);
        Some(Arc::new(Sparse { id, resource, width, chunk, class }))
    }

    /// The buffer (its width the size asked for, on its chunk).
    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.resource
    }

    /// A span of the `len` bytes at `at` (from its start): every chunk they touch counts a user
    /// more, and one with no memory takes a piece of a heap now. `None` (counted, said once)
    /// where a piece cannot be had: nothing is taken. `None` too for bytes past its end (not
    /// reached: its users' ranges lie in it).
    pub(crate) fn span(self: &Arc<Self>, at: u64, len: u64) -> Option<Span> {
        if at >= self.width {
            return None;
        }
        let end = (at + len.max(1)).min(self.width);
        let (first, last) = ((at / self.chunk) as u32, ((end - 1) / self.chunk) as u32);
        let host = crate::host::host()?;
        let mut r = registry();
        let Registry { buffers, to_map, .. } = &mut *r;
        let entry = buffers.get_mut(&self.id)?;
        for c in first..=last {
            if let Some(k) = entry.chunks.get_mut(&c) {
                k.users += 1;
                k.idle_at = None;
                continue;
            }
            match crate::heaps::tiles(&host.device, crate::heaps::Kind::Card, self.class.lane(), self.class.pool(), self.chunk) {
                Some(tiles) => {
                    entry.chunks.insert(c, Chunk { users: 1, tiles, mapped: false, idle_at: None });
                    to_map.insert((self.id, c));
                    HELD[self.class as usize].fetch_add(self.chunk, Ordering::Relaxed);
                }
                None => {
                    if c > first {
                        release(&mut r, self.id, first, c - 1);
                    }
                    REFUSED[self.class as usize].fetch_add(1, Ordering::Relaxed);
                    static SAID: std::sync::Once = std::sync::Once::new();
                    SAID.call_once(|| {
                        tracing::warn!(
                            bytes = self.chunk,
                            "no heap memory for a chunk of a reserved buffer: what would use it is refused (said once, \
                             counted)"
                        );
                    });
                    return None;
                }
            }
        }
        if !r.to_map.is_empty() {
            WORK_PENDING.store(true, Ordering::Release);
        }
        Some(Span { sparse: self.clone(), first, last })
    }
}

impl Drop for Sparse {
    /// Its chunks that are not mapped give their pieces back now; those mapped are mapped to
    /// NULL at the next [`send`], and the buffer goes then. (No span of it is left: each holds
    /// it.)
    fn drop(&mut self) {
        let ended = {
            let mut r = registry();
            let Some(entry) = r.buffers.get_mut(&self.id) else { return };
            let before = entry.chunks.len() as u64;
            entry.chunks.retain(|_, k| k.mapped);
            let freed = before - entry.chunks.len() as u64;
            HELD[self.class as usize].fetch_sub(freed * self.chunk, Ordering::Relaxed);
            if entry.chunks.is_empty() {
                RESERVED[self.class as usize].fetch_sub(self.width, Ordering::Relaxed);
                BUFFERS[self.class as usize].fetch_sub(1, Ordering::Relaxed);
                r.buffers.remove(&self.id).map(|e| e.resource)
            } else {
                entry.dead = true;
                r.dead.push(self.id);
                WORK_PENDING.store(true, Ordering::Release);
                None
            }
        };
        // (a submission running now may have used it)
        if let Some(resource) = ended {
            crate::host::retire(resource);
        }
    }
}

impl Span {
    /// Its chunks: the buffer's id, the first and the last.
    pub(crate) fn chunks(&self) -> (u64, u32, u32) {
        (self.sparse.id, self.first, self.last)
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        release(&mut registry(), self.sparse.id, self.first, self.last);
    }
}

/// Chunks `first` to `last` of buffer `id` count a user less (under [`SPARSE`]'s lock). One
/// left with none gives its piece back if it is not mapped (nothing on a queue maps it), else
/// stands idle from now.
fn release(r: &mut Registry, id: u64, first: u32, last: u32) {
    let Registry { buffers, to_map, idle, last_idle_flush, .. } = r;
    let Some(entry) = buffers.get_mut(&id) else { return };
    let now = crate::host::now_us();
    let mut went_idle = false;
    for c in first..=last {
        let Some(k) = entry.chunks.get_mut(&c) else { continue };
        k.users = k.users.saturating_sub(1);
        if k.users > 0 {
            continue;
        }
        if k.mapped {
            k.idle_at = Some(now);
            idle.push_back((now, id, c));
            went_idle = true;
        } else {
            entry.chunks.remove(&c);
            to_map.remove(&(id, c));
            HELD[entry.class as usize].fetch_sub(entry.chunk, Ordering::Relaxed);
        }
    }
    if went_idle {
        NEXT_IDLE_US.store(idle_due(idle, *last_idle_flush), Ordering::Release);
    }
}

/// A mapping to send: tiles of `resource` from `tile`, `tiles` of them, to a heap's tiles from
/// the second of `heap`, or to NULL.
struct Op {
    resource: ID3D12Resource,
    tile: u32,
    tiles: u32,
    heap: Option<(ID3D12Heap, u32)>,
}

/// The buffers' queue operations, ahead of the lists of the submission being prepared
/// (`Host::submit`, under the submission lock): every taken chunk mapped; every chunk idle for
/// [`IDLE_US`] (in batches, [`idle_due`]), and every mapped chunk of a buffer that ended,
/// mapped to NULL, its piece going back once this submission has finished (and an ended
/// buffer with it). With nothing to map, no buffer ended and no idle chunk due, it takes no
/// lock.
pub(crate) fn send(host: &crate::host::Host) {
    if !WORK_PENDING.load(Ordering::Acquire) {
        let next = NEXT_IDLE_US.load(Ordering::Acquire);
        if next == u64::MAX || crate::host::now_us() < next {
            return;
        }
    }
    let now = crate::host::now_us();
    let (mut maps, mut unmaps) = (Vec::new(), Vec::new());
    // Whether a chunk of the pieces' buffers is among those mapped (module comment).
    let mut geometry = false;
    // Whether any mapping or unmapping is of the pieces' buffers, which the copy queue writes.
    let mut geometry_any = false;
    let mut back: Vec<crate::heaps::Tiles> = Vec::new();
    let mut ended: Vec<ID3D12Resource> = Vec::new();
    {
        let mut r = registry();
        let Registry { buffers, to_map, idle, dead, last_idle_flush, .. } = &mut *r;
        for (id, c) in std::mem::take(to_map) {
            let Some(e) = buffers.get_mut(&id) else { continue };
            let Some(k) = e.chunks.get_mut(&c) else { continue };
            if k.mapped {
                continue;
            }
            k.mapped = true;
            geometry |= e.class == Class::Geometry;
            geometry_any |= e.class == Class::Geometry;
            let tiles = (e.chunk / TILE) as u32;
            maps.push(Op {
                resource: e.resource.clone(),
                tile: c * tiles,
                tiles,
                heap: Some((k.tiles.heap().clone(), (k.tiles.at() / TILE) as u32)),
            });
            MAPPED[e.class as usize].fetch_add(1, Ordering::Relaxed);
            MAPS[e.class as usize].fetch_add(1, Ordering::Relaxed);
        }
        // The idle chunks due, in a batch ([`idle_due`]); with a buffer ended, its unmapping
        // is sent now, and they go with it.
        let batch = !dead.is_empty()
            || idle.len() >= IDLE_FLUSH_THRESHOLD
            || now >= last_idle_flush.saturating_add(UNMAP_BATCH_US);
        let mut unmapped_idle = false;
        while batch && let Some(&(at, id, c)) = idle.front() {
            if at.saturating_add(IDLE_US) > now {
                break;
            }
            idle.pop_front();
            let Some(e) = buffers.get_mut(&id).filter(|e| !e.dead) else { continue };
            if !e.chunks.get(&c).is_some_and(|k| k.mapped && k.users == 0 && k.idle_at == Some(at)) {
                continue;
            }
            let Some(k) = e.chunks.remove(&c) else { continue };
            geometry_any |= e.class == Class::Geometry;
            let tiles = (e.chunk / TILE) as u32;
            unmaps.push(Op { resource: e.resource.clone(), tile: c * tiles, tiles, heap: None });
            back.push(k.tiles);
            let class = e.class as usize;
            MAPPED[class].fetch_sub(1, Ordering::Relaxed);
            UNMAPS[class].fetch_add(1, Ordering::Relaxed);
            HELD[class].fetch_sub(e.chunk, Ordering::Relaxed);
            unmapped_idle = true;
        }
        if unmapped_idle {
            *last_idle_flush = now;
        }
        for id in std::mem::take(dead) {
            let Some(e) = buffers.remove(&id) else { continue };
            geometry_any |= e.class == Class::Geometry;
            let (tiles, class) = ((e.chunk / TILE) as u32, e.class as usize);
            for (c, k) in e.chunks {
                unmaps.push(Op { resource: e.resource.clone(), tile: c * tiles, tiles, heap: None });
                back.push(k.tiles);
                MAPPED[class].fetch_sub(1, Ordering::Relaxed);
                UNMAPS[class].fetch_add(1, Ordering::Relaxed);
                HELD[class].fetch_sub(e.chunk, Ordering::Relaxed);
            }
            RESERVED[class].fetch_sub(e.width, Ordering::Relaxed);
            BUFFERS[class].fetch_sub(1, Ordering::Relaxed);
            ended.push(e.resource);
        }
        WORK_PENDING.store(!to_map.is_empty() || !dead.is_empty(), Ordering::Release);
        NEXT_IDLE_US.store(idle_due(idle, *last_idle_flush), Ordering::Release);
    }
    // The copy queue writes other chunks of the pieces' buffers while the graphics queue maps
    // or unmaps theirs. D3D12's debug layer calls a mapping of a resource while another queue
    // has writes to it in the air a race (message 1047; larp-amd issue 698 saw 41 of them
    // before a page fault on an RX 9070 XT): the graphics queue goes behind the copies sent so
    // far first. The copy queue only waits for mappings signalled before this, so neither
    // waits for the other. `LARP_TILES_AFTER_COPIES=0` leaves it out.
    if geometry_any && (!unmaps.is_empty() || !maps.is_empty()) && tiles_after_copies() {
        host.tiles_behind_copies();
    }
    if !unmaps.is_empty() {
        host.tiles_send(true, |queue| update(queue, &mut unmaps));
    }
    if !maps.is_empty() {
        host.tiles_send(false, |queue| update(queue, &mut maps));
    }
    if geometry {
        host.geometry_tiles_sent();
    }
    // The buffers before their pieces: no buffer left maps a piece given back.
    if !back.is_empty() || !ended.is_empty() {
        crate::host::retire((ended, back));
    }
}

/// `LARP_TILE_COMPACT` (off by default; needs `LARP_HEAP_LANES=1`): the chunks of the lanes
/// whose pieces may move (`crate::heaps::Lane::movable`: streamed geometry's chunks and the
/// positions' pool's) are moved out of their emptiest heap into the free space of the lane's
/// fuller heaps, so that it empties and goes back to the system ([`moves`]). `1` or `near`:
/// while the card's use is within [`NEAR`] of the layer's target, or give-back mode runs;
/// `always`: whatever the use (a test). While near, no card lane keeps an empty heap as a spare
/// ([`near_now`]; the spares kept are let go on coming near).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Compact {
    Off,
    Near,
    Always,
}

/// [`Compact`] for a value of `LARP_TILE_COMPACT`, with the lanes on or not.
fn compact_from(value: Option<&str>, lanes: bool) -> Compact {
    match value.map(str::trim) {
        _ if !lanes => Compact::Off,
        Some("1") | Some("near") => Compact::Near,
        Some("always") => Compact::Always,
        _ => Compact::Off,
    }
}

/// [`Compact`] as the run has it (read once, said once).
fn compact() -> Compact {
    static MODE: std::sync::OnceLock<Compact> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var("LARP_TILE_COMPACT").ok();
        let lanes = crate::heaps::lanes_on();
        let mode = compact_from(value.as_deref(), lanes);
        if value.is_some() && mode == Compact::Off && !lanes {
            tracing::warn!("tile moves: LARP_TILE_COMPACT needs LARP_HEAP_LANES=1; off");
        } else if mode != Compact::Off {
            tracing::info!(
                ?mode,
                "tile moves on (LARP_TILE_COMPACT): chunks of streamed geometry and of the positions' pool move out of \
                 the emptiest heap of their lane into the free space of the others, a copy of their bytes and a new \
                 mapping at the same address, so that the heap empties and goes back; {}",
                if mode == Compact::Always {
                    "whatever the card's use"
                } else {
                    "while the card's use is within 1 GB of the target, or give-back mode runs"
                }
            );
        }
        mode
    })
}

/// How near the layer's target the card's use is for [`Compact::Near`] to move chunks.
const NEAR: u64 = 1 << 30;
/// The least time between two batches of moves, in microseconds; in give-back mode.
const MOVE_EVERY_US: u64 = 250_000;
const MOVE_EVERY_URGENT_US: u64 = 50_000;
/// A batch's bytes at most (each lane); in give-back mode.
const MOVE_BATCH: u64 = 32 << 20;
const MOVE_BATCH_URGENT: u64 = 128 << 20;
/// A batch's chunks copied at most (each lane): each takes a buffer placed for its copy, made on
/// the submitting thread.
const MOVE_CHUNKS: usize = 64;

/// When [`moves`] last looked, in [`crate::host::now_us`]'s microseconds.
static MOVE_LOOKED: AtomicU64 = AtomicU64::new(0);
/// Whether the last look wanted moves: the movable lanes keep no empty heap then
/// (`crate::heaps` `spares`).
static COMPACTING: AtomicBool = AtomicBool::new(false);
/// Whether the last look found the card near its target ([`NEAR`]): every card lane keeps no
/// empty heap then (`crate::heaps` `spares`), the placed buffers' and structure tiles' too.
static NEAR_NOW: AtomicBool = AtomicBool::new(false);
/// Bytes of spare heaps let go on coming near the target, since the start.
static NEAR_SPARES: AtomicU64 = AtomicU64::new(0);

/// Since the start: chunks moved with a copy, their bytes, chunks given new memory before their
/// first mapping (no copy), idle chunks unmapped early, batches, batches stopped for want of room
/// elsewhere, moves dropped because their chunk changed meanwhile.
static MOVED: AtomicU64 = AtomicU64::new(0);
static MOVED_BYTES: AtomicU64 = AtomicU64::new(0);
static MOVED_FRESH: AtomicU64 = AtomicU64::new(0);
static MOVED_IDLE: AtomicU64 = AtomicU64::new(0);
static MOVE_BATCHES: AtomicU64 = AtomicU64::new(0);
static MOVE_NO_ROOM: AtomicU64 = AtomicU64::new(0);
static MOVE_DROPPED: AtomicU64 = AtomicU64::new(0);

/// Whether the movable lanes' compaction wants their emptied heaps back now ([`moves`]).
pub(crate) fn compacting() -> bool {
    COMPACTING.load(Ordering::Relaxed)
}

/// Whether the last look of [`moves`] found the card within [`NEAR`] of its target (false
/// without `LARP_TILE_COMPACT`).
pub(crate) fn near_now() -> bool {
    NEAR_NOW.load(Ordering::Relaxed)
}

/// The moves' counts for the memory line: empty without the switch.
pub(crate) fn moves_words() -> String {
    if compact() == Compact::Off {
        return String::new();
    }
    let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
    format!(
        "tile moves since the start (LARP_TILE_COMPACT): {} chunks moved ({} MB copied), {} given new memory before \
         their first mapping, {} idle ones unmapped early, in {} batches; {} stopped for want of room, {} dropped as \
         their chunk changed; spare heaps let go on coming near the target {} MB; near it now: {}",
        get(&MOVED),
        get(&MOVED_BYTES) >> 20,
        get(&MOVED_FRESH),
        get(&MOVED_IDLE),
        get(&MOVE_BATCHES),
        get(&MOVE_NO_ROOM),
        get(&MOVE_DROPPED),
        get(&NEAR_SPARES) >> 20,
        if near_now() { "yes" } else { "no" }
    )
}

/// What a chunk in the heap being emptied is, when the move is planned.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Found {
    /// Taken, its mapping not yet sent: given other memory, no copy.
    Fresh,
    /// Mapped, no user since `idle_at`: unmapped now instead of moved.
    Idle(u64),
    /// Mapped and in use: copied and mapped anew.
    Live,
}

/// A chunk to move: its buffer, index, bytes, what it was found as, and its piece's offset then.
struct Candidate {
    id: u64,
    c: u32,
    chunk: u64,
    found: Found,
    at: u64,
}

/// The movable lanes' compaction (`LARP_TILE_COMPACT`, [`compact`]), ahead of the lists of
/// submission `number` (`Host::submit`, under the submission lock, before [`send`]): at most
/// every [`MOVE_EVERY_US`], where the card's use is near the target and a lane's part-filled
/// heaps hold a heap's worth of free space, the chunks of its emptiest heap
/// (`crate::heaps::victim`) get pieces of the lane's other heaps (never a heap made for them):
/// - a chunk taken and not yet mapped takes its new piece at once (its mapping, sent by
///   [`send`], names the new one);
/// - a mapped chunk with no user is unmapped now, as [`send`] would after [`IDLE_US`];
/// - a mapped chunk in use is copied into a buffer placed over its new piece, then its tiles are
///   mapped there (`Host::tiles_move_send`): its address is the same, and so are its bytes.
///
/// The old pieces go back once this submission has finished (`crate::host::retire`); the heap
/// they leave empty is released ([`compacting`]: no spare kept). Lists recorded before and sent
/// after read the same bytes at the same addresses. The plan is made under the registry's lock,
/// the buffers placed without it, and each move checked again under it before it takes effect:
/// a chunk changed meanwhile (unmapped, its buffer ended, used again after an idle time) keeps
/// its memory and the move is dropped.
pub(crate) fn moves(host: &crate::host::Host, number: u64) {
    let mode = compact();
    if mode == Compact::Off {
        return;
    }
    let now = crate::host::now_us();
    let urgent = crate::cardmem::giving_back();
    let every = if urgent { MOVE_EVERY_URGENT_US } else { MOVE_EVERY_US };
    if now < MOVE_LOOKED.load(Ordering::Relaxed).saturating_add(every) {
        return;
    }
    MOVE_LOOKED.store(now, Ordering::Relaxed);
    let near = mode == Compact::Always
        || urgent
        || crate::cardmem::figures().is_some_and(|f| f.used.saturating_add(NEAR) > f.target());
    // Coming near: the empty heaps kept as spares go now (from here on [`near_now`] keeps none).
    if near && !NEAR_NOW.swap(near, Ordering::Relaxed) && crate::heaps::lanes_on() {
        let bytes = crate::heaps::let_go_card_spares();
        if bytes > 0 {
            NEAR_SPARES.fetch_add(bytes, Ordering::Relaxed);
        }
    }
    NEAR_NOW.store(near, Ordering::Relaxed);
    if !near {
        COMPACTING.store(false, Ordering::Relaxed);
        return;
    }
    let batch = if urgent { MOVE_BATCH_URGENT } else { MOVE_BATCH };
    let mut wanted = false;
    for lane in [crate::heaps::Lane::Geometry, crate::heaps::Lane::Positions] {
        let (heaps, size) = crate::heaps::lane_heaps(lane);
        // Free space in heaps that hold a piece: what moves can give back.
        let free: u64 = heaps.iter().filter(|h| h.1 < size).map(|h| h.1).sum();
        if free < size {
            continue;
        }
        let Some(victim) = crate::heaps::victim(&heaps, size) else { continue };
        wanted = true;
        COMPACTING.store(true, Ordering::Relaxed);
        move_lane(host, number, lane, victim, batch);
    }
    COMPACTING.store(wanted, Ordering::Relaxed);
}

/// [`moves`] for the chunks of `lane` in its heap `victim`, up to `batch` bytes.
fn move_lane(host: &crate::host::Host, number: u64, lane: crate::heaps::Lane, victim: usize, batch: u64) {
    // The plan, under the lock.
    let candidates: Vec<Candidate> = {
        let r = registry();
        let mut out = Vec::new();
        let mut bytes = 0u64;
        'buffers: for (&id, e) in &r.buffers {
            if e.dead || e.class.lane() != lane {
                continue;
            }
            for (&c, k) in &e.chunks {
                if !k.tiles.in_heap(lane, victim) {
                    continue;
                }
                let found = match (k.mapped, k.users, k.idle_at) {
                    (false, ..) => Found::Fresh,
                    (true, 0, Some(at)) => Found::Idle(at),
                    _ => Found::Live,
                };
                if found == Found::Live {
                    if bytes + e.chunk > batch || out.len() >= MOVE_CHUNKS {
                        break 'buffers;
                    }
                    bytes += e.chunk;
                }
                out.push(Candidate { id, c, chunk: e.chunk, found, at: k.tiles.at() });
            }
        }
        out
    };
    if candidates.is_empty() {
        return;
    }
    // New memory, and a buffer placed over it for each copy, with no lock held.
    let pool = match lane {
        crate::heaps::Lane::Geometry => crate::hostmem::Pool::Geometry,
        _ => crate::hostmem::Pool::RayTracing,
    };
    let mut planned: Vec<(Candidate, Option<(crate::heaps::Tiles, Option<ID3D12Resource>)>)> = Vec::new();
    let mut no_room = false;
    for cand in candidates {
        if let Found::Idle(_) = cand.found {
            planned.push((cand, None));
            continue;
        }
        if no_room {
            continue;
        }
        let Some(tiles) = crate::heaps::tiles_elsewhere(&host.device, lane, pool, cand.chunk, victim) else {
            no_room = true;
            continue;
        };
        let temp = if cand.found == Found::Live {
            match placed_over(&host.device, &tiles, cand.chunk) {
                Some(t) => Some(t),
                None => {
                    // (`tiles` goes back here.)
                    no_room = true;
                    continue;
                }
            }
        } else {
            None
        };
        planned.push((cand, Some((tiles, temp))));
    }
    if no_room {
        MOVE_NO_ROOM.fetch_add(1, Ordering::Relaxed);
    }
    // Each move checked again and made, under the lock.
    let tiles_per = |chunk: u64| (chunk / TILE) as u32;
    let mut copies: Vec<(ID3D12Resource, ID3D12Resource, u64, u64)> = Vec::new();
    let mut remaps: Vec<Op> = Vec::new();
    let mut unmaps: Vec<Op> = Vec::new();
    let mut back: Vec<crate::heaps::Tiles> = Vec::new();
    // The old pieces of the chunks copied, by buffer and chunk: put back in place if the copies
    // cannot be sent.
    let mut live_back: Vec<(u64, u32, crate::heaps::Tiles)> = Vec::new();
    let mut spare_temps: Vec<ID3D12Resource> = Vec::new();
    let (mut moved, mut moved_bytes, mut fresh, mut idle, mut dropped) = (0u64, 0u64, 0u64, 0u64, 0u64);
    {
        let mut r = registry();
        let Registry { buffers, .. } = &mut *r;
        for (cand, new) in planned {
            let Some(e) = buffers.get_mut(&cand.id).filter(|e| !e.dead) else {
                dropped += 1;
                if let Some((_, Some(t))) = new {
                    spare_temps.push(t);
                }
                continue;
            };
            let class = e.class as usize;
            let same = e.chunks.get(&cand.c).is_some_and(|k| {
                k.tiles.in_heap(lane, victim)
                    && k.tiles.at() == cand.at
                    && match cand.found {
                        Found::Fresh => !k.mapped,
                        Found::Idle(at) => k.mapped && k.users == 0 && k.idle_at == Some(at),
                        Found::Live => k.mapped,
                    }
            });
            if !same {
                dropped += 1;
                if let Some((_, Some(t))) = new {
                    spare_temps.push(t);
                }
                continue;
            }
            match (cand.found, new) {
                (Found::Idle(_), _) => {
                    let Some(k) = e.chunks.remove(&cand.c) else { continue };
                    unmaps.push(Op { resource: e.resource.clone(), tile: cand.c * tiles_per(e.chunk), tiles: tiles_per(e.chunk), heap: None });
                    back.push(k.tiles);
                    MAPPED[class].fetch_sub(1, Ordering::Relaxed);
                    UNMAPS[class].fetch_add(1, Ordering::Relaxed);
                    HELD[class].fetch_sub(e.chunk, Ordering::Relaxed);
                    idle += 1;
                }
                (Found::Fresh, Some((tiles, _))) => {
                    let Some(k) = e.chunks.get_mut(&cand.c) else { continue };
                    back.push(std::mem::replace(&mut k.tiles, tiles));
                    fresh += 1;
                }
                (Found::Live, Some((tiles, Some(temp)))) => {
                    let Some(k) = e.chunks.get_mut(&cand.c) else { continue };
                    remaps.push(Op {
                        resource: e.resource.clone(),
                        tile: cand.c * tiles_per(e.chunk),
                        tiles: tiles_per(e.chunk),
                        heap: Some((tiles.heap().clone(), (tiles.at() / TILE) as u32)),
                    });
                    copies.push((temp, e.resource.clone(), u64::from(cand.c) * e.chunk, e.chunk));
                    live_back.push((cand.id, cand.c, std::mem::replace(&mut k.tiles, tiles)));
                    moved += 1;
                    moved_bytes += e.chunk;
                }
                _ => dropped += 1,
            }
        }
    }
    let geometry = lane == crate::heaps::Lane::Geometry;
    let mut held: Vec<ID3D12Resource> = spare_temps;
    if !copies.is_empty() {
        // The copies, then the new mappings and the early unmappings, on the graphics queue.
        let mut ops: Vec<Op> = remaps;
        ops.append(&mut unmaps);
        let sent = host.tiles_move_send(
            number,
            geometry,
            |list| {
                for (temp, resource, at, len) in &copies {
                    // SAFETY: an open list of ours; `temp` is placed over the chunk's new piece
                    // (`len` bytes), `resource` the reserved buffer whose chunk at `at` is mapped
                    // and holds the bytes to keep; both buffers decay to the common state between
                    // submissions and are promoted to the copy's states here.
                    unsafe { list.CopyBufferRegion(temp, 0, resource, *at, *len) };
                }
            },
            |queue| update(queue, &mut ops),
        );
        if sent {
            back.extend(live_back.into_iter().map(|(.., t)| t));
        } else {
            // Nothing was sent: each chunk copied gets its old piece again (its mapping never
            // left it), and the early unmappings go as [`send`] sends them.
            let mut r = registry();
            for (id, c, old) in live_back {
                if let Some(k) = r.buffers.get_mut(&id).and_then(|e| e.chunks.get_mut(&c)) {
                    back.push(std::mem::replace(&mut k.tiles, old));
                } else {
                    back.push(old);
                }
            }
            drop(r);
            (moved, moved_bytes) = (0, 0);
            let mut unmaps: Vec<Op> = ops.into_iter().filter(|o| o.heap.is_none()).collect();
            if !unmaps.is_empty() {
                host.tiles_send(true, |queue| update(queue, &mut unmaps));
            }
        }
        held.extend(copies.into_iter().flat_map(|(temp, resource, ..)| [temp, resource]));
    } else if !unmaps.is_empty() {
        if geometry && tiles_after_copies() {
            host.tiles_behind_copies();
        }
        host.tiles_send(true, |queue| update(queue, &mut unmaps));
    }
    if moved + fresh + idle > 0 {
        MOVE_BATCHES.fetch_add(1, Ordering::Relaxed);
    }
    MOVED.fetch_add(moved, Ordering::Relaxed);
    MOVED_BYTES.fetch_add(moved_bytes, Ordering::Relaxed);
    MOVED_FRESH.fetch_add(fresh, Ordering::Relaxed);
    MOVED_IDLE.fetch_add(idle, Ordering::Relaxed);
    MOVE_DROPPED.fetch_add(dropped, Ordering::Relaxed);
    // The buffers before their pieces, after this submission (which runs behind the copies).
    if !back.is_empty() || !held.is_empty() {
        crate::host::retire((held, back));
    }
}

/// A buffer of `len` bytes placed over `tiles` (a piece of a heap of ours), for a move's copy;
/// `None` where it cannot be made (said once).
fn placed_over(device: &ID3D12Device, tiles: &crate::heaps::Tiles, len: u64) -> Option<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: len,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a heap of ours and a piece of it nothing else lies in while the move is planned.
    let r = unsafe { device.CreatePlacedResource(tiles.heap(), tiles.at(), &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made) };
    if let Err(e) = &r {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(error = ?e, len, "tile moves: no buffer could be placed for a copy (said once)"));
    }
    r.ok().and(made)
}

/// Whether the pieces' mappings go behind the copy queue's writes ([`send`]): on unless
/// `LARP_TILES_AFTER_COPIES=0`.
fn tiles_after_copies() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_TILES_AFTER_COPIES").map_or(true, |v| v.trim() != "0"))
}

/// Runs `(tile, tiles, heap tile)` of one buffer and heap, in tile order, with neighbours
/// merged: runs adjacent in the buffer, and (`heap`) in the heap too; to NULL (no heap), the
/// buffer's alone.
fn coalesce_runs(runs: &mut Vec<(u32, u32, u32)>, heap: bool) {
    if runs.len() <= 1 {
        return;
    }
    let mut w = 0;
    for r in 1..runs.len() {
        let (tile, tiles, at) = runs[r];
        let next_in_buffer = runs[w].0.checked_add(runs[w].1) == Some(tile);
        let next_in_heap = !heap || runs[w].2.checked_add(runs[w].1) == Some(at);
        if next_in_buffer && next_in_heap {
            runs[w].1 += tiles;
        } else {
            w += 1;
            runs[w] = (tile, tiles, at);
        }
    }
    runs.truncate(w + 1);
}

/// `ops` on `queue`: one `UpdateTileMappings` a buffer and heap (to NULL: a buffer), with
/// neighbouring chunks as one region ([`coalesce_runs`]): a batch of idle chunks of one
/// buffer is mostly runs.
fn update(queue: &ID3D12CommandQueue, ops: &mut [Op]) {
    let key = |o: &Op| (o.resource.as_raw() as usize, o.heap.as_ref().map_or(0, |h| h.0.as_raw() as usize));
    ops.sort_by_key(|o| (key(o), o.tile));
    for group in ops.chunk_by(|a, b| key(a) == key(b)) {
        let heap = group[0].heap.is_some();
        let mut runs: Vec<(u32, u32, u32)> = group.iter().map(|o| (o.tile, o.tiles, o.heap.as_ref().map_or(0, |h| h.1))).collect();
        coalesce_runs(&mut runs, heap);
        let coords: Vec<D3D12_TILED_RESOURCE_COORDINATE> =
            runs.iter().map(|r| D3D12_TILED_RESOURCE_COORDINATE { X: r.0, Y: 0, Z: 0, Subresource: 0 }).collect();
        let sizes: Vec<D3D12_TILE_REGION_SIZE> =
            runs.iter().map(|r| D3D12_TILE_REGION_SIZE { NumTiles: r.1, UseBox: false.into(), ..Default::default() }).collect();
        let flag = if heap { D3D12_TILE_RANGE_FLAG_NONE } else { D3D12_TILE_RANGE_FLAG_NULL };
        let flags = vec![flag; runs.len()];
        let offsets: Vec<u32> = runs.iter().map(|r| r.2).collect();
        let counts: Vec<u32> = runs.iter().map(|r| r.1).collect();
        let n = runs.len() as u32;
        // SAFETY: our queue, a live reserved buffer and heap; arrays of `n` each; the regions lie
        // in the buffer and the heap ranges in the heap (pieces of it).
        unsafe {
            queue.UpdateTileMappings(
                &group[0].resource,
                n,
                Some(coords.as_ptr()),
                Some(sizes.as_ptr()),
                group[0].heap.as_ref().map(|h| &h.0),
                n,
                Some(flags.as_ptr()),
                Some(offsets.as_ptr()),
                Some(counts.as_ptr()),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
    }
}

/// A class's reserved bytes and bytes with memory (the pieces' census).
pub(crate) fn held(class: Class) -> (u64, u64) {
    let i = class as usize;
    (RESERVED[i].load(Ordering::Relaxed), HELD[i].load(Ordering::Relaxed))
}

/// A class's counts for the ray-tracing report.
#[cfg(feature = "diagnostics")]
pub(crate) struct Counts {
    /// The device's tiled resources tier (0: none, or not asked yet).
    pub(crate) tier: i32,
    /// Reserved buffers alive, their bytes, bytes with memory (chunks taken or mapped), chunks
    /// mapped.
    pub(crate) buffers: u64,
    pub(crate) reserved: u64,
    pub(crate) held: u64,
    pub(crate) mapped: u64,
    /// Since the start: buffers made whole in place of reserved ones, spans refused for want
    /// of heap memory.
    pub(crate) whole: u64,
    pub(crate) refused: u64,
    /// Since the last report: chunks mapped, unmapped.
    pub(crate) maps: u64,
    pub(crate) unmaps: u64,
}

/// [`Counts`] of `class` (the report takes those since the last).
#[cfg(feature = "diagnostics")]
pub(crate) fn counts(class: Class) -> Counts {
    let i = class as usize;
    let get = |a: &[AtomicU64; CLASSES]| a[i].load(Ordering::Relaxed);
    Counts {
        tier: TIER.load(Ordering::Relaxed).max(0),
        buffers: get(&BUFFERS),
        reserved: get(&RESERVED),
        held: get(&HELD),
        mapped: get(&MAPPED),
        whole: get(&WHOLE),
        refused: get(&REFUSED),
        maps: MAPS[i].swap(0, Ordering::Relaxed),
        unmaps: UNMAPS[i].swap(0, Ordering::Relaxed),
    }
}

#[cfg(test)]
mod tests {
    use super::{Compact, coalesce_runs, compact_from};

    #[test]
    fn tile_moves_need_the_lanes_and_are_off_unless_asked_for() {
        assert_eq!(compact_from(None, true), Compact::Off);
        assert_eq!(compact_from(Some("0"), true), Compact::Off);
        assert_eq!(compact_from(Some("1"), true), Compact::Near);
        assert_eq!(compact_from(Some(" near "), true), Compact::Near);
        assert_eq!(compact_from(Some("always"), true), Compact::Always);
        assert_eq!(compact_from(Some("1"), false), Compact::Off);
        assert_eq!(compact_from(Some("always"), false), Compact::Off);
    }

    #[test]
    fn neighbouring_runs_merge() {
        // To NULL: neighbours in the buffer.
        let mut runs = vec![(0, 16, 0), (16, 16, 0), (32, 16, 0), (64, 16, 0)];
        coalesce_runs(&mut runs, false);
        assert_eq!(runs, vec![(0, 48, 0), (64, 16, 0)]);
        // To a heap: neighbours in the buffer and in the heap.
        let mut runs = vec![(0, 16, 100), (16, 16, 116), (32, 16, 200), (48, 16, 216)];
        coalesce_runs(&mut runs, true);
        assert_eq!(runs, vec![(0, 32, 100), (32, 32, 200)]);
        let mut one = vec![(5, 1, 7)];
        coalesce_runs(&mut one, true);
        assert_eq!(one, vec![(5, 1, 7)]);
    }
}
