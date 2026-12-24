//! The title's alias pool on the host: its resources' host copies share
//! memory where the title has them share physical pages.
//!
//! The title's render targets, the other textures its passes write and its
//! pass-lifetime buffers lie in one reservation, the alias pool, whose
//! address pages show few physical pages: resources whose passes do not
//! overlap are given the same pages.
//! A drive as a Series S had 1,739 MiB of addresses over 360 MiB of pages.
//! A host copy of memory of its own for each resource holds what the
//! addresses come to, not what the pages do: 1,072 MiB for the 530
//! resources used in one run, 1,645 for all 644.
//!
//! Here the pool's resources are placed in one heap, and two of them
//! overlap in it only if the title has them share a physical page. That
//! restriction is what makes the title's own records enough: the title
//! takes a resource into use by a barrier from the undefined layout, with
//! the discard flag or a clear behind it for a texture, and at that barrier
//! puts every resource that shares a page with it back to undefined
//! (`crate::barriers` passes them unchanged), which is what D3D12 asks of
//! resources that share memory. Two resources the title does not have
//! share get no such barriers between them, however far apart their passes
//! are, so they never overlap here. The title's pages cannot be followed
//! page by page: it gives a resource pages that are not next to each
//! other, and a placed resource is one range of its heap. So the layer
//! packs them itself under the restriction, which came to 387 MiB for
//! those 530 resources and 476 for the 644.
//!
//! **The members** are the title's objects at addresses in the pool
//! ([`member`], at `crate::resource` `create_at_address`; [`gone`] at their
//! end). The title places the pool and creates every object of it before
//! any is used, at start-up and again at a frame reset, where it frees the
//! reservation and takes a new one.
//!
//! **The layout** of a reservation is made at the first host copy asked
//! for in it ([`texture`], [`buffer`]): each member's size and alignment
//! from the device, the physical pages under it from `larp_hle`
//! (`crate::regions::pool_pages`), the members packed largest first at the
//! lowest offset where everything they would overlap shares a page with
//! them, and a heap of what that comes to. A host whose heaps hold one kind
//! of resource gets a heap for targets, one for other textures and one for
//! buffers. A member made after the layout, or whose description is not
//! the one laid out, gets memory of its own as before (counted).
//!
//! A placed resource holds its heap (private data), so a layout whose
//! reservation the title freed is dropped here and its heap goes with the
//! last resource in it.
//!
//! Sharing is for a card that has no room for a host copy each
//! (`crate::cardmem::share_pool`); with room, nothing here is used.
//!
//! Lock order: [`STATE`] is taken under a texture's own lock
//! (`crate::resource` `hosted`); a buffer's copy asks for its place with no
//! lock of `crate::shadow`'s held. Under it only the reservations' lock
//! (`crate::regions`) is taken, and `larp_hle`'s table of pages is
//! asked without waiting for it. A place is fixed per member and nothing
//! is reserved by asking: a copy made and let go unused (another thread's
//! was stored first) leaves nothing behind.

use std::collections::{BTreeMap, HashMap};

/// Whether the alias pool's heaps are held at high residency priority
/// (`LARP_RESIDENCY_ALIAS_POOL=0`: the default priority).
fn alias_pool_high() -> bool {
    static HIGH: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var("LARP_RESIDENCY_ALIAS_POOL").as_deref() != Ok("0"));
    *HIGH
}
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_FEATURE_D3D12_OPTIONS, D3D12_FEATURE_DATA_D3D12_OPTIONS, D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_HEAP_TIER_2, ID3D12Heap,
    ID3D12Resource,
};

const PAGE: usize = 64 << 10;

/// A title object at an address of the pool.
struct Member {
    /// The object (several may be made at one address; the last is the
    /// member).
    object: usize,
    /// The end of its title memory.
    end: usize,
    /// Its host copy's description (a buffer's: its bytes on 64 KiB), and
    /// the formats a texture's host copy is made castable to
    /// (`crate::formatviews::casts_for`).
    desc: D3D12_RESOURCE_DESC,
    casts: Box<[u32]>,
}

/// Where a member's host copy lies.
struct Place {
    heap: usize,
    offset: u64,
    size: u64,
    desc: D3D12_RESOURCE_DESC,
    /// A host copy was asked for here.
    asked: bool,
}

/// A reservation's layout.
struct Layout {
    range: (usize, usize),
    /// Which placement of the pool it is of
    /// (`crate::regions::pool_placements`).
    placement: u64,
    heaps: Vec<ID3D12Heap>,
    places: HashMap<usize, Place>,
    /// The heaps' bytes, and those of the physical pages under the members.
    held: u64,
    title_pages: u64,
}

#[derive(Default)]
struct State {
    /// By address.
    members: BTreeMap<usize, Member>,
    layouts: Vec<Layout>,
    /// Reservations (with their placement) no heap could be made for: not
    /// tried again.
    refused: Vec<(usize, usize, u64)>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

// Since the start.
const LAID_OUT: usize = 0;
const PLACED_TEXTURES: usize = 1;
const PLACED_BUFFERS: usize = 2;
/// A host copy asked for at a pool address that the layout does not have
/// (made after it), and one whose description is not the one laid out.
const LATE: usize = 3;
const UNLIKE: usize = 4;
/// The pages could not be asked without waiting; a heap was refused; a
/// placement was refused (the caller then makes the copy on its own).
const BUSY: usize = 5;
const NO_HEAP: usize = 6;
const REFUSED: usize = 7;
const COUNTS: usize = 8;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
/// Of the layout made last: members, the bytes of a host copy each, the
/// heaps' bytes.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The title made `object`, of host description `desc`, at `[address,
/// end)` (a buffer's: its bytes on 64 KiB): a member, if the address is in
/// the pool.
/// `casts`: the formats a texture's host copy is made castable to.
pub(crate) fn member(object: usize, address: usize, end: usize, desc: D3D12_RESOURCE_DESC, casts: Box<[u32]>) {
    if crate::regions::pool_range_of(address).is_none() {
        return;
    }
    state().get_or_insert_with(State::default).members.insert(address, Member { object, end, desc, casts });
}

/// `object` at `address` ended.
pub(crate) fn gone(object: usize, address: usize) {
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    if s.members.get(&address).is_some_and(|m| m.object == object) {
        s.members.remove(&address);
    }
}

/// An alias pool reservation `[from, to)` was given back (e.g. on renderer
/// reset): drop its layouts and stale members immediately so old heaps are
/// not held alive alongside the new pool.
pub(crate) fn evict_range(from: usize, to: usize) {
    let placement = crate::regions::pool_placements();
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    let had_any = s.layouts.iter().any(|l| l.range.1 > from && l.range.0 < to);
    s.layouts.retain(|l| l.range.1 <= from || l.range.0 >= to);
    s.refused.retain(|r| r.1 <= from || r.0 >= to);
    let stale: Vec<usize> = s.members.range(from..to).map(|(&k, _)| k).collect();
    for k in stale {
        s.members.remove(&k);
    }
    if had_any && placement > 0 {
        STALE_BEFORE.fetch_max(placement, Relaxed);
    }
}

/// Where the host copy of the texture at `address`, of host description
/// `desc`, is placed: the heap, the offset, and the pool placement generation.
/// `None`: it is made with memory of its own.
pub(crate) fn texture(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<(ID3D12Heap, u64, u64)> {
    let found = place(address, desc);
    if found.is_some() {
        COUNT[PLACED_TEXTURES].fetch_add(1, Relaxed);
    }
    found
}

/// As [`texture`], for the host copy of the buffer at `address` of `size`
/// bytes (on 64 KiB).
pub(crate) fn buffer(address: usize, size: u64) -> Option<(ID3D12Heap, u64, u64)> {
    let found = place(address, &buffer_desc(size));
    if found.is_some() {
        COUNT[PLACED_BUFFERS].fetch_add(1, Relaxed);
    }
    found
}

/// A placement the host refused: the caller made the copy on its own.
pub(crate) fn refused() {
    COUNT[REFUSED].fetch_add(1, Relaxed);
}

/// `LARP_ALIAS_INIT` (on; `=0` off): each texture placed in the pool's heap
/// is initialised once, by a barrier from the undefined layout to the one
/// it was made in with the discard flag, on the graphics queue ahead of the
/// first submission after it was made ([`to_init`], `crate::host`
/// `pool_init_send`). D3D12 asks it of a placed texture before its first
/// use (a target or depth texture is cleared, discarded or copied into
/// whole first); a committed one comes ready. The title, whose pool memory
/// on the console needs nothing of the sort, takes a render target into use
/// at its first frames with no discard.
///
/// Only a pool that shares memory has members placed in a heap
/// (`crate::cardmem::share_pool`: a budget under 10 GiB, or
/// `LARP_ALIAS_SHARE=1`); with room, [`place`] places nothing, [`to_init`]
/// is never called and a submission looks at one flag ([`TO_INIT_ANY`]).
///
/// Port of ka1qux/clancy-larp 6944a2dd + 848fdc1f (`CLANCY_ALIAS_INIT`, on
/// there), GPL-3.0. Their evidence, RX 7800 XT at an 8 GB budget: the device
/// lost at the world's first frames in 12 of 62 runs without it, 0 of 25
/// with it, frame times alike, the debug layer clean.
///
/// shortcut: host copies are made at a texture's first use, so a member
/// made late (an effect first turned on) is discarded ahead of the whole
/// submission, not at its own first command: a member it shares pages with
/// whose last read is in an earlier list of that same submission would read
/// discarded memory there (one frame). As clancy-larp has it.
pub(crate) fn init_on() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let on = std::env::var("LARP_ALIAS_INIT").as_deref().map(str::trim) != Ok("0");
        if !on {
            tracing::info!("alias pool: members placed in its heap are not initialised ahead of their first use (LARP_ALIAS_INIT=0)");
        }
        on
    });
    *ON
}

/// Textures placed in the pool's heap and not initialised yet, with the
/// host layout each was made in ([`init_on`]).
static TO_INIT: Mutex<Vec<(ID3D12Resource, u32)>> = Mutex::new(Vec::new());

/// Whether [`TO_INIT`] holds any (set and cleared under its lock): a
/// submission with none, every one on a card with room, takes no lock.
static TO_INIT_ANY: AtomicBool = AtomicBool::new(false);

/// Texture `texture`, just placed in the pool's heap in host layout
/// `layout`, is initialised ahead of the next submission ([`init_on`]).
pub(crate) fn to_init(texture: &ID3D12Resource, layout: u32) {
    let mut all = TO_INIT.lock().unwrap_or_else(|e| e.into_inner());
    all.push((texture.clone(), layout));
    TO_INIT_ANY.store(true, Release);
}

/// The textures [`to_init`] gave since the last call.
pub(crate) fn take_to_init() -> Vec<(ID3D12Resource, u32)> {
    if !TO_INIT_ANY.load(Acquire) {
        return Vec::new();
    }
    let mut all = TO_INIT.lock().unwrap_or_else(|e| e.into_inner());
    TO_INIT_ANY.store(false, Relaxed);
    std::mem::take(&mut *all)
}

/// Private data GUID storing the `u64` alias-pool placement generation on
/// every `ID3D12Resource` placed in an alias pool heap.
const PLACEMENT_KEY: windows::core::GUID = windows::core::GUID::from_u128(0x9a1c3f75_7d2e_4f68_a444_62e1d8b5f3ca);

/// Placement generation threshold: any alias-pool resource with
/// `1 <= placement < STALE_BEFORE` belongs to a superseded alias pool heap
/// and should be migrated/evicted on the submitting thread so the old ~600 MB
/// heap can be freed.
static STALE_BEFORE: AtomicU64 = AtomicU64::new(0);

/// Returns and clears the highest superseded placement threshold, or 0 if none.
pub(crate) fn take_stale_before() -> u64 {
    STALE_BEFORE.swap(0, Relaxed)
}

/// Returns the alias-pool placement generation attached to `resource`, or 0
/// if `resource` was not placed in an alias pool heap.
pub(crate) fn resource_placement(resource: &ID3D12Resource) -> u64 {
    let mut size = std::mem::size_of::<u64>() as u32;
    let mut value = 0u64;
    // SAFETY: plain query into an 8-byte stack buffer on a live resource.
    let ok = unsafe {
        resource.GetPrivateData(&PLACEMENT_KEY, &mut size, Some((&raw mut value).cast()))
    };
    if ok.is_ok() && size as usize == std::mem::size_of::<u64>() {
        value
    } else {
        0
    }
}

/// The private data under which a placed resource holds its heap ([`hold`]).
// {8E0B2F64-6C1D-4E57-9A33-51D0C7A4E2B9}
const KEY: windows::core::GUID = windows::core::GUID::from_u128(0x8e0b2f64_6c1d_4e57_9a33_51d0c7a4e2b9);

/// Whether host resource `resource` was placed in a pool's heap ([`hold`]): its memory is other
/// members' too, so what it held before the title took it into use again is not what it was
/// left with (SamHDQ 86ec149f).
pub(crate) fn pooled(resource: &ID3D12Resource) -> bool {
    let mut size = 0u32;
    // SAFETY: a plain query on a live object; no data is asked for, only its size.
    let asked = unsafe { resource.GetPrivateData(&KEY, &mut size, None) };
    probe_held(&asked, size).unwrap_or_else(|| {
        // Asked again with room for the one pointer [`hold`] keeps there.
        let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
        let mut size = std::mem::size_of_val(&raw) as u32;
        // SAFETY: a plain query into a place of the size given.
        let got = unsafe { resource.GetPrivateData(&KEY, &mut size, Some((&raw mut raw).cast())) };
        if got.is_err() || raw.is_null() {
            return false;
        }
        // SAFETY: the host took a reference for the caller with the pointer it gave.
        drop(unsafe { <ID3D12Heap as windows::core::Interface>::from_raw(raw) });
        true
    })
}

/// What a size query of private data says for [`pooled`]: data found (`S_OK`
/// or `DXGI_ERROR_MORE_DATA` with a size) or not; `None` where the runtime
/// wants a buffer to answer (`E_INVALIDARG` for a null one, or "more data"
/// with no size), as Wine's and some drivers' do: taken as "not pooled", a
/// pooled resource kept what other members left in its memory (ported from
/// larpcity/larp 9d15af77).
fn probe_held(asked: &windows::core::Result<()>, size: u32) -> Option<bool> {
    use windows::Win32::Foundation::E_INVALIDARG;
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_MORE_DATA;
    match asked {
        Ok(()) => Some(size != 0),
        Err(e) if e.code() == DXGI_ERROR_MORE_DATA => (size != 0).then_some(true),
        Err(e) if e.code() == E_INVALIDARG => None,
        Err(_) => Some(false),
    }
}

#[cfg(test)]
mod probe_held_tests {
    use super::probe_held;
    use windows::Win32::Foundation::E_INVALIDARG;
    use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_MORE_DATA, DXGI_ERROR_NOT_FOUND};

    #[test]
    fn a_size_query_is_read_by_either_answer_and_asked_again_where_refused() {
        assert_eq!(probe_held(&Ok(()), 8), Some(true));
        assert_eq!(probe_held(&Ok(()), 0), Some(false));
        assert_eq!(probe_held(&Err(DXGI_ERROR_MORE_DATA.into()), 8), Some(true));
        assert_eq!(probe_held(&Err(DXGI_ERROR_MORE_DATA.into()), 0), None);
        assert_eq!(probe_held(&Err(E_INVALIDARG.into()), 0), None);
        assert_eq!(probe_held(&Err(DXGI_ERROR_NOT_FOUND.into()), 0), Some(false));
    }
}

/// `resource`, placed in `heap` of `placement`, holds it until the host
/// destroys it. `false` where it cannot be made to (said once): the caller
/// lets the resource go and makes the copy on its own.
pub(crate) fn hold(resource: &ID3D12Resource, heap: &ID3D12Heap, placement: u64) -> bool {
    hold_with(
        |guid| unsafe { resource.SetPrivateDataInterface(guid, heap) },
        |guid| {
            let _ = unsafe { resource.SetPrivateDataInterface(guid, None) };
        },
        |guid, size, ptr| unsafe { resource.SetPrivateData(guid, size, Some(ptr)) },
        placement,
    )
}

fn hold_with(
    set_heap: impl FnOnce(&windows::core::GUID) -> windows::core::Result<()>,
    clear_heap: impl FnOnce(&windows::core::GUID),
    set_placement: impl FnOnce(&windows::core::GUID, u32, *const std::ffi::c_void) -> windows::core::Result<()>,
    placement: u64,
) -> bool {
    match set_heap(&KEY) {
        Ok(()) => {
            if let Err(e) = set_placement(
                &PLACEMENT_KEY,
                std::mem::size_of::<u64>() as u32,
                (&raw const placement).cast(),
            ) {
                clear_heap(&KEY);
                static SAID_TAG: std::sync::Once = std::sync::Once::new();
                SAID_TAG.call_once(|| tracing::warn!(error = %e, "alias pool: placement tag could not be attached; releasing heap hold (said once)"));
                return false;
            }
            true
        }
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(error = %e, "alias pool: a resource placed in its heap could not be made to hold the heap: made on its own (said once)"));
            false
        }
    }
}

#[cfg(test)]
mod poolheap_hold_tests {
    use super::hold_with;
    use windows::Win32::Foundation::E_OUTOFMEMORY;

    #[test]
    fn placement_write_failure_rolls_back_heap_interface_and_returns_false() {
        let mut cleared = false;
        let ok = hold_with(
            |_| Ok(()),
            |_| cleared = true,
            |_, _, _| Err(windows::core::Error::from(E_OUTOFMEMORY)),
            42,
        );
        assert!(!ok);
        assert!(cleared, "heap private-data interface must be cleared when placement tag fails");

        let mut cleared_ok = false;
        let ok2 = hold_with(|_| Ok(()), |_| cleared_ok = true, |_, _, _| Ok(()), 42);
        assert!(ok2);
        assert!(!cleared_ok);
    }
}

/// The description of a host buffer of `size` bytes, as
/// `Host::uav_buffer_from` makes it.
pub(crate) fn buffer_desc(size: u64) -> D3D12_RESOURCE_DESC {
    use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_TEXTURE_LAYOUT_ROW_MAJOR};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    }
}

fn same(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    (a.Dimension, a.Width, a.Height, a.DepthOrArraySize, a.MipLevels, a.Format, a.SampleDesc.Count, a.SampleDesc.Quality, a.Flags)
        == (b.Dimension, b.Width, b.Height, b.DepthOrArraySize, b.MipLevels, b.Format, b.SampleDesc.Count, b.SampleDesc.Quality, b.Flags)
}

fn place(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<(ID3D12Heap, u64, u64)> {
    let range = crate::regions::pool_range_of(address)?;
    if !crate::cardmem::share_pool() {
        return None;
    }
    let placement = crate::regions::pool_placements();
    let mut g = state();
    let s = g.as_mut()?;
    if !s.layouts.iter().any(|l| l.range == range && l.placement == placement) {
        // The layouts of placements before this one go, and of reservations
        // the title freed: schedule migration/eviction of any lingering
        // references so the old ~600 MB heaps can be freed.
        let had_older = s.layouts.iter().any(|l| l.placement < placement);
        let live = crate::regions::pool_ranges();
        s.layouts.retain(|l| l.placement == placement && live.contains(&l.range));
        s.refused.retain(|r| r.2 == placement && live.contains(&(r.0, r.1)));
        if had_older {
            STALE_BEFORE.fetch_max(placement, Relaxed);
        }
        if s.refused.contains(&(range.0, range.1, placement)) {
            return None;
        }
        match lay_out(&s.members, range, placement) {
            Ok(layout) => s.layouts.push(layout),
            Err(Why::Busy) => {
                COUNT[BUSY].fetch_add(1, Relaxed);
                return None;
            }
            Err(Why::NoHeap) => {
                COUNT[NO_HEAP].fetch_add(1, Relaxed);
                s.refused.push((range.0, range.1, placement));
                return None;
            }
        }
    }
    let layout = s.layouts.iter_mut().find(|l| l.range == range && l.placement == placement)?;
    let Some(place) = layout.places.get_mut(&address) else {
        COUNT[LATE].fetch_add(1, Relaxed);
        return None;
    };
    if !same(&place.desc, desc) {
        COUNT[UNLIKE].fetch_add(1, Relaxed);
        return None;
    }
    place.asked = true;
    Some((layout.heaps[place.heap].clone(), place.offset, placement))
}

/// The pool's layouts now (`LARP_MEM_DETAIL=1`): their heaps, the physical
/// pages the title has under them, and what of the heaps lies under a member
/// that a host copy was asked for (the part a use can have touched).
pub(crate) fn memory_detail() -> String {
    let g = state();
    let Some(s) = g.as_ref() else { return "alias pool: not shared".to_owned() };
    let (mut held, mut pages, mut members, mut own, mut asked, mut asked_own, mut covered) = (0, 0, 0, 0, 0, 0, 0);
    for l in &s.layouts {
        held += l.held;
        pages += l.title_pages;
        members += l.places.len();
        let mut spans: Vec<(usize, u64, u64)> = Vec::new();
        for p in l.places.values() {
            own += p.size;
            if p.asked {
                asked += 1;
                asked_own += p.size;
                spans.push((p.heap, p.offset, p.offset + p.size));
            }
        }
        spans.sort_unstable();
        let mut top = (0, 0);
        for (heap, from, to) in spans {
            if heap != top.0 {
                top = (heap, 0);
            }
            covered += to.saturating_sub(from.max(top.1));
            top.1 = top.1.max(to);
        }
    }
    format!(
        "alias pool: {} layouts, heaps {}, title's physical pages under the members {}, {members} members of {} with \
         memory of their own each; host copies asked for {asked} of {} ({} MB of the heaps lies under one)",
        s.layouts.len(),
        held >> 20,
        pages >> 20,
        own >> 20,
        asked_own >> 20,
        covered >> 20,
    )
}

enum Why {
    Busy,
    NoHeap,
}

/// Which heap a resource of `desc` goes in on a host whose heaps hold one
/// kind: targets, other textures, buffers.
fn kind(desc: &D3D12_RESOURCE_DESC) -> usize {
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        2
    } else if (desc.Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)).0 != 0 {
        0
    } else {
        1
    }
}

/// `LARP_ALIAS_PACK=1` (off): the layout is also packed lowest first
/// ([`pack_lowest_first`]) and the smaller of the two taken. On the 644
/// members of the title's pool as a Series S: 366 MB against 462 (the
/// title's own physical pages under them: 271).
fn pack_tight() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var("LARP_ALIAS_PACK").as_deref() == Ok("1"));
    *ON
}

/// What the packing knows of a member.
struct Item {
    size: u64,
    alignment: u64,
    heap: usize,
}

/// Where each member lies, and by heap what lies where (from, to, member).
struct Packing {
    offsets: Vec<u64>,
    placed: Vec<Vec<(u64, u64, usize)>>,
}

impl Packing {
    /// The bytes the heaps come to.
    fn bytes(&self, items: &[Item]) -> u64 {
        self.placed
            .iter()
            .map(|there| {
                let top = there.iter().map(|p| p.1).max().unwrap_or(0).max(PAGE as u64);
                top.next_multiple_of(there.iter().map(|p| items[p.2].alignment).max().unwrap_or(PAGE as u64))
            })
            .sum()
    }
}

/// Largest first, each at the lowest offset (0, or the end of one placed)
/// where everything placed that it would overlap shares a page with it.
fn pack_largest_first(items: &[Item], shares: &[Vec<bool>], heaps: usize) -> Packing {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(items[i].size));
    let mut placed: Vec<Vec<(u64, u64, usize)>> = vec![Vec::new(); heaps];
    let mut ends: Vec<Vec<u64>> = vec![vec![0]; heaps];
    let mut offsets = vec![0u64; items.len()];
    for &i in &order {
        let one = &items[i];
        let there = &mut placed[one.heap];
        let at = ends[one.heap]
            .iter()
            .map(|&end| end.next_multiple_of(one.alignment))
            .find(|&at| there.iter().all(|&(from, to, j)| to <= at || from >= at + one.size || shares[i][j]))
            .unwrap_or(0);
        offsets[i] = at;
        there.push((at, at + one.size, i));
        let end = at + one.size;
        let ends = &mut ends[one.heap];
        if let Err(spot) = ends.binary_search(&end) {
            ends.insert(spot, end);
        }
    }
    Packing { offsets, placed }
}

/// Again and again the member that can lie lowest is placed there; of those
/// that can lie as low, the one that shares pages with the fewest members
/// (it has the fewest it may lie over later), then the largest.
fn pack_lowest_first(items: &[Item], shares: &[Vec<bool>], heaps: usize) -> Packing {
    let n = items.len();
    let sharers: Vec<usize> = shares.iter().map(|s| s.iter().filter(|&&x| x).count()).collect();
    // By heap, in the order of `from`.
    let mut placed: Vec<Vec<(u64, u64, usize)>> = vec![Vec::new(); heaps];
    let mut offsets = vec![0u64; n];
    // The lowest offset each may lie at among those placed: it only rises.
    let mut low = vec![0u64; n];
    let mut left: Vec<usize> = (0..n).collect();
    while let Some(k) = (0..left.len()).min_by_key(|&k| {
        let i = left[k];
        (low[i], sharers[i], std::cmp::Reverse(items[i].size), i)
    }) {
        let i = left.swap_remove(k);
        let (at, end) = (low[i], low[i] + items[i].size);
        offsets[i] = at;
        let there = &mut placed[items[i].heap];
        let spot = there.partition_point(|p| p.0 <= at);
        there.insert(spot, (at, end, i));
        for &j in &left {
            let one = &items[j];
            if one.heap != items[i].heap || shares[j][i] || low[j] >= end || at >= low[j] + one.size {
                continue;
            }
            let mut up = low[j];
            for &(from, to, m) in &placed[one.heap] {
                if to <= up || shares[j][m] {
                    continue;
                }
                if from >= up + one.size {
                    break;
                }
                up = to.next_multiple_of(one.alignment);
            }
            low[j] = up;
        }
    }
    Packing { offsets, placed }
}

/// The layout of reservation `range`, the pool's `placement`th, for
/// `members` (module comment).
/// `LARP_ALIAS_OWN_FORMATS=26` (a list of DXGI format numbers; unset or empty: none, as before): members of the alias
/// pool of these formats get memory of their own where the title has them share a page. 26 is R11G11B10_FLOAT, the
/// scene colour the water samples a frame later: in shared memory a neighbour can overwrite it (coloured dots and
/// blue fringe on waterlines, shown on an RTX 3060 and an RTX 5060 in the forks). The pool is used only on cards
/// under 10 GiB (`crate::cardmem::share_pool`); about 20 MB more at 1440p. Port of the idea of
/// VGLALALA/vodka-rdna 56eaa08019 (LARP_ALIAS_OWN, default 26 there) without its byte accounting, GPL-3.0.
fn own_formats() -> &'static [i32] {
    static OWN: std::sync::OnceLock<Vec<i32>> = std::sync::OnceLock::new();
    OWN.get_or_init(|| parse_formats(std::env::var("LARP_ALIAS_OWN_FORMATS").ok().as_deref()))
}

/// The DXGI format numbers in `text`, separated by commas or spaces; what is not a number is left out.
fn parse_formats(text: Option<&str>) -> Vec<i32> {
    text.map(|t| t.split(|c: char| c == ',' || c.is_whitespace()).filter_map(|v| v.parse().ok()).collect()).unwrap_or_default()
}

#[cfg(test)]
mod own_formats_tests {
    use super::parse_formats;

    #[test]
    fn formats_are_a_list_of_numbers() {
        assert_eq!(parse_formats(None), Vec::<i32>::new());
        assert_eq!(parse_formats(Some("")), Vec::<i32>::new());
        assert_eq!(parse_formats(Some("26")), vec![26]);
        assert_eq!(parse_formats(Some("26, 2;x 10")), vec![26, 10]);
    }
}

fn lay_out(members: &BTreeMap<usize, Member>, range: (usize, usize), placement: u64) -> Result<Layout, Why> {
    let host = crate::host::host().ok_or(Why::NoHeap)?;
    let pages = crate::regions::pool_pages(range.0, range.1).ok_or(Why::Busy)?;
    // (The pages come in address order.)
    let under = |from: usize, to: usize| {
        let first = pages.partition_point(|p| p.0 < from & !(PAGE - 1));
        pages[first..].iter().take_while(move |p| p.0 < to).map(|p| p.1)
    };
    struct One {
        address: usize,
        desc: D3D12_RESOURCE_DESC,
        size: u64,
        alignment: u64,
        heap: usize,
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a structure of the size given.
    let one_heap = unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut options).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS>() as u32,
        )
    }
    .is_ok()
        && options.ResourceHeapTier.0 >= D3D12_RESOURCE_HEAP_TIER_2.0;
    let mut ones: Vec<One> = Vec::new();
    let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
    for (&address, m) in members.range(range.0..range.1) {
        // One the title gave no pages has no memory of the pool's.
        let mut any = false;
        for page in under(address, m.end) {
            by_page.entry(page).or_default().push(ones.len());
            any = true;
        }
        if !any {
            continue;
        }
        let (size, alignment) = if m.desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            (m.desc.Width.next_multiple_of(PAGE as u64), PAGE as u64)
        } else {
            // SAFETY: a plain query on a live device.
            let info = unsafe { host.device.GetResourceAllocationInfo(0, &[m.desc]) };
            if info.SizeInBytes == u64::MAX || info.Alignment == 0 {
                by_page.values_mut().for_each(|v| v.retain(|&i| i != ones.len()));
                continue;
            }
            // What it takes made castable, where the host says: no less
            // than that.
            let castable = castable_info(host, &m.desc, &m.casts);
            (
                info.SizeInBytes.max(castable.map_or(0, |c| c.0)),
                info.Alignment.max(castable.map_or(0, |c| c.1)).max(PAGE as u64),
            )
        };
        ones.push(One { address, desc: m.desc, size, alignment, heap: if one_heap { 0 } else { kind(&m.desc) } });
    }
    if std::env::var("LARP_MEM_DETAIL").as_deref() == Ok("2") {
        let mut pages_of: Vec<Vec<usize>> = vec![Vec::new(); ones.len()];
        for (page, there) in by_page.values().enumerate() {
            for &i in there {
                pages_of[i].push(page);
            }
        }
        for (one, mut under) in ones.iter().zip(pages_of) {
            under.sort_unstable();
            tracing::info!(
                "aliasdump {} {} {} {} {}",
                one.size,
                one.alignment,
                kind(&one.desc),
                one.address,
                under.iter().map(ToString::to_string).collect::<Vec<_>>().join(",")
            );
        }
    }
    let mut shares: Vec<Vec<bool>> = vec![vec![false; ones.len()]; ones.len()];
    // `LARP_ALIAS_OWN_FORMATS`: members of these formats overlap no other member.
    let own_formats = own_formats();
    let apart: Vec<bool> = ones.iter().map(|o| own_formats.contains(&o.desc.Format.0)).collect();
    for there in by_page.values() {
        for &i in there {
            for &j in there {
                shares[i][j] = i != j && !apart[i] && !apart[j];
            }
        }
    }
    if apart.iter().any(|&a| a) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                "alias pool: {} members of the formats {:?} get memory of their own (LARP_ALIAS_OWN_FORMATS)",
                apart.iter().filter(|&&a| a).count(),
                own_formats
            );
        });
    }
    let heaps_n = if one_heap { 1 } else { 3 };
    let items: Vec<Item> = ones.iter().map(|o| Item { size: o.size, alignment: o.alignment, heap: o.heap }).collect();
    let mut packing = pack_largest_first(&items, &shares, heaps_n);
    if pack_tight() {
        let tight = pack_lowest_first(&items, &shares, heaps_n);
        let (before, after) = (packing.bytes(&items), tight.bytes(&items));
        tracing::info!(
            "alias pool: packed lowest first (LARP_ALIAS_PACK=1): {} MB, {} MB largest first",
            after >> 20,
            before >> 20
        );
        if after < before {
            packing = tight;
        }
    }
    let Packing { offsets, placed } = packing;
    let flags: [D3D12_HEAP_FLAGS; 3] = if one_heap {
        [D3D12_HEAP_FLAG_NONE; 3]
    } else {
        [D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS]
    };
    let mut heaps: Vec<ID3D12Heap> = Vec::new();
    let mut held = 0u64;
    for (n, there) in placed.iter().enumerate() {
        let top = there.iter().map(|p| p.1).max().unwrap_or(0).max(PAGE as u64).next_multiple_of(PAGE as u64);
        let alignment = there.iter().map(|p| ones[p.2].alignment).max().unwrap_or(PAGE as u64);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: top.next_multiple_of(alignment),
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: alignment,
            Flags: flags[n],
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
        let Some(heap) = made.as_ref().ok().and(heap) else {
            tracing::warn!(
                error = ?made.err(),
                bytes = desc.SizeInBytes,
                "alias pool: no heap for its host copies: each gets memory of its own"
            );
            return Err(Why::NoHeap);
        };
        crate::hostmem::heap(crate::hostmem::Pool::AliasPool, &heap);
        crate::host::name(&heap, || format!("the alias pool {:#x}+{:#x}, heap {n}", range.0, range.1 - range.0));
        // The title's render targets live here: at the default priority
        // Windows moves this heap to the PC's memory first once the card
        // passes its budget, and every frame then reads its targets over
        // the bus (a tester's 8 GB laptop went from 46 to 190 ms a frame,
        // build 35). As vodka (skuza-oss/vodka 79a6612, GPL-3.0) keeps it:
        // high, what is cold goes first. `LARP_RESIDENCY_ALIAS_POOL=0`
        // leaves it at the default.
        if alias_pool_high() {
            crate::residency::set_heap(&host.device, &heap, crate::residency::Priority::Critical);
        }
        held += desc.SizeInBytes;
        heaps.push(heap);
    }
    let own: u64 = ones.iter().map(|o| o.size).sum();
    COUNT[LAID_OUT].fetch_add(1, Relaxed);
    LAST[0].store(ones.len() as u64, Relaxed);
    LAST[1].store(own, Relaxed);
    LAST[2].store(held, Relaxed);
    tracing::debug!(
        "alias pool: {:#x}+{:#x} laid out on the host: {} members of {} with pages under them, {} MB with memory of its \
         own each, {} MB in {} heap(s), members overlapping only where the title has them share a page",
        range.0,
        range.1 - range.0,
        ones.len(),
        members.range(range.0..range.1).count(),
        own >> 20,
        held >> 20,
        heaps.len(),
    );
    let places = ones
        .iter()
        .enumerate()
        .map(|(i, o)| (o.address, Place { heap: o.heap, offset: offsets[i], size: o.size, desc: o.desc, asked: false }))
        .collect();
    let title_pages = (by_page.len() * PAGE) as u64;
    Ok(Layout { range, placement, heaps, places, held, title_pages })
}

/// The size and alignment of a texture of `desc` made castable to `casts`,
/// where there are any and the host has the call that says.
pub(crate) fn castable_info(host: &crate::host::Host, desc: &D3D12_RESOURCE_DESC, casts: &[u32]) -> Option<(u64, u64)> {
    use windows::Win32::Graphics::Direct3D12::{D3D12_MIP_REGION, D3D12_RESOURCE_DESC1, ID3D12Device12};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
    use windows::core::Interface;
    if casts.is_empty() {
        return None;
    }
    let device: ID3D12Device12 = host.device.cast().ok()?;
    let desc1 = D3D12_RESOURCE_DESC1 {
        Dimension: desc.Dimension,
        Alignment: desc.Alignment,
        Width: desc.Width,
        Height: desc.Height,
        DepthOrArraySize: desc.DepthOrArraySize,
        MipLevels: desc.MipLevels,
        Format: desc.Format,
        SampleDesc: desc.SampleDesc,
        Layout: desc.Layout,
        Flags: desc.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    };
    let formats: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
    let (count, list) = (formats.len() as u32, formats.as_ptr());
    // SAFETY: one description, its one list of `count` formats.
    let info = unsafe { device.GetResourceAllocationInfo3(0, 1, &desc1, Some(&count), Some(&list), None) };
    (info.SizeInBytes != u64::MAX && info.Alignment != 0).then_some((info.SizeInBytes, info.Alignment))
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].load(Relaxed));
    let members = state().as_ref().map_or(0, |s| s.members.len());
    tracing::debug!(
        "memory of the alias pool, shared on the host (on: {}): {members} title objects in it now; layouts made {}, the last \
         of {} members, {} MB with memory of its own each, {} MB in its heaps; host copies placed in a heap since the start: \
         {} textures, {} buffers; made with memory of their own: {} not in the layout (made after it), {} of another \
         description than laid out, {} whose placement the host refused (each expected 0); layouts put off because the \
         pages' table was busy {}, heaps refused {}",
        u8::from(crate::cardmem::share_pool()),
        c[LAID_OUT],
        LAST[0].load(Relaxed),
        LAST[1].load(Relaxed) >> 20,
        LAST[2].load(Relaxed) >> 20,
        c[PLACED_TEXTURES],
        c[PLACED_BUFFERS],
        c[LATE],
        c[UNLIKE],
        c[REFUSED],
        c[BUSY],
        c[NO_HEAP],
    );
}

#[cfg(test)]
mod pack_tests {
    use super::{Item, Packing, pack_largest_first, pack_lowest_first};

    /// No two members that share no page overlap, and each lies on its
    /// alignment, whatever the sizes and the sharing.
    #[test]
    fn members_that_share_no_page_never_overlap() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for _ in 0..50 {
            let items: Vec<Item> = (0..60)
                .map(|_| Item { size: (1 + next(40)) << 16, alignment: 1 << (16 + 4 * next(2)), heap: next(2) as usize })
                .collect();
            let mut shares = vec![vec![false; items.len()]; items.len()];
            for i in 0..items.len() {
                for j in 0..i {
                    let both = next(4) == 0;
                    shares[i][j] = both;
                    shares[j][i] = both;
                }
            }
            for pack in [pack_largest_first, pack_lowest_first] {
                let Packing { offsets, placed } = pack(&items, &shares, 2);
                assert_eq!(placed.iter().map(Vec::len).sum::<usize>(), items.len());
                for (i, a) in items.iter().enumerate() {
                    assert_eq!(offsets[i] % a.alignment, 0);
                    for (j, b) in items.iter().enumerate().take(i) {
                        let apart = offsets[i] + a.size <= offsets[j] || offsets[j] + b.size <= offsets[i];
                        assert!(a.heap != b.heap || shares[i][j] || apart, "members {i} and {j} overlap");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod kind_tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAGS,
    };

    fn texture(flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Flags: flags, ..Default::default() }
    }

    /// On a host whose heaps hold one kind, a member with the render target
    /// flag added to its unordered access goes to the targets' heap
    /// (`crate::barriers::clearable`).
    #[test]
    fn a_member_with_the_render_target_flag_goes_to_the_targets_heap() {
        let unordered = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        assert_eq!(kind(&texture(unordered)), 1);
        assert_eq!(kind(&texture(D3D12_RESOURCE_FLAGS(unordered.0 | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0))), 0);
        assert_eq!(kind(&buffer_desc(1 << 16)), 2);
    }

    /// The pool places a copy only where the description it is asked for has
    /// the flags of the member's, so the flag added to one must be added to
    /// the other.
    #[test]
    fn the_flags_of_a_description_tell_two_members_apart() {
        let unordered = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let flagged = texture(D3D12_RESOURCE_FLAGS(unordered.0 | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0));
        assert!(same(&flagged, &flagged));
        assert!(!same(&flagged, &texture(unordered)));
    }
}
