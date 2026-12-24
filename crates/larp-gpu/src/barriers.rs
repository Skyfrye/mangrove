//! The title's barrier groups and the layer's own waits on host lists.
//!
//! The title records its orderings as barrier groups only (`BarrierX`,
//! `crate::list` `barrier_groups`): PC `D3D12_BARRIER_GROUP`s of buffer and
//! texture barriers, the values PC sync, access and layout constants.
//! Each call goes to the host as one `Barrier` call: its buffer
//! entries as global barriers, one per entry with its four values
//! unchanged (those that order nothing on the host, SyncBefore or
//! SyncAfter NONE, are dropped), and its texture entries as texture
//! barriers on the host textures ([`Read::texture`]). A buffer barrier's
//! resource has no host counterpart: a title buffer's bytes are served by
//! whichever host buffer holds their address (its host copy,
//! `crate::shadow`; the graphics heap's one buffer, `crate::heapfeed`; a
//! piece's buffer, `crate::pieces`), so no one host
//! resource stands for it. The layer's own waits become global barriers
//! that name what follows them ([`Wait`]).
//!
//! # Textures
//!
//! A title texture's host texture is in the layout the title's records
//! state, subresource by subresource, at every point of the order in which
//! the lists are submitted. The title makes that true by itself: it creates
//! the texture with its initial layout (the host texture is made in it,
//! `crate::resource` `hosted`, at its first use or at the first barrier
//! that names it, so that none is recorded without it), records a barrier
//! wherever a use needs another layout, and states a list's first use of a
//! texture in a list of its own that it submits ahead.
//! The layer changes no title texture's
//! layout for a use that mirrors a title command (a draw's targets, a
//! table's views, a copy, a clear, a resolve): the title recorded the
//! layout each needs. A host texture named by enhanced barriers is named by
//! no legacy `ResourceBarrier` (the specification allows the two on one
//! texture only through the common state): a legacy transition of the
//! title's is recorded as the texture barrier it stands for
//! ([`title_transition`]), its other legacy barriers of a texture name no
//! resource (`crate::list` `host_barrier`). The layer's own textures (a
//! depth texture's twins, an object at a loaded handle,
//! `crate::resource::HostTexture::rest`) keep legacy states, and an entry
//! of the title's that names one is not passed.
//!
//! An entry is translated by itself, so the layout before one entry is the
//! layout after the entry before it without the layer keeping any
//! ([`side`]):
//! - SHADER_RESOURCE becomes GENERIC_READ, and an access SHADER_RESOURCE
//!   in a read layout also has COPY_SOURCE, its sync COPY: a texture the
//!   title's shaders read is one the layer's copies read too (frame
//!   generation's copies of the upscaler's inputs, a cast view's copy),
//!   with no barrier of the layer's. A list cannot bracket such a read: it
//!   does not know the layout a texture has at its start.
//! - Layout 31, the back buffer handed to the display (state 22), becomes
//!   the common layout with any access: the layer reads the frame from it
//!   there (`crate::host` `present`).
//! - UNORDERED_ACCESS on a depth texture becomes the common layout with
//!   any access. The host gives a depth texture no unordered access: the
//!   shaders write its colour twin (`crate::resource::Twin`), and the
//!   common layout holds the reads and writes of the copies between the
//!   two, which stand at these entries: behind one that enters the layout
//!   the depth texture is copied to the twin, ahead of one that leaves it
//!   the twin to the depth texture ([`Read::twins`]). The entry's sync
//!   and access are also passed as a global barrier, which orders the
//!   twin's writes and reads: the texture barrier does not name the twin.
//! - A texture in the alias pool's heap (`crate::poolheap`) that an entry
//!   takes out of the undefined layout with the discard flag, for shaders,
//!   is given zeros at that entry ([`taken`]): the host's discard leaves in
//!   it what the last member to use that memory wrote.
//! - Everything else, the subresource range and the flags, is the title's.
//!
//! What the layer records of its own on a title texture outside these: at
//! a submission, ahead of or behind its lists (uploads, the copy back of
//! written textures, the capture, the present), bracketed from and to the
//! layout each subresource has there ([`bracket`]), which each list's
//! entries are applied to when the list is submitted
//! (`crate::host::HostList::layouts_submitted`).
//!
//! An indirect record is ordered before its fetch by the title's barriers
//! alone, passed through, wherever they stand on the one host queue, and by
//! its waits for memory values, which need no barrier: the write a queue
//! waits for ends its `ExecuteCommandLists` call
//! (`crate::host::Host::send_groups`), the waiter's list is sent after it,
//! and D3D12 finishes and flushes a call's work at its completion
//! (DirectX-Specs `D3D12EnhancedBarriers.md`). The layer orders only what it
//! writes itself, the clamp's scratch ([`Wait::ClampAfter`]).
//!
//! With diagnostics each call and each wait of the layer's own is a line of
//! the frame dump's ops file, and the diagnostics report counts them.

use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_GROUP, D3D12_BARRIER_GROUP_0, D3D12_BARRIER_TYPE_GLOBAL, D3D12_BARRIER_TYPE_TEXTURE,
    D3D12_GLOBAL_BARRIER, D3D12_RESOURCE_DIMENSION, D3D12_TEXTURE_BARRIER, ID3D12DescriptorHeap,
    ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7, ID3D12Resource,
};
use windows::core::Interface;

use crate::host::HostList;

// D3D12_BARRIER_SYNC bits.
pub(crate) const SYNC_NONE: u32 = 0;
pub(crate) const SYNC_ALL: u32 = 0x1;
const SYNC_INDEX_INPUT: u32 = 0x4;
const SYNC_DEPTH_STENCIL: u32 = 0x20;
const SYNC_COMPUTE_SHADING: u32 = 0x80;
pub(crate) const SYNC_COPY: u32 = 0x200;
pub(crate) const SYNC_EXECUTE_INDIRECT: u32 = 0x800;
pub(crate) const SYNC_ALL_SHADING: u32 = 0x1000;
// D3D12_BARRIER_ACCESS bits.
pub(crate) const ACCESS_COMMON: u32 = 0;
const ACCESS_INDEX_BUFFER: u32 = 0x4;
pub(crate) const ACCESS_UNORDERED_ACCESS: u32 = 0x10;
const ACCESS_DEPTH_STENCIL_WRITE: u32 = 0x20;
pub(crate) const ACCESS_SHADER_RESOURCE: u32 = 0x80;
pub(crate) const ACCESS_INDIRECT_ARGUMENT: u32 = 0x200;
pub(crate) const ACCESS_COPY_DEST: u32 = 0x400;
pub(crate) const ACCESS_COPY_SOURCE: u32 = 0x800;
const ACCESS_NO_ACCESS: u32 = 0x8000_0000;
// D3D12_BARRIER_LAYOUT values; 31 is the console's for a back buffer handed
// to the display.
pub(crate) const LAYOUT_UNDEFINED: u32 = u32::MAX;
pub(crate) const LAYOUT_COMMON: u32 = 0;
const LAYOUT_GENERIC_READ: u32 = 1;
const LAYOUT_RENDER_TARGET: u32 = 2;
pub(crate) const LAYOUT_UNORDERED_ACCESS: u32 = 3;
const LAYOUT_DEPTH_STENCIL_WRITE: u32 = 4;
const LAYOUT_DEPTH_STENCIL_READ: u32 = 5;
const LAYOUT_SHADER_RESOURCE: u32 = 6;
pub(crate) const LAYOUT_COPY_SOURCE: u32 = 7;
pub(crate) const LAYOUT_COPY_DEST: u32 = 8;
const LAYOUT_RESOLVE_SOURCE: u32 = 9;
const LAYOUT_RESOLVE_DEST: u32 = 10;
const LAYOUT_SHADING_RATE_SOURCE: u32 = 11;
const LAYOUT_DIRECT_GENERIC_READ: u32 = 19;
const LAYOUT_DIRECT_UNORDERED_ACCESS: u32 = 20;
const LAYOUT_DISPLAYED: u32 = 31;

/// The sync bits the title's sync mapping gives (`gctx_state_code_to_barrier_sync`
/// 0x144E3A780; the title's global barrier ORs pending ones): ALL,
/// INDEX_INPUT, VERTEX_SHADING, PIXEL_SHADING, DEPTH_STENCIL, RENDER_TARGET,
/// COMPUTE_SHADING, COPY, RESOLVE, EXECUTE_INDIRECT, ALL_SHADING.
const SYNC_IMAGE: u32 = 0x1 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800 | 0x1000;
/// The access bits its access mapping gives (`gctx_state_code_to_barrier_access`
/// 0x144E3A820); NO_ACCESS only alone.
const ACCESS_IMAGE: u32 =
    0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800 | 0x1000 | 0x2000 | 0x10000;

/// The accesses each texture layout allows, for the layouts no other
/// contains (the specification's "Layout Access Compatibility", a direct
/// queue's): COMMON (SHADER_RESOURCE, COPY_DEST, COPY_SOURCE,
/// UNORDERED_ACCESS), GENERIC_READ (SHADER_RESOURCE, COPY_SOURCE,
/// DEPTH_STENCIL_READ, RESOLVE_SOURCE, SHADING_RATE_SOURCE), RENDER_TARGET,
/// DEPTH_STENCIL_WRITE (with DEPTH_STENCIL_READ), RESOLVE_DEST. The other
/// access bits are a buffer's, which has no layout.
const LAYOUTS: [u32; 5] = [0x80 | 0x400 | 0x800 | 0x10, 0x80 | 0x800 | 0x40 | 0x2000 | 0x10000, 0x8, 0x20 | 0x40, 0x1000];

/// The most groups a title call has (its batch holds 256), and records of
/// one kind (1,024).
const MOST_GROUPS: u32 = 256;
const MOST_RECORDS: u32 = 1024;

const GROUP_TEXTURE: u32 = 1;
const GROUP_BUFFER: u32 = 2;

/// `D3D12_BARRIER_GROUP` as the title builds it.
#[repr(C)]
struct Group {
    kind: u32,
    count: u32,
    records: *const u8,
}

/// `D3D12_BUFFER_BARRIER`.
#[repr(C)]
struct BufferRecord {
    sync: [u32; 2],
    access: [u32; 2],
    resource: usize,
    offset: u64,
    size: u64,
}

/// `D3D12_TEXTURE_BARRIER`, with its `D3D12_BARRIER_SUBRESOURCE_RANGE`
/// (first mip, mips, first slice, slices, first plane, planes).
#[repr(C)]
struct TextureRecord {
    sync: [u32; 2],
    access: [u32; 2],
    layout: [u32; 2],
    resource: usize,
    sub: [u32; 6],
    flags: u32,
    _pad: u32,
}
/// A texture barrier's first mip level when it names every subresource.
const ALL_SUBRESOURCES: u32 = u32::MAX;
const _: () = assert!(size_of::<Group>() == 16);
const _: () = assert!(size_of::<BufferRecord>() == 40);
const _: () = assert!(size_of::<TextureRecord>() == 64);
const _: () = assert!(size_of::<Global>() == size_of::<D3D12_GLOBAL_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<D3D12_TEXTURE_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<TextureRecord>());

/// A texture barrier on a host texture (`D3D12_TEXTURE_BARRIER`'s layout):
/// sync, access and layout before and after, the texture (borrowed: whoever
/// records the barrier holds it), the subresource range (an index with no
/// mip count, all of them for `u32::MAX`; or first mip, mips, first slice,
/// slices, first plane, planes) and the flags (1: discard).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Texture {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
    pub(crate) layout: [u32; 2],
    resource: *mut core::ffi::c_void,
    pub(crate) sub: [u32; 6],
    flags: u32,
}

/// Every subresource of a texture, as a barrier's range.
pub(crate) const WHOLE: [u32; 6] = [ALL_SUBRESOURCES, 0, 0, 0, 0, 0];

/// The title layouts in which the title writes a texture (target,
/// unordered access, depth write, copy and resolve destination, the direct
/// queue's of these): a list whose entry takes a texture to one names it
/// as written for the order between the host queues
/// (`crate::host::HostList::stated`).
fn written_layout(layout: u32) -> bool {
    // (26 and 29, the compute queue's, with `LARP_COMPUTE_WRITTEN`: ported from
    // larp-more-better crates/larp-gpu/src/barriers.rs (v0.5.2), GPL-3.0-or-later.)
    matches!(layout, 2 | 3 | 4 | 8 | 10 | 20 | 23) || crate::pixguards::compute_written(layout)
}

/// One side of a title texture entry on the host: the layout, access and
/// sync of the title's `(layout, access, sync)` (the module's notes say why
/// each). `depth_unordered`: the texture is a depth texture the title also
/// asks unordered access for.
fn side(layout: u32, access: u32, sync: u32, depth_unordered: bool) -> (u32, u32, u32) {
    let on = crate::aliasfresh::layouts_on();
    if on && crate::aliasfresh::widened(layout, on) != layout {
        crate::aliasfresh::note_widened(layout);
    }
    side_with(layout, access, sync, depth_unordered, on)
}

/// [`side`] with the switch `LARP_ALIAS_LAYOUTS` as `widen`: the queues'
/// own shader-read layouts (21, 27) as their generic read (19, 25), with a
/// copy's read beside a shader's as for the plain ones (`crate::aliasfresh`;
/// ported from larp-more-better v0.5.1 `barriers.rs`).
fn side_with(layout: u32, access: u32, sync: u32, depth_unordered: bool, widen: bool) -> (u32, u32, u32) {
    let layout = crate::aliasfresh::widened(layout, widen);
    // (ALL names every stage: no other bit goes with it. NONE goes with no
    // access.)
    let with_copy = |sync: u32| if sync & SYNC_ALL != 0 || sync == SYNC_NONE { sync } else { sync | SYNC_COPY };
    let (layout, access, sync) = match layout {
        LAYOUT_DISPLAYED => (LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL),
        LAYOUT_UNORDERED_ACCESS if depth_unordered => {
            if access == ACCESS_NO_ACCESS {
                (LAYOUT_COMMON, access, sync)
            } else {
                (LAYOUT_COMMON, ACCESS_COMMON, with_copy(sync))
            }
        }
        LAYOUT_SHADER_RESOURCE | LAYOUT_GENERIC_READ | LAYOUT_DIRECT_GENERIC_READ => {
            let layout = if layout == LAYOUT_SHADER_RESOURCE { LAYOUT_GENERIC_READ } else { layout };
            if access != ACCESS_NO_ACCESS && access & ACCESS_SHADER_RESOURCE != 0 {
                (layout, access | ACCESS_COPY_SOURCE, with_copy(sync))
            } else {
                (layout, access, sync)
            }
        }
        crate::aliasfresh::COMPUTE_GENERIC_READ if widen && access != ACCESS_NO_ACCESS && access & ACCESS_SHADER_RESOURCE != 0 => {
            (layout, access | ACCESS_COPY_SOURCE, with_copy(sync))
        }
        _ => (layout, access, sync),
    };
    // Direct3D 12 takes a sync of NONE with NO_ACCESS alone, and any sync
    // with NO_ACCESS: a title pair of NONE with an access is sent with
    // ALL, which the access may always go with. The title's pair went to
    // the host as it was, an invalid barrier there (found in a review of
    // the ports, 12-14; DismalWraps/Palmline 2d7d203 has the same rule).
    // No run has shown the title to state such a pair: `NONE_WITH_ACCESS`
    // counts them.
    (layout, access, if sync == SYNC_NONE && access != ACCESS_NO_ACCESS { SYNC_ALL } else { sync })
}

#[cfg(test)]
mod alias_layout_tests {
    use super::*;

    const SHADER: u32 = ACCESS_SHADER_RESOURCE;
    const PIXEL_SHADING: u32 = 0x10;
    const DIRECT_SHADER_RESOURCE: u32 = 21;
    const COMPUTE_GENERIC_READ: u32 = 25;
    const COMPUTE_SHADER_RESOURCE: u32 = 27;

    // (The source's test, larp-more-better v0.5.1 `barriers.rs`, less its
    // SPLIT case, a sync the layer does not name.)
    #[test]
    fn queue_shader_resource_layouts_widen_to_queue_generic_read_with_copy_source() {
        let on = |layout, access, sync| side_with(layout, access, sync, false, true);
        assert_eq!(
            on(DIRECT_SHADER_RESOURCE, SHADER, PIXEL_SHADING),
            (LAYOUT_DIRECT_GENERIC_READ, SHADER | ACCESS_COPY_SOURCE, PIXEL_SHADING | SYNC_COPY),
        );
        assert_eq!(on(DIRECT_SHADER_RESOURCE, SHADER, SYNC_ALL), (LAYOUT_DIRECT_GENERIC_READ, SHADER | ACCESS_COPY_SOURCE, SYNC_ALL));
        assert_eq!(on(DIRECT_SHADER_RESOURCE, ACCESS_NO_ACCESS, SYNC_NONE), (LAYOUT_DIRECT_GENERIC_READ, ACCESS_NO_ACCESS, SYNC_NONE));
        assert_eq!(
            on(COMPUTE_SHADER_RESOURCE, SHADER, SYNC_COMPUTE_SHADING),
            (COMPUTE_GENERIC_READ, SHADER | ACCESS_COPY_SOURCE, SYNC_COMPUTE_SHADING | SYNC_COPY),
        );
        assert_eq!(
            on(COMPUTE_GENERIC_READ, SHADER, SYNC_COMPUTE_SHADING),
            (COMPUTE_GENERIC_READ, SHADER | ACCESS_COPY_SOURCE, SYNC_COMPUTE_SHADING | SYNC_COPY),
        );
        assert_eq!(on(COMPUTE_SHADER_RESOURCE, ACCESS_NO_ACCESS, SYNC_NONE), (COMPUTE_GENERIC_READ, ACCESS_NO_ACCESS, SYNC_NONE));
        // What the widening is for: the layout the source is left in holds
        // the copy's read.
        assert!(!holds(DIRECT_SHADER_RESOURCE, ACCESS_COPY_SOURCE));
        assert!(holds(on(DIRECT_SHADER_RESOURCE, SHADER, SYNC_ALL).0, ACCESS_COPY_SOURCE));
    }

    #[test]
    fn with_the_switch_off_every_side_goes_as_it_did() {
        // The three layouts the switch touches go as the title states them.
        for (layout, sync) in [(DIRECT_SHADER_RESOURCE, PIXEL_SHADING), (COMPUTE_SHADER_RESOURCE, SYNC_COMPUTE_SHADING), (COMPUTE_GENERIC_READ, SYNC_COMPUTE_SHADING)] {
            assert_eq!(side_with(layout, SHADER, sync, false, false), (layout, SHADER, sync));
            assert_eq!(side_with(layout, ACCESS_NO_ACCESS, SYNC_NONE, false, false), (layout, ACCESS_NO_ACCESS, SYNC_NONE));
        }
        // And the switch changes no other layout's side.
        for layout in (0..=31).filter(|l| ![21, 25, 27].contains(l)).chain([LAYOUT_UNDEFINED]) {
            for (access, sync) in [(SHADER, PIXEL_SHADING), (ACCESS_COMMON, SYNC_ALL), (ACCESS_NO_ACCESS, SYNC_NONE), (SHADER, SYNC_NONE)] {
                for depth_unordered in [false, true] {
                    assert_eq!(
                        side_with(layout, access, sync, depth_unordered, true),
                        side_with(layout, access, sync, depth_unordered, false),
                        "layout {layout}"
                    );
                }
            }
        }
    }
}

/// Sides of title texture entries that named an access with a sync of
/// NONE and were sent with ALL ([`side`]).
static NONE_WITH_ACCESS: crate::tally::Tally =
    crate::tally::Tally::new("a title texture barrier named an access with a sync of NONE; sent to the host with ALL");

/// Title texture entries with a sync of NONE on either side (with
/// NO_ACCESS, a well-formed pair: the texture is not used before, or
/// after, in the call that runs the list). How many there are decides
/// whether the scope rule of Direct3D 12's debug layer (its error 1417)
/// is worth a run.
static NONE_SIDES: crate::tally::Tally =
    crate::tally::Tally::new("a title texture barrier had a sync of NONE on one side");

/// The layout a title texture's host texture is made in for the layout the
/// title creates it with ([`side`]'s; a texture the title creates in no
/// layout, a member of its alias pool, in the common one: the first
/// barrier that names it leaves UNDEFINED, which any layout may be left
/// as).
pub(crate) fn made_in(layout: u32, depth_unordered: bool) -> u32 {
    match side(layout, ACCESS_COMMON, SYNC_ALL, depth_unordered).0 {
        LAYOUT_UNDEFINED => LAYOUT_COMMON,
        layout => layout,
    }
}

/// A legacy resource state the title creates a texture in, as the layout
/// the enhanced barriers specification gives a texture created in it.
pub(crate) fn state_layout(state: u32) -> u32 {
    match crate::host::texture_state(state) {
        0 => LAYOUT_COMMON,
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        0x20 => LAYOUT_DEPTH_STENCIL_READ,
        0x40 | 0x80 | 0xc0 => LAYOUT_SHADER_RESOURCE,
        0x400 => LAYOUT_COPY_DEST,
        0x800 => LAYOUT_COPY_SOURCE,
        0x1000 => LAYOUT_RESOLVE_DEST,
        0x2000 => LAYOUT_RESOLVE_SOURCE,
        0x100_0000 => LAYOUT_SHADING_RATE_SOURCE,
        // Several read states together: with the depth read, the direct
        // queue's (every host queue is one), which holds it.
        state if state & 0x20 != 0 => LAYOUT_DIRECT_GENERIC_READ,
        _ => LAYOUT_GENERIC_READ,
    }
}

/// Whether a texture in host layout `layout` may be used with `access`
/// (one of COPY_SOURCE, COPY_DEST, SHADER_RESOURCE) with no change of
/// layout, by the specification's table of the accesses each layout is
/// compatible with.
pub(crate) fn holds(layout: u32, access: u32) -> bool {
    match access {
        ACCESS_SHADER_RESOURCE => matches!(layout, 0 | 1 | 6 | 18 | 19 | 21),
        ACCESS_COPY_SOURCE => matches!(layout, 0 | 1 | 7 | 18 | 19 | 22),
        ACCESS_COPY_DEST => matches!(layout, 0 | 8 | 18 | 23),
        _ => false,
    }
}

/// Whether barrier range `sub` (`D3D12_BARRIER_SUBRESOURCE_RANGE`: one
/// index, or mips, slices and planes from and how many) covers subresource
/// `subresource` of a texture of `shape` (mips, slices, planes).
pub(crate) fn subresource_in_range(shape: [u32; 3], sub: [u32; 6], subresource: u32) -> bool {
    let [mips, slices, planes] = shape;
    let Some(total) = mips.checked_mul(slices).and_then(|n| n.checked_mul(planes)) else {
        return false;
    };
    if subresource >= total {
        return false;
    }
    if sub[1] == 0 {
        return sub[0] == u32::MAX || sub[0] == subresource;
    }
    let mip = subresource % mips;
    let slice = (subresource / mips) % slices;
    let plane = subresource / (mips * slices);
    mip >= sub[0]
        && mip < sub[0].saturating_add(sub[1])
        && slice >= sub[2]
        && slice < sub[2].saturating_add(sub[3])
        && plane >= sub[4]
        && plane < sub[4].saturating_add(sub[5])
}

/// The layout subresource `subresource` of a texture of `shape` has after
/// the barriers `entries` (range, layout, in recording order) from
/// `initial`; `None` past its subresources.
pub(crate) fn resolve_subresource_layout(
    shape: [u32; 3],
    initial: u32,
    entries: impl IntoIterator<Item = ([u32; 6], u32)>,
    subresource: u32,
) -> Option<u32> {
    let [mips, slices, planes] = shape;
    let total = mips.checked_mul(slices)?.checked_mul(planes)?;
    if subresource >= total {
        return None;
    }
    let mut layout = initial;
    for (sub, stated) in entries {
        if subresource_in_range(shape, sub, subresource) {
            layout = stated;
        }
    }
    Some(layout)
}

/// The texture barriers that take host texture `texture` of a title
/// texture, at a submission (ahead of or behind its lists: the layouts it
/// has are those of the lists submitted, `HostTexture::layouts`), to a
/// layout in which a list of the layer's may use it with `access`
/// ([`ACCESS_COPY_SOURCE`], [`ACCESS_COPY_DEST`] or, for a shader of the
/// layer's that reads it, [`ACCESS_SHADER_RESOURCE`]), and those that take
/// it back: none for a subresource whose layout holds the access. One in
/// no layout (the title's last barrier left it UNDEFINED) is taken from
/// and back to UNDEFINED with no access, as the specification asks.
pub(crate) fn bracket(texture: &crate::resource::HostTexture, access: u32) -> (Vec<Texture>, Vec<Texture>) {
    let mut there = Vec::new();
    let mut back = Vec::new();
    for (sub, layout) in texture.layouts() {
        if holds(layout, access) {
            continue;
        }
        let [to, from] = around(&texture.texture, sub, layout, access);
        there.push(to);
        back.push(from);
    }
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    (there, back)
}

/// The barrier that initialises every subresource of `texture`, a texture
/// placed in the alias pool's heap and not used yet, in host layout
/// `layout`, the one it was made in: from the undefined layout with the
/// discard flag (`crate::poolheap::init_on`; ka1qux/clancy-larp 6944a2dd,
/// GPL-3.0).
pub(crate) fn discard_whole(texture: &ID3D12Resource, layout: u32) -> Texture {
    use windows::core::Interface;
    discard_whole_of(texture.as_raw(), layout)
}

/// [`discard_whole`] of the raw texture `resource`. Leaving UNDEFINED asks
/// for no sync and no access before; the discard flag only from UNDEFINED.
fn discard_whole_of(resource: *mut core::ffi::c_void, layout: u32) -> Texture {
    // D3D12_TEXTURE_BARRIER_FLAG_DISCARD.
    const DISCARD: u32 = 0x1;
    Texture {
        sync: [SYNC_NONE, SYNC_ALL],
        access: [ACCESS_NO_ACCESS, ACCESS_COMMON],
        layout: [LAYOUT_UNDEFINED, layout],
        resource,
        sub: WHOLE,
        flags: DISCARD,
    }
}

#[cfg(test)]
mod discard_whole_tests {
    use super::*;

    /// The alias pool's initialisation (`crate::poolheap::init_on`): out of
    /// UNDEFINED with no sync or access, discarded, every subresource, into
    /// the layout the texture was made in.
    #[test]
    fn from_undefined_discarded_whole_into_the_made_layout() {
        for layout in [LAYOUT_COMMON, LAYOUT_RENDER_TARGET, LAYOUT_UNORDERED_ACCESS, LAYOUT_DEPTH_STENCIL_WRITE] {
            let b = discard_whole_of(std::ptr::null_mut(), layout);
            assert_eq!(b.layout, [LAYOUT_UNDEFINED, layout]);
            assert_eq!(b.sync, [SYNC_NONE, SYNC_ALL]);
            assert_eq!(b.access, [ACCESS_NO_ACCESS, ACCESS_COMMON]);
            assert_eq!(b.sub, WHOLE);
            assert_eq!(b.flags, 1);
        }
    }
}

/// The two barriers that take the subresources `sub` of `texture` from
/// `layout` to the layout of `access` ([`ACCESS_COPY_SOURCE`],
/// [`ACCESS_COPY_DEST`] or [`ACCESS_SHADER_RESOURCE`]) and back.
pub(crate) fn around(texture: &ID3D12Resource, sub: [u32; 6], layout: u32, access: u32) -> [Texture; 2] {
    use windows::core::Interface;
    let (to, used) = match access {
        ACCESS_COPY_DEST => (LAYOUT_COPY_DEST, SYNC_COPY),
        ACCESS_SHADER_RESOURCE => (LAYOUT_SHADER_RESOURCE, SYNC_ALL_SHADING),
        _ => (LAYOUT_COPY_SOURCE, SYNC_COPY),
    };
    let resource = texture.as_raw();
    // (UNDEFINED holds no access, and is left and entered with no sync.)
    let (sync, held) = if layout == LAYOUT_UNDEFINED { (SYNC_NONE, ACCESS_NO_ACCESS) } else { (SYNC_ALL, ACCESS_COMMON) };
    [
        Texture { sync: [sync, used], access: [held, access], layout: [layout, to], resource, sub, flags: 0 },
        Texture { sync: [used, sync], access: [access, held], layout: [to, layout], resource, sub, flags: 0 },
    ]
}

/// The two barriers that take the whole of `texture`, a texture of the
/// layer's own that rests in the common layout, to unordered access for a
/// compute pass of the layer's and back (`crate::rr`). The common layout
/// holds the reads of its other users: NGX's evaluation, the layer's
/// shaders.
pub(crate) fn written_by_compute(texture: &ID3D12Resource) -> [Texture; 2] {
    use windows::core::Interface;
    let resource = texture.as_raw();
    let (common, unordered) = (LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS);
    [
        Texture {
            sync: [SYNC_ALL, SYNC_ALL_SHADING],
            access: [ACCESS_COMMON, ACCESS_UNORDERED_ACCESS],
            layout: [common, unordered],
            resource,
            sub: WHOLE,
            flags: 0,
        },
        Texture {
            sync: [SYNC_ALL_SHADING, SYNC_ALL],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON],
            layout: [unordered, common],
            resource,
            sub: WHOLE,
            flags: 0,
        },
    ]
}

/// The two barriers around a copy into `texture` (ours, resting in the
/// common layout): to the copy's destination and back.
pub(crate) fn copied_into(texture: &ID3D12Resource) -> [Texture; 2] {
    use windows::core::Interface;
    let resource = texture.as_raw();
    [
        Texture {
            sync: [SYNC_ALL, SYNC_COPY],
            access: [ACCESS_COMMON, ACCESS_COPY_DEST],
            layout: [LAYOUT_COMMON, LAYOUT_COPY_DEST],
            resource,
            sub: WHOLE,
            flags: 0,
        },
        Texture {
            sync: [SYNC_COPY, SYNC_ALL],
            access: [ACCESS_COPY_DEST, ACCESS_COMMON],
            layout: [LAYOUT_COPY_DEST, LAYOUT_COMMON],
            resource,
            sub: WHOLE,
            flags: 0,
        },
    ]
}

/// The two barriers around a compute pass of the layer's that writes the
/// first subresource of `texture` where it stands in the unordered access
/// layout (the title's upscaler output, written by NGX just before): what
/// wrote it before the pass, the pass, what uses it after, in that order;
/// the layout stays.
pub(crate) fn unordered_around(texture: &ID3D12Resource) -> [Texture; 2] {
    use windows::core::Interface;
    let resource = texture.as_raw();
    let unordered = [LAYOUT_UNORDERED_ACCESS; 2];
    let access = [ACCESS_UNORDERED_ACCESS; 2];
    [
        Texture { sync: [SYNC_ALL, SYNC_ALL_SHADING], access, layout: unordered, resource, sub: [0; 6], flags: 0 },
        Texture { sync: [SYNC_ALL_SHADING, SYNC_ALL], access, layout: unordered, resource, sub: [0; 6], flags: 0 },
    ]
}

/// Diagnostics (the pass recorder's and the capture's copies inside a
/// title list): the two barriers around a copy out of the first
/// subresource of title texture `texture` where a command of the title's
/// in the list just used it with legacy state `last`
/// (`crate::host::HostList::last_use`), by the layout that use needs: a
/// target's, an unordered access view's, a written depth plane's. None
/// where the layout holds the copy's read: any use that reads the texture
/// through a shader's view ([`side`]), and unordered access to a depth
/// texture, which is its twin's. (Not told apart: a depth view that
/// writes the stencil plane alone, which has the depth plane in a read
/// layout; a depth view that writes no plane and is not sampled, whose
/// layout, DEPTH_STENCIL_READ, does not hold the copy's read.)
#[cfg(feature = "diagnostics")]
pub(crate) fn read_first(texture: &ID3D12Resource, last: u32, depth: bool) -> Option<[Texture; 2]> {
    let layout = match last {
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 if !depth => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        _ => return None,
    };
    Some(around(texture, [0, 0, 0, 0, 0, 0], layout, ACCESS_COPY_SOURCE))
}

/// One `Barrier` call of the texture barriers `barriers` into `list`, a
/// list of the layer's own (nothing for none).
pub(crate) fn record_textures(list: &ID3D12GraphicsCommandList, barriers: &[Texture]) {
    if barriers.is_empty() {
        return;
    }
    match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => record(&list7, &[], barriers),
        Err(e) => crate::host::fail(format_args!("a host list is no ID3D12GraphicsCommandList7 ({e})")),
    }
}

/// The barriers that take the whole of a depth texture from the common
/// layout to DEPTH_STENCIL_WRITE and back: around the pass that draws a
/// depth plane's twin into the plane (`crate::host::HostList::twin_out`),
/// where an entry takes the whole texture out of UNORDERED_ACCESS.
pub(crate) fn depth_written(texture: &crate::resource::HostTexture) -> [Texture; 2] {
    use windows::core::Interface;
    let resource = texture.texture.as_raw();
    let (common, write) = (LAYOUT_COMMON, LAYOUT_DEPTH_STENCIL_WRITE);
    [
        Texture {
            sync: [SYNC_ALL, SYNC_DEPTH_STENCIL],
            access: [ACCESS_COMMON, ACCESS_DEPTH_STENCIL_WRITE],
            layout: [common, write],
            resource,
            sub: WHOLE,
            flags: 0,
        },
        Texture {
            sync: [SYNC_DEPTH_STENCIL, SYNC_ALL],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON],
            layout: [write, common],
            resource,
            sub: WHOLE,
            flags: 0,
        },
    ]
}

/// A global barrier: sync before and after, access before and after
/// (`D3D12_GLOBAL_BARRIER`'s layout).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Global {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
}

/// What a group of an unknown type or an entry with a value outside the
/// title's mappings becomes: everything before, everything after.
pub(crate) const FULL: Global = Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] };

impl Global {
    /// Whether what follows it reads indirect arguments behind it: SyncAfter
    /// covers execute-indirect and AccessAfter names indirect arguments or
    /// any access (the test vkd3d-proton makes,
    /// `d3d12_barrier_invalidates_indirect_arguments`).
    pub(crate) fn orders_indirect(&self) -> bool {
        self.sync[1] & (SYNC_ALL | SYNC_EXECUTE_INDIRECT) != 0
            && (self.access[1] == ACCESS_COMMON || self.access[1] & ACCESS_INDIRECT_ARGUMENT != 0)
    }

    /// Whether D3D12 takes its access pair in a global barrier. A global
    /// barrier changes no texture's layout, so it "may not be used in
    /// transitions that otherwise would require a layout change"
    /// (Microsoft's D3D12EnhancedBarriers.md, "Global Barriers"; the debug
    /// layer's id 1331, and the list does not close): the accesses a
    /// texture can be given, before and after together, must be ones a
    /// single layout allows ([`LAYOUTS`]; that this is the runtime's test
    /// is read from its two refusals, DEPTH_STENCIL_WRITE to
    /// SHADER_RESOURCE and the rule for COMMON, not from the
    /// specification). Any access before (COMMON) goes with any after
    /// alone, and NO_ACCESS is no global barrier's.
    fn global_takes(&self) -> bool {
        let [before, after] = self.access;
        if before == ACCESS_COMMON || after == ACCESS_COMMON {
            return after == ACCESS_COMMON && before != ACCESS_NO_ACCESS;
        }
        if before == ACCESS_NO_ACCESS || after == ACCESS_NO_ACCESS {
            return false;
        }
        let textures = (before | after) & LAYOUTS.iter().fold(0, |all, l| all | l);
        LAYOUTS.iter().any(|layout| textures & !layout == 0)
    }

    /// Whether its values are in the image of the title's mappings.
    fn known(&self) -> bool {
        let access = |a: u32| a == ACCESS_NO_ACCESS || a & !ACCESS_IMAGE == 0;
        self.sync.iter().all(|&s| s & !SYNC_IMAGE == 0) && self.access.iter().all(|&a| access(a))
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn text(&self) -> String {
        format!(
            "sync {}>{} access {}>{}",
            sync_name(self.sync[0]),
            sync_name(self.sync[1]),
            access_name(self.access[0]),
            access_name(self.access[1])
        )
    }
}

#[cfg(feature = "diagnostics")]
const SYNC_NAMES: [(u32, &str); 19] = [
    (0x1, "ALL"),
    (0x2, "DRAW"),
    (0x4, "INDEX_INPUT"),
    (0x8, "VERTEX_SHADING"),
    (0x10, "PIXEL_SHADING"),
    (0x20, "DEPTH_STENCIL"),
    (0x40, "RENDER_TARGET"),
    (0x80, "COMPUTE_SHADING"),
    (0x100, "RAYTRACING"),
    (0x200, "COPY"),
    (0x400, "RESOLVE"),
    (0x800, "EXECUTE_INDIRECT"),
    (0x1000, "ALL_SHADING"),
    (0x2000, "NON_PIXEL_SHADING"),
    (0x4000, "EMIT_RTAS_POSTBUILD_INFO"),
    (0x8000, "CLEAR_UAV"),
    (0x80_0000, "BUILD_RTAS"),
    (0x100_0000, "COPY_RTAS"),
    (0x8000_0000, "SPLIT"),
];

#[cfg(feature = "diagnostics")]
const ACCESS_NAMES: [(u32, &str); 18] = [
    (0x1, "VERTEX_BUFFER"),
    (0x2, "CONSTANT_BUFFER"),
    (0x4, "INDEX_BUFFER"),
    (0x8, "RENDER_TARGET"),
    (0x10, "UNORDERED_ACCESS"),
    (0x20, "DEPTH_STENCIL_WRITE"),
    (0x40, "DEPTH_STENCIL_READ"),
    (0x80, "SHADER_RESOURCE"),
    (0x100, "STREAM_OUTPUT"),
    (0x200, "INDIRECT_ARGUMENT"),
    (0x400, "COPY_DEST"),
    (0x800, "COPY_SOURCE"),
    (0x1000, "RESOLVE_DEST"),
    (0x2000, "RESOLVE_SOURCE"),
    (0x4000, "RTAS_READ"),
    (0x8000, "RTAS_WRITE"),
    (0x1_0000, "SHADING_RATE_SOURCE"),
    (0x8000_0000, "NO_ACCESS"),
];

/// The names of the bits of `value`, joined by `|`; bits without a name in
/// hex; `zero` for none.
#[cfg(feature = "diagnostics")]
fn bit_names(value: u32, names: &[(u32, &str)], zero: &str) -> String {
    if value == 0 {
        return zero.to_owned();
    }
    let mut text = String::new();
    let mut left = value;
    for &(bit, name) in names {
        if value & bit != 0 {
            if !text.is_empty() {
                text.push('|');
            }
            text.push_str(name);
            left &= !bit;
        }
    }
    if left != 0 {
        if !text.is_empty() {
            text.push('|');
        }
        text.push_str(&format!("{left:#x}"));
    }
    text
}

#[cfg(feature = "diagnostics")]
fn sync_name(sync: u32) -> String {
    bit_names(sync, &SYNC_NAMES, "NONE")
}

#[cfg(feature = "diagnostics")]
fn access_name(access: u32) -> String {
    bit_names(access, &ACCESS_NAMES, "COMMON")
}

#[cfg(feature = "diagnostics")]
fn layout_name(layout: u32) -> String {
    if layout == u32::MAX { "UNDEFINED".to_owned() } else { layout.to_string() }
}

/// What a title call states, read.
#[derive(Default)]
pub(crate) struct Read {
    /// Entries kept, as global barriers, in the title's order.
    pub(crate) kept: Vec<Global>,
    /// Entries dropped: SyncBefore NONE; SyncAfter NONE (SyncBefore not).
    pub(crate) dropped: [u32; 2],
    /// Whether a kept entry orders execute-indirect after it
    /// ([`Global::orders_indirect`]).
    pub(crate) orders_indirect: bool,
    /// Kept entries given the clamp's read ([`Read::widen`]).
    widened: u32,
    /// Kept entries given any access ([`Read::host_access`]).
    any_access: u32,
    /// The call's texture entries as barriers on the host textures, in the
    /// title's order ([`Read::texture`]), and the host textures they
    /// borrow.
    textures: Vec<Texture>,
    copies: Vec<std::sync::Arc<crate::resource::HostTexture>>,
    /// What each of `textures` says of its texture to the list
    /// (`crate::host::HostList::stated`): its place in `copies`, and
    /// whether the entry goes to a layout the title writes it in.
    says: Vec<(usize, bool)>,
    /// The entries that take a depth texture with a colour twin into
    /// UNORDERED_ACCESS (true) or out of it: the texture's place in
    /// `copies`, its twin and the entry's subresource range. The twin is
    /// given what the depth texture holds behind the first kind, the depth
    /// texture what the twin holds ahead of the second (not where the
    /// other layout is UNDEFINED: nothing is held).
    twins: Vec<(bool, usize, std::sync::Arc<crate::resource::Twin>, [u32; 6])>,
    /// Texture entries whose texture has no host texture (the host refused
    /// it): not passed.
    refused: u32,
    /// The call's texture entries with a sync of NONE on either side, for
    /// [`NONE_SIDES`]: counted once a call ([`read`]), not once an entry.
    none_sides: u32,
    /// The places in `textures` of the entries whose texture is
    /// [`Taken::Cleared`]: each is recorded first as a barrier to
    /// RENDER_TARGET, its subresources cleared to zero, then taken on to the
    /// layout the title named ([`title_groups`]).
    zeroed: Vec<usize>,
    /// As `zeroed`, of those that are [`Taken::Copied`]: recorded as the
    /// title states them, the zeros copied in behind ([`copied_batch`]).
    copied: Vec<usize>,
    /// The call is on a direct list, the only kind a target can be cleared
    /// on.
    direct: bool,
    /// Diagnostics: what the call's texture entries that name a whole
    /// texture state of its layout, one entry a texture in the title's
    /// order: the resource and the layout its last entry goes to; and the
    /// textures of the entries that name a range ([`stated`]).
    #[cfg(feature = "diagnostics")]
    told: Vec<(usize, u32)>,
    #[cfg(feature = "diagnostics")]
    ranged_named: Vec<usize>,
}

/// The groups of a title call `(count, groups)`, read into `read` (emptied
/// first). A group of an unknown type or with a record count outside
/// 1..=1024, a call of more than 256 groups, and an entry with a value
/// outside the title's mappings, become [`FULL`] (counted).
pub(crate) fn read(count: u32, groups: *const u8, read: &mut Read) {
    read.kept.clear();
    read.dropped = [0; 2];
    read.orders_indirect = false;
    read.widened = 0;
    read.any_access = 0;
    read.textures.clear();
    read.copies.clear();
    read.says.clear();
    read.twins.clear();
    read.refused = 0;
    read.none_sides = 0;
    read.zeroed.clear();
    read.copied.clear();
    #[cfg(feature = "diagnostics")]
    {
        read.told.clear();
        read.ranged_named.clear();
    }
    if groups.is_null() || count > MOST_GROUPS {
        #[cfg(feature = "diagnostics")]
        stats::add(stats::UNKNOWN_GROUPS, 1);
        read.keep(FULL);
    } else {
        // SAFETY: the title passes `count` groups.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        #[cfg(feature = "diagnostics")]
        let mut pairs = stats::PAIRS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let pairs = pairs.get_or_insert_with(Default::default);
        #[cfg(feature = "diagnostics")]
        let mut objects = stats::OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let objects = objects.get_or_insert_with(Default::default);
        for group in groups {
            if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS {
                #[cfg(feature = "diagnostics")]
                stats::add(stats::UNKNOWN_GROUPS, 1);
                read.keep(FULL);
                continue;
            }
            match group.kind {
                GROUP_BUFFER => {
                    // SAFETY: the group holds `count` buffer barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::BUFFER_ENTRIES, u64::from(group.count));
                    for r in records {
                        let g = Global { sync: r.sync, access: r.access };
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(g).or_insert(0) += 1;
                            *objects.entry(r.resource).or_insert(0) += 1;
                        }
                        read.take(g);
                    }
                }
                GROUP_TEXTURE => {
                    // SAFETY: the group holds `count` texture barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::TEXTURE_ENTRIES, u64::from(group.count));
                    for r in records {
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(Global { sync: r.sync, access: r.access }).or_insert(0) += 1;
                            if r.sub[1] != 0 || r.sub[0] != ALL_SUBRESOURCES {
                                read.ranged_named.push(r.resource);
                            } else if let Some(t) = read.told.iter_mut().find(|t| t.0 == r.resource) {
                                t.1 = r.layout[1];
                            } else {
                                read.told.push((r.resource, r.layout[1]));
                            }
                        }
                        read.texture(r);
                    }
                }
                _ => {
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::UNKNOWN_GROUPS, 1);
                    read.keep(FULL);
                }
            }
        }
    }
    NONE_SIDES.seen_many(u64::from(read.none_sides));
    #[cfg(feature = "diagnostics")]
    {
        stats::add(stats::PASSED, read.kept.len() as u64);
        stats::add(stats::DROPPED_BEFORE, u64::from(read.dropped[0]));
        stats::add(stats::DROPPED_AFTER, u64::from(read.dropped[1]));
        stats::add(stats::CALLS, 1);
        stats::add(stats::TEXTURES_PASSED, read.textures.len() as u64);
        stats::add(stats::TEXTURES_REFUSED, u64::from(read.refused));
        if read.kept.is_empty() && read.textures.is_empty() {
            stats::add(stats::EMPTY_CALLS, 1);
        }
        if read.orders_indirect {
            stats::add(stats::CALLS_ORDERING_INDIRECT, 1);
        }
    }
}

impl Read {
    /// The kept entries that order execute-indirect after them also order
    /// the clamp's read of the record, a compute shader's (`crate::indirect`)
    /// that stands between them and the fetch: SyncAfter EXECUTE_INDIRECT gets
    /// COMPUTE_SHADING, AccessAfter INDIRECT_ARGUMENT gets SHADER_RESOURCE.
    /// (vkd3d-proton's mapping of the two has both already; D3D12 does not
    /// promise it.)
    fn widen(&mut self) {
        for g in &mut self.kept {
            let before = *g;
            if g.sync[1] & SYNC_EXECUTE_INDIRECT != 0 {
                g.sync[1] |= SYNC_COMPUTE_SHADING;
            }
            if g.access[1] & ACCESS_INDIRECT_ARGUMENT != 0 {
                g.access[1] |= ACCESS_SHADER_RESOURCE;
            }
            self.widened += u32::from(*g != before);
        }
    }

    /// The kept entries whose access pair D3D12 refuses in a global barrier
    /// ([`Global::global_takes`]: the title states them of one buffer)
    /// keep their syncs, which order, and name any access before and
    /// after.
    fn host_access(&mut self) {
        for g in &mut self.kept {
            if !g.global_takes() {
                g.access = [ACCESS_COMMON, ACCESS_COMMON];
                self.any_access += 1;
            }
        }
        #[cfg(feature = "diagnostics")]
        stats::add(stats::ANY_ACCESS, u64::from(self.any_access));
    }

    /// One texture entry of a group, as a barrier on the texture's host
    /// texture (made now if it is not: the module's notes), with what it
    /// says to the list and to the texture's twin.
    fn texture(&mut self, r: &TextureRecord) {
        use windows::core::Interface;
        let resource = r.resource as crate::object::This;
        let Some((copy, twin)) = (!resource.is_null()).then(|| crate::resource::host_side(resource)).flatten() else {
            self.refused += 1;
            return;
        };
        // A texture of the layer's own (an object at a loaded handle,
        // `crate::resource::HostTexture::rest`): its uses move it.
        if copy.rest().is_some() {
            return;
        }
        let depth_unordered = crate::resource::depth_and_unordered(resource);
        let [before, after] = [0, 1].map(|i| side(r.layout[i], r.access[i], r.sync[i], depth_unordered));
        if r.sync[0] == SYNC_NONE || r.sync[1] == SYNC_NONE {
            self.none_sides += 1;
            // (The displayed layout's side is ALL whatever the title said.)
            for (i, host) in [before, after].into_iter().enumerate() {
                if r.sync[i] == SYNC_NONE && host.2 != SYNC_NONE && r.layout[i] != LAYOUT_DISPLAYED {
                    NONE_WITH_ACCESS.seen(|| {
                        format!(
                            ": the {} side, the title's layout {:#x} and access {:#x}",
                            if i == 0 { "before" } else { "after" },
                            r.layout[i],
                            r.access[i]
                        )
                    });
                }
            }
        }
        let at = match self.copies.iter().position(|c| std::sync::Arc::ptr_eq(c, &copy)) {
            Some(at) => at,
            None => {
                self.copies.push(copy.clone());
                self.copies.len() - 1
            }
        };
        if let Some(twin) = twin {
            // The shaders' unordered access is the twin's, a texture the
            // entry does not name: its sync and access also as a global
            // barrier, which orders the twin's writes and reads as the
            // entry orders the depth texture's.
            self.take(Global { sync: r.sync, access: r.access });
            let [from, to] = r.layout;
            if from == LAYOUT_UNDEFINED && to == LAYOUT_UNORDERED_ACCESS {
                // (Nothing to give the twin; what is written to it goes back all the same.)
                twin.stencil.from_undefined();
            } else if to == LAYOUT_UNORDERED_ACCESS && from != LAYOUT_UNORDERED_ACCESS {
                self.twins.push((true, at, twin, r.sub));
            } else if from == LAYOUT_UNORDERED_ACCESS && !matches!(to, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED) {
                self.twins.push((false, at, twin, r.sub));
            }
        }
        let mut zeros = false;
        // (Only an entry out of the undefined layout takes a texture into
        // use: the others cost no query of the resource.)
        if self.direct && r.layout[0] == LAYOUT_UNDEFINED && r.layout[1] != LAYOUT_UNDEFINED && copy.pooled() {
            // SAFETY: a plain query on a live resource.
            let desc = unsafe { copy.texture.GetDesc() };
            if let Some(taken) = taken(r.layout, r.flags, desc.Flags, desc.Format.0 as u32, desc.SampleDesc.Count) {
                note_taken(taken);
                let list = match taken {
                    Taken::Cleared => Some(&mut self.zeroed),
                    Taken::Copied => Some(&mut self.copied),
                    _ => None,
                };
                zeros = list.is_some();
                list.into_iter().for_each(|list| list.push(self.textures.len()));
            }
        }
        self.textures.push(Texture {
            sync: [before.2, after.2],
            access: [before.1, after.1],
            layout: [before.0, after.0],
            resource: copy.texture.as_raw(),
            sub: r.sub,
            flags: r.flags,
        });
        self.says.push((at, zeros || written_layout(r.layout[1])));
    }

    fn keep(&mut self, g: Global) {
        self.orders_indirect |= g.orders_indirect();
        self.kept.push(g);
    }

    /// One entry of a group: kept, dropped, or made [`FULL`].
    fn take(&mut self, g: Global) {
        if !g.known() {
            #[cfg(feature = "diagnostics")]
            stats::add(stats::UNKNOWN_VALUES, 1);
            self.keep(FULL);
        } else if g.sync[0] == SYNC_NONE {
            self.dropped[0] += 1;
        } else if g.sync[1] == SYNC_NONE {
            self.dropped[1] += 1;
        } else {
            self.keep(g);
        }
    }
}

/// The ops line of a title call `(count, groups)` that [`read`] read into
/// `read`: each entry in the title's order, then what was kept, and what the
/// host was given (`recorded`).
#[cfg(feature = "diagnostics")]
pub(crate) fn describe(count: u32, groups: *const u8, read: &Read, recorded: &str) -> String {
    let mut text = String::from("title barriers:");
    if groups.is_null() || count > MOST_GROUPS {
        text.push_str(&format!(" {count} groups at {groups:?}: not read"));
    } else {
        // SAFETY: as in `read`.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        let mut first = true;
        for group in groups {
            let mut entry = |s: String| {
                text.push_str(if first { " " } else { "; " });
                text.push_str(&s);
                first = false;
            };
            match group.kind {
                _ if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS => {
                    entry(format!("group of type {} with {} records: not read", group.kind, group.count))
                }
                GROUP_BUFFER => {
                    // SAFETY: as in `read`.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    for r in records {
                        let range = if (r.offset, r.size) == (0, u64::MAX) {
                            String::new()
                        } else {
                            format!(" range {:#x}+{:#x}", r.offset, r.size)
                        };
                        entry(format!(
                            "buffer {:#x}{range} {}",
                            r.resource,
                            Global { sync: r.sync, access: r.access }.text()
                        ));
                    }
                }
                GROUP_TEXTURE => {
                    // SAFETY: as in `read`.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    for r in records {
                        let s = r.sub;
                        entry(format!(
                            "texture {:#x} sub {}+{} {}+{} plane {}+{} {} layout {}>{} flags {:#x}",
                            r.resource,
                            s[0],
                            s[1],
                            s[2],
                            s[3],
                            s[4],
                            s[5],
                            Global { sync: r.sync, access: r.access }.text(),
                            layout_name(r.layout[0]),
                            layout_name(r.layout[1]),
                            r.flags
                        ));
                    }
                }
                kind => entry(format!("group of unknown type {kind} with {} records", group.count)),
            }
        }
    }
    let widened = if read.widened > 0 {
        format!(" ({} given COMPUTE_SHADING / SHADER_RESOURCE for the clamp's read)", read.widened)
    } else {
        String::new()
    };
    let widened = if read.any_access > 0 {
        format!("{widened} ({} given any access: pairs no global barrier takes)", read.any_access)
    } else {
        widened
    };
    text.push_str(&format!(
        " -> {} global{widened}, {} dropped (SyncBefore NONE {}, SyncAfter NONE {}){}; {recorded}",
        read.kept.len(),
        read.dropped[0] + read.dropped[1],
        read.dropped[0],
        read.dropped[1],
        if read.orders_indirect { ", orders execute-indirect" } else { "" },
    ));
    text
}

/// A wait of the layer's own: what follows it, and why.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wait {
    /// After the clamp's dispatch, before the executions read its scratch
    /// (`crate::indirect`).
    ClampAfter,
    /// After the depth-of-field temporal resolve's dispatch on an RTX 50 card
    /// (`LARP_BLACKWELL_DOF_BARRIER`): its history is read as a typed view.
    BlackwellDofAfter,
    /// After the window lights' culling dispatch (`LARP_WINDOW_LIGHTS_WAIT`):
    /// later work reads its visibility list and draw arguments.
    WindowVisibility,
    /// Before a copy on the card (`crate::list` `copy_owned`, the texture
    /// and buffer copies of memory the GPU owns).
    CopyBefore,
    /// Between the two copies through a list buffer of `copy_owned`.
    CopyBetween,
    /// After a copy on the card.
    CopyAfter,
    /// Before the byte dump's copies (`LARP_DUMP_DRAW_BYTES`).
    #[cfg(feature = "diagnostics")]
    Dump,
}

/// `CS_SceneColorTemporalResolveDualOutputDOFAware`.
const DOF_RESOLVE: &str = "c89f7bd38af4f529";

/// `CS_DistanceWindowEmissivesCulling`.
const WINDOW_CULLING: &str = "a1f6cdf8874960a9";

/// `LARP_WINDOW_LIGHTS_WAIT=1` (off): what the distant window lights' culling
/// program writes is waited for before later work of the queue reads it, its
/// indirect draw arguments too (ported from larpcity/larp e06dad52).
fn window_lights_wait() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_WINDOW_LIGHTS_WAIT").as_deref() == Ok("1"))
}

/// `LARP_BLACKWELL_DOF_BARRIER=1` (off): on an RTX 50 card under Windows the
/// depth-of-field temporal resolve's writes are waited for before later shaders
/// read them (ported from ka1qux/clancy-larp dc046a0c).
fn blackwell_dof_barrier() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("LARP_BLACKWELL_DOF_BARRIER").as_deref() == Ok("1");
        let on = asked && dof_barrier_for(crate::dlss::card_generation(), crate::host::on_wine());
        if asked {
            tracing::info!(on, "LARP_BLACKWELL_DOF_BARRIER: a wait after the depth-of-field resolve (RTX 50, Windows)");
        }
        on
    })
}

/// Whether a card of RTX `generation` needs the wait after the resolve.
fn dof_barrier_for(generation: u32, wine: bool) -> bool {
    generation == 50 && !wine
}

impl Wait {
    /// The wait of the layer's own after a dispatch of the compute program
    /// `hash`, if it needs one.
    pub(crate) fn after_compute(hash: &str) -> Option<Self> {
        match hash {
            DOF_RESOLVE => blackwell_dof_barrier().then_some(Self::BlackwellDofAfter),
            WINDOW_CULLING => window_lights_wait().then_some(Self::WindowVisibility),
            _ => None,
        }
    }

    /// The global barrier it is: from the accesses that may have written
    /// what follows reads, to the access that follows.
    /// - After the clamp: its compute writes before; the fetch after.
    /// - Before a copy: earlier accesses, including copies and uploads
    ///   recorded outside this helper; the copy after, named by its sync.
    /// - Between the two copies through a list buffer: the first copy's
    ///   read of a range the second writes.
    /// - After a copy: its reads and writes before; anything after.
    /// - Before the dump's copies: anything before; the copies after.
    ///
    /// A global barrier whose access before is any (COMMON) has any after:
    /// D3D12 refuses another (the list does not close; vkd3d-proton takes
    /// it), so such a wait names what follows by its sync.
    fn global(self) -> Global {
        match self {
            Wait::ClampAfter => Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            },
            Wait::BlackwellDofAfter => Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            },
            Wait::WindowVisibility => Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_ALL],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON],
            },
            Wait::CopyBefore => Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] },
            Wait::CopyBetween => Global { sync: [SYNC_COPY, SYNC_COPY], access: [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST] },
            Wait::CopyAfter => Global { sync: [SYNC_COPY, SYNC_ALL], access: [ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, ACCESS_COMMON] },
            #[cfg(feature = "diagnostics")]
            Wait::Dump => Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] },
        }
    }

    #[cfg(feature = "diagnostics")]
    fn name(self) -> &'static str {
        match self {
            Wait::ClampAfter => "after a clamp",
            Wait::BlackwellDofAfter => "after the depth-of-field resolve (RTX 50)",
            Wait::WindowVisibility => "after the window lights' culling",
            Wait::CopyBefore => "before a copy on the card",
            Wait::CopyBetween => "between the copies through a list buffer",
            Wait::CopyAfter => "after a copy on the card",
            Wait::Dump => "before the dump's copies of the draw above",
        }
    }

    #[cfg(feature = "diagnostics")]
    fn site(self) -> usize {
        match self {
            Wait::ClampAfter => stats::SITE_CLAMP_AFTER,
            Wait::BlackwellDofAfter => stats::SITE_BLACKWELL_DOF_AFTER,
            Wait::WindowVisibility => stats::SITE_WINDOW_VISIBILITY,
            Wait::CopyBefore => stats::SITE_COPY_BEFORE,
            Wait::CopyBetween => stats::SITE_COPY_BETWEEN,
            Wait::CopyAfter => stats::SITE_COPY_AFTER,
            Wait::Dump => stats::SITE_DUMP,
        }
    }
}

/// The global barrier of a wait of the index data step (`crate::meshvs::feed`).
fn feed(at: crate::meshvs::feed::Wait) -> Global {
    use crate::meshvs::feed::Wait as At;
    match at {
        // (what the counters are set by has no sync of its own that is stated for it)
        At::Before | At::Set => Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] },
        // (the title's passes and copies that made what the step reads, the counters' copy, the steps
        // before; the draws before read nothing this one writes)
        At::Turn => Global {
            sync: [SYNC_COMPUTE_SHADING | SYNC_COPY, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST, ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE],
        },
        At::Gathered => Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING | SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS | ACCESS_INDIRECT_ARGUMENT],
        },
        At::Found => Global { sync: [SYNC_COMPUTE_SHADING; 2], access: [ACCESS_UNORDERED_ACCESS; 2] },
        At::Filled => Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_INDEX_INPUT | SYNC_EXECUTE_INDIRECT | SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDEX_BUFFER | ACCESS_INDIRECT_ARGUMENT | ACCESS_COPY_SOURCE],
        },
    }
}

/// Records a wait of the index data step into a list of the layer's own.
pub(crate) fn feed_wait(list7: &ID3D12GraphicsCommandList7, at: crate::meshvs::feed::Wait) {
    record_on(list7, &[feed(at)], &[]);
}

/// Records the wait `wait` of the layer's own into `list`: its global
/// barrier ([`Wait::global`]).
pub(crate) fn wait(list: &HostList, wait: Wait) {
    #[cfg(feature = "diagnostics")]
    {
        let line = || format!("wait (ours, {}): global {}", wait.name(), wait.global().text());
        if wait == Wait::Dump {
            // (Not the dump's draw's number for what follows.)
            crate::capture::keep_last_op(|| list.note_op(line));
        } else {
            list.note_op(line);
        }
        recorded(list, wait.site());
    }
    #[cfg(feature = "diagnostics")]
    crate::passes::by(wait.site());
    record(&list.list7, &[wait.global()], &[]);
}

const SYNC_RENDER_TARGET: u32 = 0x40;
const ACCESS_RENDER_TARGET: u32 = 0x8;

/// What becomes of a texture in the alias pool's heap
/// (`crate::poolheap::pooled`) at a title entry that takes it into use out
/// of the undefined layout ([`taken`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Taken {
    /// Given zeros, by a clear of it as a render target.
    Cleared,
    /// Given zeros, by a copy: one that shaders write and that is no render
    /// target.
    Copied,
    // Left as it is, holding what shares its memory, and counted
    // ([`note_taken`]).
    /// Discarded into a layout only draws, clears, copies or resolves
    /// write it in.
    Written,
    /// With no discard flag.
    Kept,
    /// Of several samples.
    Samples,
    /// A depth texture, a render target of a typeless format (no view of it
    /// clears it, and D3D12 takes only a copy of a whole subresource as a
    /// target's initialisation, not [`copy_zeros`]' parts), or one that
    /// neither draws nor shaders write.
    Other,
}

/// What becomes of a pooled texture of resource flags `made`, `format` and
/// `samples` at a title entry of `layout` (before and after) and `flags`;
/// `None` where the entry does not take it into use.
///
/// The title discards textures straight into a layout its shaders read,
/// or read and write, and then reads texels it has not written (the Series
/// S profile's focus view samples two 1920x1080 targets so every frame; its
/// water reads a target a compute shader wrote part of): the console's
/// discard of a compressed target leaves its metadata saying cleared, and
/// the reads give zero. The host's discard leaves the memory as it is, here
/// other members' last writes: the focus view drew them as green and yellow
/// blocks, the water as fringes. A texture of memory of its own came out
/// right only because nothing else wrote that memory. So such a texture is
/// given zeros on the host instead.
fn taken(
    layout: [u32; 2],
    flags: u32,
    made: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS,
    format: u32,
    samples: u32,
) -> Option<Taken> {
    use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS};
    if layout[0] != LAYOUT_UNDEFINED || layout[1] == LAYOUT_UNDEFINED {
        return None;
    }
    let unordered = matches!(layout[1], LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS)
        || (layout[1] == crate::pixguards::LAYOUT_COMPUTE_UNORDERED_ACCESS && crate::pixguards::get().compute_written);
    let target = made.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
    Some(if flags & 1 == 0 {
        Taken::Kept
    } else if written_layout(layout[1]) && !unordered {
        Taken::Written
    } else if samples > 1 {
        Taken::Samples
    } else if target && !typeless(format) {
        Taken::Cleared
    } else if !target && made.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
        Taken::Copied
    } else {
        Taken::Other
    })
}

/// Counts what became of pooled textures taken into use, and says the
/// counts once, some way into play: what is left as it is then names what a
/// picture still wrong with the pool shared may come from. Once the line is
/// said nothing is counted: a load, and no write to the shared counters.
fn note_taken(taken: Taken) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    /// A few hundred a frame: about half a minute.
    const SAID_AT: u64 = 1 << 17;
    static SEEN: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
    static ALL: AtomicU64 = AtomicU64::new(0);
    if ALL.load(Relaxed) >= SAID_AT {
        return;
    }
    SEEN[taken as usize].fetch_add(1, Relaxed);
    if ALL.fetch_add(1, Relaxed) + 1 == SAID_AT {
        let n = |taken: Taken| SEEN[taken as usize].load(Relaxed);
        tracing::info!(
            "alias pool: of the first {SAID_AT} times the title took a texture that shares memory into use, {} were given \
             zeros by a clear and {} by a copy; left holding what shares their memory: {} discarded to be drawn, cleared or \
             copied into, {} with no discard, {} of several samples, {} depth textures, typeless targets and others (said once)",
            n(Taken::Cleared),
            n(Taken::Copied),
            n(Taken::Written),
            n(Taken::Kept),
            n(Taken::Samples),
            n(Taken::Other),
        );
    }
}

/// A typeless format (`DXGI_FORMAT_*_TYPELESS`), which a render target view
/// cannot be made in.
fn typeless(format: u32) -> bool {
    matches!(format, 1 | 5 | 9 | 15 | 19 | 23 | 27 | 33 | 39 | 44 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 90 | 92 | 94 | 97)
}

/// Whether a pooled texture of host resource `flags` (the title's `0x1`
/// render target, `0x2` depth, `0x4` unordered access), host `format` and
/// `samples` is made with the render target flag added, so that [`taken`]
/// gives it zeros by a clear ([`Taken::Cleared`]) and not by copies from a
/// buffer of zeros ([`Taken::Copied`]): it has unordered access and no
/// render target or depth flag, one sample, a format that is not typeless
/// (a view of it as a render target needs its own format), and `renders`
/// says the host can render to the format.
///
/// A 3-D texture qualifies: [`clear_range`] clears it through a view of all
/// its depth slices, one mip at a time.
fn clearable_with(flags: u32, format: u32, samples: u32, renders: impl Fn(u32) -> bool) -> bool {
    const TARGET: u32 = 1;
    const DEPTH: u32 = 2;
    const UNORDERED: u32 = 4;
    flags & UNORDERED != 0 && flags & (TARGET | DEPTH) == 0 && samples == 1 && !typeless(format) && renders(format)
}

/// [`clearable_with`] for the host in use: false while there is none, and
/// with `LARP_ALIAS_UAV_CLEAR=0` (on by default), which keeps every such
/// texture's description as the title's and gives it its zeros by a copy,
/// as before.
///
/// Most pooled textures the title discards for its shaders have unordered
/// access and no render target flag, so they took the copy route: on an
/// RTX 3060 with the pool shared, larpcity counted 276.5 textures and 167
/// MiB of copies a frame, about 3.6 ms of card time.
pub(crate) fn clearable(flags: u32, format: u32, samples: u32) -> bool {
    uav_clear_on() && clearable_with(flags, format, samples, renders_to)
}

/// `LARP_ALIAS_UAV_CLEAR` (on; `=0` off): [`clearable`]. Read once.
fn uav_clear_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_ALIAS_UAV_CLEAR").map_or(true, |v| v.trim() != "0");
        tracing::info!(
            on,
            "alias pool: shader-written textures made with the render target flag where the format allows, zeroed by a \
             clear (LARP_ALIAS_UAV_CLEAR=0: by a copy, as before)"
        );
        on
    })
}

/// Whether the host can render to `format` (`D3D12_FORMAT_SUPPORT1_RENDER_TARGET`),
/// asked once a format. False while there is no host device (not
/// remembered), and for a format number the table does not hold.
fn renders_to(format: u32) -> bool {
    use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_FEATURE_DATA_FORMAT_SUPPORT, D3D12_FEATURE_FORMAT_SUPPORT, D3D12_FORMAT_SUPPORT1_RENDER_TARGET,
    };
    const YES: u8 = 1;
    const NO: u8 = 2;
    // Indexed by format number (DXGI's are all under 256); 0: not asked yet.
    static ANSWERS: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];
    let Some(answer) = ANSWERS.get(format as usize) else { return false };
    match answer.load(Relaxed) {
        YES => return true,
        NO => return false,
        _ => {}
    }
    let Some(host) = crate::host::host() else { return false };
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(format as i32),
        ..Default::default()
    };
    // SAFETY: a plain query into our own structure.
    let asked = unsafe {
        host.device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut support).cast(), size_of_val(&support) as u32)
    };
    let renders = asked.is_ok() && support.Support1.0 & D3D12_FORMAT_SUPPORT1_RENDER_TARGET.0 != 0;
    answer.store(if renders { YES } else { NO }, Relaxed);
    renders
}

/// The batches [`zero_textures`] records: the call's entries with each
/// picked entry (one per resource and subresource range) sent to
/// RENDER_TARGET in place, the clears' entries, and the transitions back.
///
/// A picked entry's own later entries in the same call naming the same
/// resource and range are dropped from the first batch: the resource is
/// in RENDER_TARGET then, not in the layout the picked entry named, so
/// recording them there would transition it out of RENDER_TARGET before
/// the clear (and from a layout it is not in). They collapse into the
/// picked entry: cleared once in RENDER_TARGET, then restored straight
/// to the last such entry's layout — the layout the title's chain ends
/// in.
///
/// An entry of the same resource, earlier or later, whose range overlaps
/// the picked entry's without being equal to it leaves the batch as the
/// title stated, with no clear ([`ranges_overlap`]): recording it against
/// the resource the clear has put in RENDER_TARGET would name a state it
/// is no longer in, and its own after layout could move the overlapping
/// part out of RENDER_TARGET before the clear. The check is symmetric, so
/// when both overlapping entries are picked neither is injected and the
/// whole conflicting set stands as the title stated it.
fn zeroed_batch(textures: &[Texture], zeroed: &[usize], scratch: &mut BatchScratch) {
    scratch.split(textures.len(), zeroed.len());
    for &i in zeroed {
        let t = textures[i];
        if scratch.cleared.iter().any(|&c| textures[c].resource == t.resource && textures[c].sub == t.sub) {
            continue;
        }
        // Where the chain ends is where the restore lands.
        let Some(last) = chain_end(textures, i) else { continue };
        scratch.cleared.push(i);
        let fin = textures[last];
        // (`LARP_ZERO_SYNC`: ported from larp-more-better crates/larp-gpu/src/barriers.rs (v0.5.2).)
        let (after_sync, after_access) = crate::pixguards::post_zero_after(fin.sync[1], fin.access[1]);
        scratch.then.push(Texture {
            sync: [SYNC_RENDER_TARGET, after_sync],
            access: [ACCESS_RENDER_TARGET, after_access],
            layout: [LAYOUT_RENDER_TARGET, fin.layout[1]],
            resource: t.resource,
            sub: t.sub,
            flags: 0,
        });
        for j in i + 1..=last {
            if textures[j].resource == t.resource && textures[j].sub == t.sub {
                scratch.dropped[j] = true;
            }
        }
    }
    for (idx, t) in textures.iter().enumerate() {
        if scratch.dropped[idx] {
            continue;
        }
        let mut e = *t;
        if scratch.cleared.contains(&idx) {
            e.layout[1] = LAYOUT_RENDER_TARGET;
            e.access[1] = ACCESS_RENDER_TARGET;
            e.sync[1] = SYNC_RENDER_TARGET;
        }
        scratch.first.push(e);
    }
}

/// [`zeroed_batch`]'s working storage, kept per thread across calls
/// ([`BatchScratch`]): each call clears what the last left and reuses the
/// capacity, so no call allocates.
struct BatchScratch {
    cleared: Vec<usize>,
    dropped: Vec<bool>,
    then: Vec<Texture>,
    first: Vec<Texture>,
}

impl BatchScratch {
    fn new() -> Self {
        BatchScratch { cleared: Vec::new(), dropped: Vec::new(), then: Vec::new(), first: Vec::new() }
    }

    /// Clears the buffers and sizes them for this call: `dropped` one flag
    /// per entry, `then` room for the `zeroed` picks, `cleared` and `first`
    /// empty. [`zeroed_batch`] fills them through `scratch`.
    fn split(&mut self, textures: usize, zeroed: usize) {
        self.cleared.clear();
        self.dropped.clear();
        self.dropped.resize(textures, false);
        self.then.clear();
        self.then.reserve(zeroed);
        self.first.clear();
        self.first.reserve(textures);
    }
}

/// The last of the call's entries of picked entry `i`'s resource and range:
/// its layout is the one the title's chain ends in, so the one zeros given
/// at `i` must leave the texture in. `None` where the texture is given none
/// and the entries stand as the title stated them: another entry's range
/// overlaps the picked one without being equal to it ([`zeroed_batch`]), or
/// the chain ends in the undefined layout. There the call has let the
/// texture go, and may have taken another that shares its memory into use:
/// zeros written behind the call would land in that one.
fn chain_end(textures: &[Texture], i: usize) -> Option<usize> {
    let t = textures[i];
    let of = |e: &Texture| e.resource == t.resource;
    if textures.iter().any(|e| of(e) && e.sub != t.sub && ranges_overlap(t.sub, e.sub)) {
        return None;
    }
    // No zeros across a split barrier (`LARP_ZERO_SPLIT`: ported from
    // larp-more-better crates/larp-gpu/src/barriers.rs (v0.5.2), GPL-3.0-or-later).
    if textures.iter().any(|e| of(e) && e.sub == t.sub && crate::pixguards::split_entry(e.sync)) {
        return None;
    }
    let last = textures.iter().rposition(|e| of(e) && e.sub == t.sub)?;
    (textures[last].layout[1] != LAYOUT_UNDEFINED).then_some(last)
}

/// The barriers around the copies of zeros into the entries `copied`,
/// recorded behind the title's own batch: out of the layout that batch
/// leaves each texture in ([`chain_end`]) to where a copy writes it, and
/// back, one pair per resource and range. The title's entry stands as it
/// is, so its discard has made the texture's metadata valid before copies
/// that each write a part of it ([`zero_boxes`]). The first waits for
/// everything: what used the memory last may be any member of the pool.
fn copied_batch(textures: &[Texture], copied: &[usize]) -> (Vec<Texture>, Vec<Texture>) {
    let (mut there, mut back) = (Vec::<Texture>::new(), Vec::new());
    for &i in copied {
        let Some(last) = chain_end(textures, i) else { continue };
        let t = textures[last];
        if there.iter().any(|e| e.resource == t.resource && e.sub == t.sub) {
            continue;
        }
        there.push(Texture {
            sync: [SYNC_ALL, SYNC_COPY],
            access: [t.access[1], ACCESS_COPY_DEST],
            layout: [t.layout[1], LAYOUT_COPY_DEST],
            flags: 0,
            ..t
        });
        let (after_sync, after_access) = crate::pixguards::post_zero_after(t.sync[1], t.access[1]);
        back.push(Texture {
            sync: [SYNC_COPY, after_sync],
            access: [ACCESS_COPY_DEST, after_access],
            layout: [LAYOUT_COPY_DEST, t.layout[1]],
            flags: 0,
            ..t
        });
    }
    (there, back)
}

/// A picked entry that waits for nothing (the title waits for the memory's
/// last use elsewhere, or not at all) waits for everything ahead of it:
/// the zeros are a write the title does not know of, and must not run
/// before the member that had the memory is done with it.
fn wait_for_the_memory(entry: &mut Texture) {
    if entry.sync[0] == SYNC_NONE {
        entry.sync[0] = SYNC_ALL;
    }
}

/// Whether two entries' subresource ranges of one resource can name a
/// subresource in common: the whole range meets every range; the single
/// form names one index and ignores the rest of its array
/// ([`subresource_in_range`]), so two singles meet when their indices are
/// equal; a single index cannot be placed against a range of mips and
/// slices without the texture's mip count, so it is always taken to meet
/// it; two ranges meet where their mip spans and slice spans cross.
/// Planes are not told apart (a clear takes plane 0 of each mip and slice
/// it names), so ranges differing only in planes are taken to meet.
fn ranges_overlap(a: [u32; 6], b: [u32; 6]) -> bool {
    if a == b {
        return true;
    }
    if a[0] == ALL_SUBRESOURCES || b[0] == ALL_SUBRESOURCES {
        return true;
    }
    let a_single = a[1] == 0;
    let b_single = b[1] == 0;
    if a_single && b_single {
        return a[0] == b[0];
    }
    if a_single || b_single {
        return true;
    }
    a[0] < b[0].saturating_add(b[1])
        && b[0] < a[0].saturating_add(a[1])
        && a[2] < b[2].saturating_add(b[3].max(1))
        && b[2] < a[2].saturating_add(a[3].max(1))
}

/// Records the call's barriers with the entries to clear ([`taken`]) sent to
/// RENDER_TARGET, clears what those name to zero, and takes them on to the
/// layout the title named (see [`zeroed_batch`] for a resource the call
/// names again after a picked entry); and behind them copies zeros into the
/// textures that cannot be cleared so ([`copied_batch`]). The clears' view slots are reserved
/// before any barrier is recorded: when they cannot be, the title's own
/// batch is recorded with nothing cleared and nothing restored, never a
/// transition through RENDER_TARGET as though the clear had happened
/// ([`zero_plan`]).
fn zero_textures(list: &HostList, read: &mut Read) {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    // One-time notices. Each flag is read before it is taken, so once set the
    // steady path only reads the flag — no shared cache-line write per call —
    // and the first event takes it, so each line is said exactly once.
    static SAID: AtomicBool = AtomicBool::new(false);
    static SKIPPED: AtomicBool = AtomicBool::new(false);
    for &i in read.zeroed.iter().chain(&read.copied) {
        wait_for_the_memory(&mut read.textures[i]);
    }
    // The most one clear of the picked entries takes, from each one's
    // texture: one reservation of this thread's view heap covers every
    // clear of the call ([`reserve_views`], [`clear_range`]).
    let needed = cleared_slots(&read.textures, &read.zeroed);
    // The batches live in this thread's scratch across calls: no call
    // allocates for its clears, the largest a call has needed is kept
    // ([`BatchScratch`]). A call that copies zeros makes those two batches
    // anew ([`copied_batch`]).
    SCRATCH.with(|scratch| {
        let mut scratch = scratch.borrow_mut();
        let scratch = scratch.get_or_insert_with(BatchScratch::new);
        let planned = zero_plan(&read.textures, &read.zeroed, needed, reserve_views, scratch);
        // Said once, and the flag is only read on the steady path: once it
        // is set, no write touches the shared cache line per call.
        if planned.is_none() && !SKIPPED.load(Relaxed) {
            SKIPPED.store(true, Relaxed);
            tracing::warn!("alias pool: render target clears skipped, the view heap could not be grown (said once)");
        }
        // A failed plan leaves the title's own batch standing (nothing
        // cleared, nothing restored): `read.textures` is recorded as it is,
        // no clone. A planned one records the scratch's rewritten entries.
        let first: &[Texture] = if planned.is_some() { &scratch.first } else { &read.textures };
        record(&list.list7, &read.kept, first);
        for &i in &scratch.cleared {
            let t = &read.textures[i];
            // SAFETY: the texture is borrowed from `read.copies`, live for the call.
            let Some(texture) = (unsafe { ID3D12Resource::from_raw_borrowed(&t.resource) }) else { continue };
            clear_range(&list.list7, texture, t.sub);
        }
        // (Behind the title's batch and the clears, whose textures are others.)
        if !read.copied.is_empty()
            && let Some(zeros) = zero_texels()
        {
            let (there, back) = copied_batch(&read.textures, &read.copied);
            if !there.is_empty() {
                record(&list.list7, &[], &there);
                for t in &there {
                    // SAFETY: as above.
                    let Some(texture) = (unsafe { ID3D12Resource::from_raw_borrowed(&t.resource) }) else { continue };
                    copy_zeros(&list.list7, texture, t.sub, zeros);
                }
                scratch.then.extend(back);
            }
        }
        if !scratch.then.is_empty() {
            record(&list.list7, &[], &scratch.then);
        }
        // Said once, and only when a clear was really recorded: a plan
        // with nothing picked (every candidate rejected) clears nothing.
        // The flag is only read on the steady path: once set, no write
        // touches the shared cache line per call.
        if !scratch.cleared.is_empty() && !SAID.load(Relaxed) {
            SAID.store(true, Relaxed);
            tracing::info!(
                "alias pool: a render target the title takes into use for its shaders with discard is cleared to zero, as the \
                 console's discard leaves it (said once)"
            );
        }
    });
}

// This thread's scratch for [`zeroed_batch`], kept across calls and grown
// to the largest a call has needed: the batches are cleared and reused, so
// a call on the recording thread's barrier path allocates nothing.
thread_local! {
    static SCRATCH: std::cell::RefCell<Option<BatchScratch>> = const { std::cell::RefCell::new(None) };
}

/// The bytes of [`zero_texels`].
const ZERO_TEXELS: u64 = 8 << 20;

/// [`ZERO_TEXELS`] bytes of zeros in the card's memory, the source of
/// [`copy_zeros`]: a committed buffer as the system made it, which nothing
/// writes. Made at the first call, for the run.
fn zero_texels() -> Option<&'static ID3D12Resource> {
    static ZEROS: std::sync::OnceLock<Option<ID3D12Resource>> = std::sync::OnceLock::new();
    ZEROS
        .get_or_init(|| {
            let zeros = crate::host::host()?.uav_buffer(crate::hostmem::Pool::Copies, ZERO_TEXELS)?;
            crate::host::name(&zeros, || "zeros for the alias pool's textures".to_owned());
            Some(zeros)
        })
        .as_ref()
}

/// The boxes `[y, z, height, depth]` in which a subresource of `height`
/// rows of `pitch` bytes and `depth` slices is filled from a buffer of
/// [`ZERO_TEXELS`] bytes: whole slices, as many as it holds, or rows of one
/// slice. (A 3840x2160 texture of 8 bytes a texel is 63 MB: a buffer as
/// large would take memory from the card the pool is shared to save.)
fn zero_boxes(height: u32, depth: u32, pitch: u32) -> impl Iterator<Item = [u32; 4]> {
    let slice = u64::from(height) * u64::from(pitch);
    let (rows, slices) = if slice <= ZERO_TEXELS {
        (height, ZERO_TEXELS / slice.max(1))
    } else {
        ((ZERO_TEXELS / u64::from(pitch)) as u32, 1)
    };
    (0..depth)
        .step_by(slices as usize)
        .flat_map(move |z| (0..height).step_by(rows as usize).map(move |y| [y, z, rows.min(height - y), depth.min(z + slices as u32) - z]))
}

/// Copies zeros from `zeros` ([`zero_texels`]) into subresource range `sub`
/// (a [`Texture::sub`]) of colour texture `texture`, in COPY_DEST.
fn copy_zeros(list: &ID3D12GraphicsCommandList7, texture: &ID3D12Resource, sub: [u32; 6], zeros: &ID3D12Resource) {
    use windows::Win32::Graphics::Direct3D12::*;
    let Some(host) = crate::host::host() else { return };
    // SAFETY: a plain query on a live resource.
    let desc = unsafe { texture.GetDesc() };
    let mips = u32::from(desc.MipLevels).max(1);
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(desc.DepthOrArraySize).max(1) };
    let (mip_range, slice_range) = clear_ranges(mips, slices, sub);
    for index in slice_range.flat_map(|slice| mip_range.clone().map(move |mip| mip + slice * mips)) {
        let mut whole = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        // SAFETY: a plain query of the device for one subresource.
        unsafe { host.device.GetCopyableFootprints(&desc, index, 1, 0, Some(&mut whole), None, None, None) };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: index },
        };
        for [y, z, height, depth] in zero_boxes(whole.Footprint.Height, whole.Footprint.Depth, whole.Footprint.RowPitch) {
            let from = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: as above.
                pResource: unsafe { std::mem::transmute_copy(zeros) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Height: height, Depth: depth, ..whole.Footprint },
                    },
                },
            };
            // SAFETY: an open list, a live texture the list holds
            // (`HostList::stated`) and a buffer that is never let go.
            unsafe { list.CopyTextureRegion(&to, 0, y, z, &from, None) };
        }
    }
}

/// The batches [`zero_textures`] records: [`zeroed_batch`] of the call's
/// entries when the clears' `needed` view slots can be reserved, or `None`
/// when they cannot — then the title's own batch is recorded with nothing
/// cleared and nothing restored, never a transition through RENDER_TARGET
/// as though the clear had happened. Nothing to reserve (`needed` zero):
/// the injection stands without a reservation. The batches live in
/// `scratch`, reused across calls.
fn zero_plan(
    textures: &[Texture],
    zeroed: &[usize],
    needed: usize,
    reserve: impl FnOnce(usize) -> Result<(), ()>,
    scratch: &mut BatchScratch,
) -> Option<()> {
    if needed > 0 && reserve(needed).is_err() {
        // The caller records the title's own batch; the scratch's buffers
        // must not carry the last call's clears or restores into it.
        scratch.cleared.clear();
        scratch.then.clear();
        scratch.first.clear();
        return None;
    }
    zeroed_batch(textures, zeroed, scratch);
    Some(())
}

/// The render target view slots the most one of the clears of `zeroed`
/// takes: each picked entry's range cut to its texture's mips and slices,
/// as [`clear_range`] clears it. Entries the batch leaves (deduped, or
/// left as the title stated) are counted as well: the reservation is the
/// most a clear of the call could take.
fn cleared_slots(textures: &[Texture], zeroed: &[usize]) -> usize {
    use windows::Win32::Graphics::Direct3D12::*;
    let mut needed = 0usize;
    for &i in zeroed {
        // SAFETY: the texture is borrowed from `read.copies`, live for the call.
        let Some(texture) = (unsafe { ID3D12Resource::from_raw_borrowed(&textures[i].resource) }) else { continue };
        // SAFETY: a plain query on a live resource.
        let desc = unsafe { texture.GetDesc() };
        let mips = u32::from(desc.MipLevels).max(1);
        let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
            1
        } else {
            u32::from(desc.DepthOrArraySize).max(1)
        };
        let (mip_range, slice_range) = clear_ranges(mips, slices, textures[i].sub);
        needed = needed.max(mip_range.len() * slice_range.len());
    }
    needed
}

/// Grows this thread's render target view heap to `capacity` slots, as the
/// clears of a call take them ([`RTV_VIEWS`], [`clear_range`]). Fails when
/// the host has no device or the heap cannot be made.
fn reserve_views(capacity: usize) -> Result<(), ()> {
    use windows::Win32::Graphics::Direct3D12::*;
    let Some(host) = crate::host::host() else { return Err(()) };
    RTV_VIEWS.with(|views| {
        let mut views = views.borrow_mut();
        if views.as_ref().is_none_or(|(_, held)| *held < capacity as u32) {
            // SAFETY: a plain creation on our device.
            let made = unsafe {
                host.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: capacity.max(16) as u32,
                    ..Default::default()
                })
            };
            let Ok(made) = made else { return Err(()) };
            *views = Some((made, capacity.max(16) as u32));
        }
        Ok(())
    })
}

// This thread's render target view heap for the clears of a call
// ([`clear_range`]), grown to the most a call has needed
// ([`reserve_views`]). (A clear's view is read when the clear is
// recorded, as for every non-shader-visible view, so the slots are free
// again once the call returns.)
thread_local! {
    static RTV_VIEWS: std::cell::RefCell<Option<(ID3D12DescriptorHeap, u32)>> = const { std::cell::RefCell::new(None) };
}

/// The kind of render target view a clear's view of a texture takes:
/// every texture dimension the allocator places a render target in (its
/// `d3d12ma` resource classes) has one, so no pooled target's clear is
/// silently skipped. `array`: more than one array slice.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RtvKind {
    Texture1D,
    Texture1DArray,
    Texture2D,
    Texture2DArray,
    Texture3D,
}

/// The [`RtvKind`] of a texture of `dimension`, which has more than one
/// array slice: none for a buffer, which is no render target.
fn rtv_kind(dimension: D3D12_RESOURCE_DIMENSION, array: bool) -> Option<RtvKind> {
    use windows::Win32::Graphics::Direct3D12::*;
    match dimension {
        D3D12_RESOURCE_DIMENSION_TEXTURE1D => Some(if array { RtvKind::Texture1DArray } else { RtvKind::Texture1D }),
        D3D12_RESOURCE_DIMENSION_TEXTURE2D => Some(if array { RtvKind::Texture2DArray } else { RtvKind::Texture2D }),
        D3D12_RESOURCE_DIMENSION_TEXTURE3D => Some(RtvKind::Texture3D),
        _ => None,
    }
}

/// Clears subresource range `sub` (a [`Texture::sub`]) of render target
/// `texture`, in RENDER_TARGET, to zero.
fn clear_range(list: &ID3D12GraphicsCommandList7, texture: &ID3D12Resource, sub: [u32; 6]) {
    use windows::Win32::Graphics::Direct3D12::*;
    // SAFETY: a plain query on a live resource.
    let desc = unsafe { texture.GetDesc() };
    let mips = u32::from(desc.MipLevels).max(1);
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(desc.DepthOrArraySize).max(1) };
    let (mip_range, slice_range) = clear_ranges(mips, slices, sub);
    let count = mip_range.len() as u32 * slice_range.len() as u32;
    if count == 0 {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    RTV_VIEWS.with(|views| {
        let held = views.borrow();
        let Some((heap, _)) = held.as_ref() else { return };
        // SAFETY: plain queries of a live heap and device.
        let (start, step) = unsafe {
            (heap.GetCPUDescriptorHandleForHeapStart(), host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV))
        };
        let mut slot = 0usize;
        for mip in mip_range {
            for slice in slice_range.clone() {
                let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + slot * step as usize };
                slot += 1;
                let mut view = D3D12_RENDER_TARGET_VIEW_DESC { Format: desc.Format, ..Default::default() };
                match rtv_kind(desc.Dimension, desc.DepthOrArraySize > 1) {
                    Some(RtvKind::Texture3D) => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE3D;
                        view.Anonymous.Texture3D = D3D12_TEX3D_RTV { MipSlice: mip, FirstWSlice: 0, WSize: u32::MAX };
                    }
                    Some(RtvKind::Texture2DArray) => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2DARRAY;
                        view.Anonymous.Texture2DArray =
                            D3D12_TEX2D_ARRAY_RTV { MipSlice: mip, FirstArraySlice: slice, ArraySize: 1, PlaneSlice: 0 };
                    }
                    Some(RtvKind::Texture2D) => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2D;
                        view.Anonymous.Texture2D = D3D12_TEX2D_RTV { MipSlice: mip, PlaneSlice: 0 };
                    }
                    Some(RtvKind::Texture1DArray) => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE1DARRAY;
                        view.Anonymous.Texture1DArray = D3D12_TEX1D_ARRAY_RTV { MipSlice: mip, FirstArraySlice: slice, ArraySize: 1 };
                    }
                    Some(RtvKind::Texture1D) => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE1D;
                        view.Anonymous.Texture1D = D3D12_TEX1D_RTV { MipSlice: mip };
                    }
                    None => return,
                }
                // SAFETY: a slot of our heap no other clear of this call
                // uses, a live resource and a view of a subresource it has.
                unsafe {
                    host.device.CreateRenderTargetView(texture, Some(&view), handle);
                    list.ClearRenderTargetView(handle, &[0.0; 4], None);
                }
            }
        }
    });
}

/// The mips and slices [`clear_range`] clears for a barrier's subresource
/// range `sub` of a texture of `mips` levels and `slices` slices: all, one
/// subresource by index (`sub[1] == 0`), or a range of each, cut to the
/// texture's.
fn clear_ranges(mips: u32, slices: u32, sub: [u32; 6]) -> (std::ops::Range<u32>, std::ops::Range<u32>) {
    if sub[0] == ALL_SUBRESOURCES {
        (0..mips, 0..slices)
    } else if sub[1] == 0 {
        let (mip, slice) = (sub[0] % mips, (sub[0] / mips) % slices);
        (mip..mip + 1, slice..slice + 1)
    } else {
        // (A count may be `u32::MAX`, all that remain: as `twin_copy_indices`.)
        (sub[0]..sub[0].saturating_add(sub[1]).min(mips), sub[2]..sub[2].saturating_add(sub[3].max(1)).min(slices))
    }
}

/// One `Barrier` call of the global barriers `globals` and the texture
/// barriers `textures` (not both empty), a group of each kind there is.
fn record(list7: &ID3D12GraphicsCommandList7, globals: &[Global], textures: &[Texture]) {
    // SAFETY: a plain query of our list.
    if crate::queues::real_compute()
        && unsafe { list7.GetType() } == windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_LIST_TYPE_COMPUTE
    {
        let globals: Vec<Global> = globals
            .iter()
            .map(|g| Global { sync: g.sync.map(compute_sync), access: g.access.map(compute_access) })
            .collect();
        let textures: Vec<Texture> = textures
            .iter()
            .filter(|t| {
                let legal = t.layout.iter().all(|&l| compute_layout(l));
                if !legal {
                    crate::queues::compute_refused("a texture barrier from or to a layout of the graphics stages");
                }
                legal
            })
            .map(|t| Texture { sync: t.sync.map(compute_sync), access: t.access.map(compute_access), ..*t })
            .collect();
        if globals.is_empty() && textures.is_empty() {
            return;
        }
        return record_on(list7, &globals, &textures);
    }
    record_on(list7, globals, textures);
}

/// The title's compute program that sums the auto-exposure histograms, with atomics into two
/// 1024-byte buffers of 256 bins each.
const EXPOSURE_SUMS: &str = "214cae4f6e1ef745";

/// The wait ahead of [`EXPOSURE_SUMS`]: what compute shaders wrote is there before compute shaders
/// read or write it.
const EXPOSURE_WAIT: Global = Global {
    sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
    access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
};

/// Whether a dispatch of the compute program `hash` waits for the compute work before it: the
/// histograms' sums, unless `LARP_EXPOSURE_WAIT` is `0` (`asked`).
fn exposure_waits(asked: Option<&str>, hash: &str) -> bool {
    asked.map(str::trim) != Some("0") && hash.eq_ignore_ascii_case(EXPOSURE_SUMS)
}

/// Ahead of a dispatch of the compute program `hash` on `list` (`LARP_EXPOSURE_WAIT`, on; `=0` off).
///
/// The title clears its two exposure histograms in one dispatch and adds into them in the next, with
/// no barrier between them, so a card may run the two side by side: sums land in bins still being
/// cleared, and the exposure taken from them runs away (a white picture). Found by emil-011 on an
/// Intel Arc B580 (VODKA #1156: 429 of 969 frames white before, none of 768 after; funk-larp
/// deb34860f); on every card in 2archiver/Shiraz 2.2, from which this comes (GPL-3.0). Not seen here
/// on an NVIDIA card.
pub(crate) fn exposure_wait(list: &HostList, hash: &str) {
    static ASKED: std::sync::LazyLock<Option<String>> = std::sync::LazyLock::new(|| std::env::var("LARP_EXPOSURE_WAIT").ok());
    if !exposure_waits(ASKED.as_deref(), hash) {
        return;
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| tracing::info!("exposure: the histograms' sums wait for their clear (LARP_EXPOSURE_WAIT=0: no wait)"));
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("wait (ours, before the exposure histograms' sums): global {}", EXPOSURE_WAIT.text()));
    record(&list.list7, &[EXPOSURE_WAIT], &[]);
}

#[cfg(test)]
mod exposure_tests {
    use super::*;

    #[test]
    fn only_the_histograms_sums_wait() {
        assert!(exposure_waits(None, EXPOSURE_SUMS));
        assert!(exposure_waits(Some("1"), "214CAE4F6E1EF745"));
        assert!(!exposure_waits(Some(" 0 "), EXPOSURE_SUMS));
        assert!(!exposure_waits(None, "d511f57ab09c0a90"));
        assert!(!exposure_waits(None, ""));
    }
}

/// D3D12_BARRIER_SYNC bits of the graphics stages: draw, index input,
/// vertex and pixel shading, depth, render target, resolve.
const SYNC_GRAPHICS: u32 = 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x400;
/// D3D12_BARRIER_ACCESS bits of the graphics stages: vertex and index
/// buffers, render target, depth, stream output, resolve, shading rate.
const ACCESS_GRAPHICS: u32 = 0x1 | 0x4 | 0x8 | 0x20 | 0x40 | 0x100 | 0x1000 | 0x2000 | 0x10000;

/// A sync scope as a compute list may state it: the graphics stages'
/// bits (no such work runs on the compute queue) become all shading where
/// nothing else is left.
fn compute_sync(sync: u32) -> u32 {
    if sync & SYNC_GRAPHICS == 0 {
        return sync;
    }
    let left = sync & !SYNC_GRAPHICS;
    if left == SYNC_NONE { SYNC_ALL_SHADING } else { left }
}

/// An access as a compute list may state it: the graphics stages' bits
/// left out (none left: the common access, any the layout holds).
fn compute_access(access: u32) -> u32 {
    if access & ACCESS_NO_ACCESS != 0 || access & ACCESS_GRAPHICS == 0 {
        return access;
    }
    access & !ACCESS_GRAPHICS
}

/// Whether a compute queue's list may take a texture from or to `layout`:
/// the common layouts both queues hold, the compute queue's own, or
/// undefined.
pub(crate) fn compute_layout(layout: u32) -> bool {
    matches!(layout, LAYOUT_UNDEFINED | 0 | 1 | 3 | 6 | 7 | 8 | 24..=29)
}

fn record_on(list7: &ID3D12GraphicsCommandList7, globals: &[Global], textures: &[Texture]) {
    crate::bindsame::runs::mark(crate::bindsame::runs::BARRIER);
    let mut groups = [D3D12_BARRIER_GROUP::default(), D3D12_BARRIER_GROUP::default()];
    let mut count = 0;
    if !globals.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: globals.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: globals.as_ptr().cast() },
        };
        count += 1;
    }
    if !textures.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: textures.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr().cast() },
        };
        count += 1;
    }
    // SAFETY: an open list; `Global` has `D3D12_GLOBAL_BARRIER`'s layout
    // and `Texture` `D3D12_TEXTURE_BARRIER`'s, the barriers outlive the
    // call, and the textures they borrow are held by the caller.
    unsafe { list7.Barrier(&groups[..count]) };
}

/// `LARP_GPU_SAME_BARRIERS_ONCE` (read once; off when unset or anything
/// but the two values): what is done with the global barriers of one title
/// call that equal, in all four values, one before them in the call. The
/// title states an entry of each buffer and the host is given each as a
/// global barrier, which names no buffer: the entries of several buffers
/// with one sync and access pair are one barrier several times in one call,
/// and the call orders the same work with it stated once.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Same {
    /// Unset: every entry is passed, and nothing is looked at or counted.
    Passed,
    /// `count`: every entry is passed; the equal ones are counted
    /// ([`repeated`]).
    Counted,
    /// `1`: each distinct barrier of a call is passed once, where the call
    /// has it first ([`once`]); those left out are counted.
    Once,
}

impl Same {
    fn of(value: Option<&str>) -> Same {
        match value {
            Some("1") => Same::Once,
            Some("count") => Same::Counted,
            _ => Same::Passed,
        }
    }

    /// What it asks of `globals`, the global barriers of one call as the
    /// host is to be given them: how many equal one before them, and how
    /// many of those were taken out (all of them or none).
    fn apply(self, globals: &mut Vec<Global>) -> (u32, u32) {
        match self {
            Same::Passed => (0, 0),
            Same::Counted => (repeated(globals), 0),
            Same::Once => {
                let out = once(globals);
                (out, out)
            }
        }
    }
}

fn same() -> Same {
    static MODE: std::sync::OnceLock<Same> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = Same::of(std::env::var("LARP_GPU_SAME_BARRIERS_ONCE").ok().as_deref());
        match mode {
            Same::Passed => {}
            Same::Counted => tracing::info!(
                "title barriers: the global barriers of a call equal to an earlier one of it are counted and passed \
                 all the same (LARP_GPU_SAME_BARRIERS_ONCE=count)"
            ),
            Same::Once => tracing::info!(
                "title barriers: each distinct global barrier of a call is passed once \
                 (LARP_GPU_SAME_BARRIERS_ONCE=1)"
            ),
        }
        mode
    })
}

/// The distinct barriers of a call so far, the first [`Seen::MOST`] of
/// them: an entry equal to none of those is kept, so a call of more
/// distinct barriers keeps some equal ones, never one too few, and a call
/// takes work by its length.
struct Seen {
    values: [Global; Seen::MOST],
    count: usize,
}

impl Seen {
    const MOST: usize = 32;

    fn new() -> Seen {
        Seen { values: [FULL; Seen::MOST], count: 0 }
    }

    /// Whether `g` equals an entry before it that [`Seen`] holds; if not,
    /// it is held from here while there is room.
    fn repeats(&mut self, g: &Global) -> bool {
        if self.values[..self.count].contains(g) {
            return true;
        }
        if self.count < Seen::MOST {
            self.values[self.count] = *g;
            self.count += 1;
        }
        false
    }
}

/// How many of `globals` equal one before them ([`Seen`]).
fn repeated(globals: &[Global]) -> u32 {
    let mut seen = Seen::new();
    globals.iter().filter(|g| seen.repeats(g)).count() as u32
}

/// Takes the entries [`repeated`] counts out of `globals`, the others
/// staying in their order; how many.
fn once(globals: &mut Vec<Global>) -> u32 {
    let mut seen = Seen::new();
    let before = globals.len();
    globals.retain(|g| !seen.repeats(g));
    (before - globals.len()) as u32
}

/// Under [`Same`], since the last [`same_line`]: title calls with a global
/// barrier, their global barriers, those equal to one before them in their
/// call.
static SAME: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// [`Same::apply`] on the global barriers `globals` of a title call, read
/// and widened, counted in [`SAME`]: how many entries were taken out. With
/// the switch unset, nothing but the read of the mode.
fn same_barriers(globals: &mut Vec<Global>) -> u32 {
    use std::sync::atomic::Ordering::Relaxed;
    let mode = same();
    if mode == Same::Passed || globals.is_empty() {
        return 0;
    }
    let all = globals.len() as u64;
    let (equal, out) = mode.apply(globals);
    SAME[0].fetch_add(1, Relaxed);
    SAME[1].fetch_add(all, Relaxed);
    SAME[2].fetch_add(u64::from(equal), Relaxed);
    out
}

/// For the frame line, under `LARP_GPU_SAME_BARRIERS_ONCE` (nothing with it
/// unset): per frame, the title's calls with a global barrier, their global
/// barriers, and those equal to one before them in their call, with what
/// was done with them.
pub(crate) fn same_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let mode = same();
    if mode == Same::Passed {
        return;
    }
    let [calls, globals, equal] = [0, 1, 2].map(|i| SAME[i].swap(0, Relaxed) as f64 / frames);
    tracing::info!(
        "title barriers per frame (LARP_GPU_SAME_BARRIERS_ONCE={}): {calls:.1} calls with a global barrier, \
         {globals:.1} global barriers in them, {equal:.1} equal to an earlier one of their call, {}",
        if mode == Same::Once { "1" } else { "count" },
        if mode == Same::Once { "left out" } else { "passed all the same" },
    );
}

/// The title memory a barrier call `(count, groups)` makes readable for shaders or as arguments of
/// indirect work, of what shaders or copies wrote before, given to `made` range by range; `None`:
/// any (a global barrier, or a call or an entry that cannot be read).
fn made_readable(count: u32, groups: *const u8, mut made: impl FnMut(Option<(u64, u64)>)) {
    let makes = |sync: [u32; 2], access: [u32; 2]| {
        sync[0] != SYNC_NONE
            && sync[1] != SYNC_NONE
            && (access[0] == ACCESS_COMMON || access[0] & (ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST) != 0)
            && (access[1] == ACCESS_COMMON || access[1] & (ACCESS_SHADER_RESOURCE | ACCESS_INDIRECT_ARGUMENT) != 0)
    };
    if groups.is_null() || count > MOST_GROUPS {
        return made(None);
    }
    // SAFETY: the title passes `count` groups.
    for g in unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) } {
        match g.kind {
            GROUP_TEXTURE => {}
            GROUP_BUFFER if !g.records.is_null() && g.count <= MOST_RECORDS => {
                // SAFETY: the group holds `count` records.
                for r in unsafe { std::slice::from_raw_parts(g.records.cast::<BufferRecord>(), g.count as usize) } {
                    if makes(r.sync, r.access) {
                        made(crate::resource::buffer_bytes(r.resource as crate::object::This).map(|(at, len)| {
                            let from = at as u64 + r.offset.min(len);
                            (from, from + r.size.min(len - r.offset.min(len)))
                        }));
                    }
                }
            }
            _ => made(None),
        }
    }
}

/// A title call `(count, groups)` on `list`: read, and recorded as one
/// `Barrier` call of its buffer entries as global barriers (those
/// ordering execute-indirect widened for the clamp's read,
/// [`Read::widen`]) and its texture entries as texture barriers (nothing
/// when no entry is left), with the copies of depth textures' twins ahead
/// of and behind it ([`Read::twins`]). The list is told what the entries
/// say of each texture (`HostList::stated`). Whether an entry orders
/// execute-indirect after it.
pub(crate) fn title_groups(list: &HostList, count: u32, groups: *const u8) -> bool {
    thread_local! {
        static READ: std::cell::RefCell<Read> = Default::default();
    }
    if crate::meshvs::feed::asked() {
        made_readable(count, groups, |range| list.feed.made(range));
    }
    READ.with_borrow_mut(|read| {
        // SAFETY: a plain query on a live list.
        read.direct = unsafe { list.list7.GetType() } == windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_LIST_TYPE_DIRECT;
        self::read(count, groups, read);
        read.widen();
        read.host_access();
        // (`LARP_GPU_SAME_BARRIERS_ONCE`; with it unset `kept` stays as read.)
        let left_out = same_barriers(&mut read.kept);
        #[cfg(not(feature = "diagnostics"))]
        let _ = left_out;
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            let recorded = if read.kept.is_empty() && read.textures.is_empty() {
                "nothing recorded".to_owned()
            } else {
                format!(
                    "one Barrier call of {} global and {} texture barriers ({} twins given their depth textures, {} depth textures their twins){}",
                    read.kept.len(),
                    read.textures.len(),
                    read.twins.iter().filter(|t| t.0).count(),
                    read.twins.iter().filter(|t| !t.0).count(),
                    if left_out == 0 {
                        String::new()
                    } else {
                        format!("; {left_out} more global barriers equal to one of these left out (LARP_GPU_SAME_BARRIERS_ONCE)")
                    },
                )
            };
            describe(count, groups, read, &recorded)
        });
        #[cfg(feature = "diagnostics")]
        stated(list, read);
        list.stated_many(
            read.textures
                .iter()
                .zip(&read.says)
                .map(|(texture, &(at, says))| (&read.copies[at], texture.sub, texture.layout[1], says)),
        );
        if !read.twins.is_empty() {
            // (Counted under `LARP_GPU_JOIN_BARRIERS`, nothing else.)
            let ins = read.twins.iter().filter(|t| t.0).count();
            crate::diet::twins_at_call(ins, read.twins.len() - ins);
        }
        for (_, at, twin, sub) in read.twins.iter().filter(|t| !t.0) {
            list.twin_out(&read.copies[*at], twin, *sub);
        }
        if !(read.kept.is_empty() && read.textures.is_empty()) {
            // (`LARP_CARD_TIMES_BARRIERS=1`: the call's time in a stretch of its own.)
            let zone = crate::cardzones::barriers(list, || {
                let sync = |i: usize| {
                    read.kept.iter().map(|g| g.sync[i]).chain(read.textures.iter().map(|t| t.sync[i])).fold(0, |a, s| a | s)
                };
                let mut layouts: Vec<(u32, u32)> = read.textures.iter().map(|t| (t.layout[0], t.layout[1])).collect();
                layouts.sort_unstable();
                layouts.dedup();
                format!(
                    "{} global, {} texture, sync {:#x} -> {:#x}, layouts {:?}",
                    read.kept.len(),
                    read.textures.len(),
                    sync(0),
                    sync(1),
                    layouts
                )
            });
            #[cfg(feature = "diagnostics")]
            crate::passes::by(stats::SITE_TITLE);
            if read.zeroed.is_empty() && read.copied.is_empty() {
                record(&list.list7, &read.kept, &read.textures);
            } else {
                zero_textures(list, read);
            }
            crate::cardzones::barriers_recorded(list, zone);
            #[cfg(feature = "diagnostics")]
            recorded(list, stats::SITE_TITLE);
        }
        for (_, at, twin, sub) in read.twins.iter().filter(|t| t.0) {
            list.twin_in(&read.copies[*at], twin, *sub);
        }
        // (The list holds the textures from here: `HostList::stated`.)
        read.textures.clear();
        read.copies.clear();
        read.twins.clear();
        read.orders_indirect
    })
}

/// A barrier call of the title's copied whole when it was made, for a
/// recording later on another thread (`crate::list` `defer`): the title
/// builds its groups in memory of its own that it reuses.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct OwnedGroups {
    /// The call's group count, and whether its groups were unreadable (null
    /// or too many: read as a full barrier, as [`read`] reads them).
    count: u32,
    unreadable: bool,
    /// Each group's type and count, and where its records lie in `words`
    /// (none: unreadable records, read as a full barrier).
    groups: Vec<(u32, u32, Option<usize>)>,
    words: Vec<u64>,
}

/// Copies the title's barrier call `(count, groups)` ([`OwnedGroups`]).
pub(crate) fn own_groups(count: u32, groups: *const u8) -> OwnedGroups {
    let mut owned = OwnedGroups { count, unreadable: false, groups: Vec::new(), words: Vec::new() };
    if groups.is_null() || count > MOST_GROUPS {
        owned.unreadable = true;
        return owned;
    }
    // SAFETY: the title passes `count` groups.
    let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    owned.groups.reserve(groups.len());
    for g in groups {
        let size = match g.kind {
            GROUP_BUFFER => size_of::<BufferRecord>(),
            GROUP_TEXTURE => size_of::<TextureRecord>(),
            _ => 0,
        };
        if g.records.is_null() || g.count == 0 || g.count > MOST_RECORDS || size == 0 {
            owned.groups.push((g.kind, g.count, None));
            continue;
        }
        let bytes = size * g.count as usize;
        let at = owned.words.len();
        owned.words.resize(at + bytes.div_ceil(8), 0);
        // SAFETY: the group holds `count` records of `size` bytes; the
        // words were just made room for.
        unsafe { std::ptr::copy_nonoverlapping(g.records, owned.words[at..].as_mut_ptr().cast::<u8>(), bytes) };
        owned.groups.push((g.kind, g.count, Some(at)));
    }
    owned
}

/// [`title_groups`] of a copied call.
pub(crate) fn title_groups_owned(list: &HostList, owned: &OwnedGroups) -> bool {
    if owned.unreadable {
        return title_groups(list, owned.count, std::ptr::null());
    }
    let groups: Vec<Group> = owned
        .groups
        .iter()
        .map(|&(kind, count, at)| Group {
            kind,
            count,
            records: at.map_or(std::ptr::null(), |at| owned.words[at..].as_ptr().cast()),
        })
        .collect();
    title_groups(list, groups.len() as u32, groups.as_ptr().cast())
}

/// One kept entry of a title call as the host is given it: what
/// [`Read::widen`] and then [`Read::host_access`] make of it.
fn host_global(mut g: Global) -> Global {
    if g.sync[1] & SYNC_EXECUTE_INDIRECT != 0 {
        g.sync[1] |= SYNC_COMPUTE_SHADING;
    }
    if g.access[1] & ACCESS_INDIRECT_ARGUMENT != 0 {
        g.access[1] |= ACCESS_SHADER_RESOURCE;
    }
    if !g.global_takes() {
        g.access = [ACCESS_COMMON, ACCESS_COMMON];
    }
    g
}

impl From<Global> for crate::draindiet::Tuple {
    fn from(g: Global) -> Self {
        crate::draindiet::Tuple { sync: g.sync, access: g.access }
    }
}

/// The drain diet's reading of a title call `(count, groups)`
/// (`crate::draindiet`): what the call is to the tracker, and into `tuples`
/// (emptied first) its buffer entries as the host would get them as global
/// barriers, in the title's order. The steps are [`read`]'s, [`Read::take`]'s,
/// [`Read::widen`]'s and [`Read::host_access`]'s; nothing is recorded,
/// counted or changed, and no host texture is made or looked up.
///
/// - A group that cannot be read or an entry with a value outside the
///   title's mappings: the host is given a full barrier, the call goes now
///   (`Unknown`).
/// - Any texture group: the call goes now. `SameLayoutTexture` when every
///   texture entry has one host layout on both sides ([`side`]), not
///   UNDEFINED, and neither side is an unordered-access layout or names
///   unordered access; else `Layout`. (Twin copies and zero fills need the
///   host texture: they are among `Layout` here. So are the texture entries
///   the host drops, of a texture of the layer's own or one the host
///   refused. The global barrier a depth texture's twin adds is not in
///   `tuples`.)
/// - Buffer groups only: `BufferOnly`, or `Empty` when no entry is kept.
///
/// Into `textures` (emptied first) go the texture entries of the groups
/// that can be read, in the title's order: the texture, whether the layout
/// after is an unordered-access one, whether the entry changes the host
/// layout of a texture in use, whether a depth texture's twin would be
/// copied at it, and whether it takes the texture into use out of the
/// undefined layout ([`crate::draindiet::TextureEntry`], [`zeros_at`]).
pub(crate) fn classify(
    count: u32,
    groups: *const u8,
    tuples: &mut Vec<crate::draindiet::Tuple>,
    textures: &mut Vec<crate::draindiet::TextureEntry>,
) -> crate::draindiet::CallClass {
    classify_with(count, groups, tuples, textures, |resource| {
        crate::resource::depth_and_unordered(resource as crate::object::This)
    })
}

/// [`classify`], with `depth_unordered` saying whether a title texture is a
/// depth texture the title also asks unordered access for.
fn classify_with(
    count: u32,
    groups: *const u8,
    tuples: &mut Vec<crate::draindiet::Tuple>,
    textures_seen: &mut Vec<crate::draindiet::TextureEntry>,
    depth_unordered: impl Fn(usize) -> bool,
) -> crate::draindiet::CallClass {
    use crate::draindiet::{CallClass, NowWhy};
    tuples.clear();
    textures_seen.clear();
    if groups.is_null() || count > MOST_GROUPS {
        tuples.push(FULL.into());
        return CallClass::Now(NowWhy::Unknown);
    }
    // SAFETY: the title passes `count` groups.
    let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    let (mut unknown, mut textures, mut layout) = (false, false, false);
    for group in groups {
        if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS {
            unknown = true;
            tuples.push(FULL.into());
            continue;
        }
        match group.kind {
            GROUP_BUFFER => {
                // SAFETY: the group holds `count` buffer barriers.
                let records =
                    unsafe { std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize) };
                for r in records {
                    let g = Global { sync: r.sync, access: r.access };
                    if !g.known() {
                        unknown = true;
                        tuples.push(FULL.into());
                    } else if g.sync[0] != SYNC_NONE && g.sync[1] != SYNC_NONE {
                        tuples.push(host_global(g).into());
                    }
                }
            }
            GROUP_TEXTURE => {
                textures = true;
                // SAFETY: the group holds `count` texture barriers.
                let records =
                    unsafe { std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize) };
                for r in records {
                    let depth_unordered = depth_unordered(r.resource);
                    let [before, after] = [0, 1].map(|i| side(r.layout[i], r.access[i], r.sync[i], depth_unordered));
                    let unordered = (0..2).any(|i| {
                        matches!(r.layout[i], LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS)
                            || (r.access[i] != ACCESS_NO_ACCESS && r.access[i] & ACCESS_UNORDERED_ACCESS != 0)
                    });
                    layout |= before.0 != after.0 || before.0 == LAYOUT_UNDEFINED || unordered;
                    textures_seen.push(crate::draindiet::TextureEntry {
                        resource: r.resource,
                        unordered: matches!(r.layout[1], LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS),
                        // (A depth texture's unordered access is its
                        // twin's, which the entry does not move.)
                        changed: before.0 != after.0 && r.sync[0] != SYNC_NONE && !depth_unordered,
                        moved: before.0 != after.0,
                        // (As `Read::texture` copies the twin of a depth
                        // texture that has one.)
                        twin: match r.layout {
                            _ if !depth_unordered => None,
                            [from, LAYOUT_UNORDERED_ACCESS] if !matches!(from, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED) => {
                                Some(true)
                            }
                            [LAYOUT_UNORDERED_ACCESS, to] if !matches!(to, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED) => {
                                Some(false)
                            }
                            _ => None,
                        },
                        taken: (r.layout[0] == LAYOUT_UNDEFINED && r.layout[1] != LAYOUT_UNDEFINED)
                            .then_some((r.layout, r.flags)),
                    });
                }
            }
            _ => {
                unknown = true;
                tuples.push(FULL.into());
            }
        }
    }
    if unknown {
        CallClass::Now(NowWhy::Unknown)
    } else if textures {
        CallClass::Now(if layout { NowWhy::Layout } else { NowWhy::SameLayoutTexture })
    } else if tuples.is_empty() {
        CallClass::Empty
    } else {
        CallClass::BufferOnly
    }
}

/// The title memory the kept buffer entries of a title call
/// `(count, groups)` name, into `named` (emptied first), one for each
/// tuple [`classify`] gives for a buffer entry, in the title's order:
/// `range` of the entry's buffer and its part (offset and size). An entry
/// or a group that cannot be read: `(0, u64::MAX)`, everything. For the
/// drain diet's trace only; nothing is recorded, counted or changed.
pub(crate) fn named_buffers(
    count: u32,
    groups: *const u8,
    named: &mut Vec<(u64, u64)>,
    range: impl Fn(usize, (u64, u64)) -> (u64, u64),
) {
    named.clear();
    if groups.is_null() || count > MOST_GROUPS {
        named.push((0, u64::MAX));
        return;
    }
    // SAFETY: the title passes `count` groups.
    let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    for group in groups {
        if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS {
            named.push((0, u64::MAX));
            continue;
        }
        match group.kind {
            GROUP_BUFFER => {
                // SAFETY: the group holds `count` buffer barriers.
                let records =
                    unsafe { std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize) };
                for r in records {
                    let g = Global { sync: r.sync, access: r.access };
                    if !g.known() {
                        named.push((0, u64::MAX));
                    } else if g.sync[0] != SYNC_NONE && g.sync[1] != SYNC_NONE {
                        named.push(range(r.resource, (r.offset, r.size)));
                    }
                }
            }
            GROUP_TEXTURE => {}
            _ => named.push((0, u64::MAX)),
        }
    }
}

/// The calls `calls` of the title's, in the title's order, as one call:
/// every group of each, in order, none changed. None when one of them was
/// unreadable or the groups are more than a call may hold: those are sent
/// each by itself. (The drain diet sends the calls it owes so.)
pub(crate) fn join_groups(calls: &[&OwnedGroups]) -> Option<OwnedGroups> {
    let mut joined = OwnedGroups { count: 0, unreadable: false, groups: Vec::new(), words: Vec::new() };
    for call in calls {
        if call.unreadable {
            return None;
        }
        let base = joined.words.len();
        joined.words.extend_from_slice(&call.words);
        joined.groups.extend(call.groups.iter().map(|&(kind, count, at)| (kind, count, at.map(|at| at + base))));
    }
    joined.count = u32::try_from(joined.groups.len()).ok().filter(|&n| n <= MOST_GROUPS)?;
    Some(joined)
}

/// Whether a title entry that takes title texture `resource` into use out
/// of the undefined layout (`layout` before and after, `flags`) has the
/// texture given zeros at its call, as [`Read::texture`] decides it
/// ([`taken`]): for the drain diet, which takes that as work of the
/// layer's own. Nothing is made: a texture the host has not made yet may
/// be given zeros (the careful answer); one of the layer's own, or one
/// outside the alias pool, is not. (A list that is not a direct one gives
/// none either; that is not looked at.)
pub(crate) fn zeros_at(resource: usize, layout: [u32; 2], flags: u32) -> bool {
    let Some(copy) = crate::resource::host_copy_made(resource as crate::object::This) else {
        return true;
    };
    if copy.rest().is_some() || !copy.pooled() {
        return false;
    }
    // SAFETY: a plain query on a live resource.
    let desc = unsafe { copy.texture.GetDesc() };
    matches!(
        taken(layout, flags, desc.Flags, desc.Format.0 as u32, desc.SampleDesc.Count),
        Some(Taken::Cleared | Taken::Copied)
    )
}

/// [`classify`] of a copied call.
#[cfg_attr(not(test), allow(dead_code))] // (the tests read copied calls with it)
pub(crate) fn classify_owned(owned: &OwnedGroups, tuples: &mut Vec<crate::draindiet::Tuple>) -> crate::draindiet::CallClass {
    let mut textures = Vec::new();
    if owned.unreadable {
        return classify(owned.count, std::ptr::null(), tuples, &mut textures);
    }
    let groups: Vec<Group> = owned
        .groups
        .iter()
        .map(|&(kind, count, at)| Group {
            kind,
            count,
            records: at.map_or(std::ptr::null(), |at| owned.words[at..].as_ptr().cast()),
        })
        .collect();
    classify(groups.len() as u32, groups.as_ptr().cast(), tuples, &mut textures)
}

/// A legacy transition of the title's (`ResourceBarrier`) of title texture
/// `resource` from state `before` to `after`, of one subresource or all
/// (`u32::MAX`): the texture barrier between the layouts the specification
/// gives the two states, with every access either holds, recorded as a
/// title entry is ([`title_groups`]). A title texture is driven by
/// enhanced barriers alone.
pub(crate) fn title_transition(list: &HostList, resource: usize, subresource: u32, before: u32, after: u32) {
    let record = TextureRecord {
        sync: [SYNC_ALL, SYNC_ALL],
        access: [ACCESS_COMMON, ACCESS_COMMON],
        layout: [state_layout(before), state_layout(after)],
        resource,
        sub: [subresource, 0, 0, 0, 0, 0],
        flags: 0,
        _pad: 0,
    };
    let group = Group { kind: GROUP_TEXTURE, count: 1, records: std::ptr::from_ref(&record).cast() };
    title_groups(list, 1, std::ptr::from_ref(&group).cast());
}

/// The title's wait for earlier work (pipeline sync 0x420) on `list`: a
/// global barrier ALL / COMMON to ALL / COMMON.
pub(crate) fn sync_wait(list: &HostList) {
    #[cfg(feature = "diagnostics")]
    crate::passes::by(stats::SITE_SYNC);
    record(&list.list7, &[FULL], &[]);
    #[cfg(feature = "diagnostics")]
    recorded(list, stats::SITE_SYNC);
}

/// The title's wait for earlier work as [`sync_wait`] records it, into
/// `list`, a list of ours; the error of its cast to
/// `ID3D12GraphicsCommandList7` if that fails (the host device's lists
/// have the interface, `crate::host` `enhanced_barriers`).
pub(crate) fn sync_on(list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
    record(&list.cast()?, &[FULL], &[]);
    Ok(())
}

/// What `crate::barriers` keeps of a host list's draws and barrier calls
/// (`crate::host::HostList::barrier_marks`), for the list numbered `id`
/// ([`HostList::id`]): taken anew when the number is not the list's now.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(crate) struct Marks {
    id: u64,
    /// A key of the target set of the list's last draw, and the barrier
    /// calls recorded since ([`drawn`]).
    targets: u64,
    since_draw: u32,
    /// Barrier calls of any kind recorded into the list ([`recorded`],
    /// [`other_barrier`]).
    calls: u64,
    /// The title's barrier calls ordering execute-indirect after them, and
    /// its syncs 0x420 ([`title_ordered_indirect`]).
    ordering: u64,
    /// The layout the title's barriers in this list last stated of each
    /// texture they named ([`stated`]): of the whole texture, or none where
    /// its last entry named a range of subresources.
    stated: std::collections::HashMap<usize, Option<u32>>,
    /// The uses in this list of textures no barrier of the list had named,
    /// each its texture, the host state the use needs and the use's place
    /// in the code: counted when the list is submitted ([`submitted`]).
    pending: Vec<(usize, u32, (&'static str, u32))>,
}

#[cfg(feature = "diagnostics")]
fn marks(list: &HostList) -> std::sync::MutexGuard<'_, Marks> {
    let mut marks = list.barrier_marks();
    let id = list.id();
    if marks.id != id {
        *marks = Marks { id, ..Default::default() };
    }
    marks
}

/// Diagnostics: the layouts a title call states of its textures are kept
/// for the list ([`Marks::stated`]), for [`used`] and
/// [`submitted`]. (A texture a call names both whole and by a range counts
/// as named by the range: the call's order between the two is not kept.)
#[cfg(feature = "diagnostics")]
fn stated(list: &HostList, read: &Read) {
    if read.told.is_empty() && read.ranged_named.is_empty() {
        return;
    }
    let mut marks = marks(list);
    for &(resource, after) in &read.told {
        marks.stated.insert(resource, Some(after));
    }
    for &resource in &read.ranged_named {
        marks.stated.insert(resource, None);
    }
}

/// The host states a texture in layout `layout` (a `D3D12_BARRIER_LAYOUT`)
/// may be used in, by the enhanced barriers specification's table of the
/// accesses each layout is compatible with: shader reads 0x40 | 0x80, depth
/// read 0x20 and write 0x10, render target 0x4, unordered access 0x8, copy
/// destination 0x400 and source 0x800, resolve destination 0x1000 and
/// source 0x2000; as the host has the title's layout ([`side`]). A layout
/// not in the table holds none.
#[cfg(feature = "diagnostics")]
fn layout_holds(layout: u32) -> u32 {
    const SHADER: u32 = 0x40 | 0x80;
    match layout {
        // COMMON; GENERIC_READ.
        0 => SHADER | 0x400 | 0x800,
        1 => SHADER | 0x800,
        // RENDER_TARGET, UNORDERED_ACCESS, DEPTH_STENCIL_WRITE and _READ,
        // SHADER_RESOURCE, COPY_SOURCE, COPY_DEST, RESOLVE_SOURCE and _DEST.
        2 => 0x4,
        3 => 0x8,
        4 => 0x10 | 0x20,
        5 => 0x20,
        // (GENERIC_READ on the host, [`side`].)
        6 => SHADER | 0x800,
        7 => 0x800,
        8 => 0x400,
        9 => 0x2000,
        10 => 0x1000,
        // The back buffer handed to the display: the common layout on the
        // host ([`side`]).
        31 => SHADER | 0x400 | 0x800,
        // The direct queue's COMMON, GENERIC_READ, UNORDERED_ACCESS,
        // SHADER_RESOURCE, COPY_SOURCE, COPY_DEST.
        18 => SHADER | 0x400 | 0x800 | 0x8,
        19 => SHADER | 0x800 | 0x20 | 0x2000,
        20 => 0x8,
        21 => SHADER,
        22 => 0x800,
        23 => 0x400,
        _ => 0,
    }
}

/// Diagnostics: a command of the title's in `list` uses title texture
/// `resource` in a way that needs host state `wanted` (the legacy state of
/// the use: a target, a depth target read or written, a shader's read or
/// unordered access, a copy's or resolve's side), at `at` in the code.
/// Counted by what the title's own barriers said of the texture
/// ([`stats::Moved`]): the layer records no layout change for the use, so
/// the layout the title states must hold it. With a barrier of the texture
/// in the list already, by that; else when the list is submitted
/// ([`submitted`]), by the barriers of the lists submitted before it: the
/// title states a list's first use of a texture in a list of its own,
/// recorded when the lists are submitted and submitted ahead of them
/// (`gctx_barrier_record_transition`'s first uses).
#[cfg(feature = "diagnostics")]
pub(crate) fn used(list: &HostList, resource: usize, wanted: u32, at: &'static std::panic::Location<'static>) {
    use stats::Moved;
    let site = (at.file(), at.line());
    let said = {
        let mut marks = marks(list);
        let Some(&said) = marks.stated.get(&resource) else {
            marks.pending.push((resource, wanted, site));
            return;
        };
        said
    };
    count_move(said, wanted, site, [Moved::Stated, Moved::Other, Moved::Ranged]);
}

/// Diagnostics: `list` is submitted, in the title's order. Its uses of
/// textures no barrier of its own had named ([`used`]) are counted
/// by what the lists submitted before it said, and what its own barriers
/// say is kept for the lists after it ([`stats::NAMED`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn submitted(list: &HostList) {
    use stats::Moved;
    let (pending, stated) = {
        let mut marks = marks(list);
        let stated: Vec<(usize, Option<u32>)> = marks.stated.iter().map(|(&r, &s)| (r, s)).collect();
        (std::mem::take(&mut marks.pending), stated)
    };
    if pending.is_empty() && stated.is_empty() {
        return;
    }
    let said: Vec<Option<Option<u32>>> = {
        let mut named = stats::NAMED.lock().unwrap_or_else(|e| e.into_inner());
        let named = named.get_or_insert_with(Default::default);
        let said = pending.iter().map(|p| named.get(&p.0).copied()).collect();
        named.extend(stated);
        said
    };
    for (&(_, wanted, site), said) in pending.iter().zip(said) {
        match said {
            Some(said) => count_move(said, wanted, site, [Moved::EarlierStated, Moved::EarlierOther, Moved::EarlierRanged]),
            None => count_move(None, wanted, site, [Moved::Never; 3]),
        }
    }
}

/// One use counted ([`stats::MOVED`]): `said`, the layout
/// the title's last barrier left the whole texture in (none: it named a
/// range), holds host state `wanted`, does not, or is none, as `classes`.
#[cfg(feature = "diagnostics")]
fn count_move(said: Option<u32>, wanted: u32, site: (&'static str, u32), classes: [stats::Moved; 3]) {
    // (The common state, no bit: held by the common layouts alone.)
    let holds = |layout: u32| {
        if wanted == 0 { matches!(layout, 0 | 18) } else { layout_holds(layout) & wanted == wanted }
    };
    let class = match said {
        Some(layout) if holds(layout) => classes[0],
        Some(layout) => {
            let mut other = stats::MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner());
            *other.get_or_insert_with(Default::default).entry((layout, wanted)).or_insert(0) += 1;
            classes[1]
        }
        None => classes[2],
    };
    let mut moved = stats::MOVED.lock().unwrap_or_else(|e| e.into_inner());
    moved.get_or_insert_with(Default::default).entry(site).or_insert([0; 7])[class as usize] += 1;
}

/// A host barrier call of site `site` was recorded into `list`.
#[cfg(feature = "diagnostics")]
pub(crate) fn recorded(list: &HostList, site: usize) {
    stats::add(site, 1);
    let mut marks = marks(list);
    marks.since_draw += 1;
    marks.calls += 1;
}

/// A barrier call of no site above was recorded into `list` (the title's
/// legacy barriers): for [`epochs`] only.
#[cfg(feature = "diagnostics")]
pub(crate) fn other_barrier(list: &HostList) {
    marks(list).calls += 1;
}

/// A title barrier call with an entry ordering execute-indirect after it,
/// or a sync 0x420, was recorded into `list`: for [`epochs`].
#[cfg(feature = "diagnostics")]
pub(crate) fn title_ordered_indirect(list: &HostList) {
    marks(list).ordering += 1;
}

/// The barrier calls of any kind recorded into `list` so far, and the
/// title's calls ordering execute-indirect ([`Marks`]): what
/// `crate::draw::State`'s count of unordered views compares.
#[cfg(feature = "diagnostics")]
pub(crate) fn epochs(list: &HostList) -> (u64, u64) {
    let marks = marks(list);
    (marks.calls, marks.ordering)
}

/// A draw into the target set `targets` (a key of its handles) is
/// recorded into `list`: the barrier calls recorded since the list's last
/// draw into the same set are counted (each may end a render pass that
/// the draws could have shared).
#[cfg(feature = "diagnostics")]
pub(crate) fn drawn(list: &HostList, targets: u64) {
    let mut marks = marks(list);
    if marks.targets == targets {
        stats::add(stats::BETWEEN_DRAWS, u64::from(marks.since_draw));
    }
    marks.targets = targets;
    marks.since_draw = 0;
}

/// What orders the record of an indirect execution of the title's own
/// record on the host (counted).
#[cfg(feature = "diagnostics")]
pub(crate) enum Execution {
    /// Unclamped, the record in an unordered access range bound earlier in
    /// its host list; whether a title barrier ordering execute-indirect
    /// stands after the last such bind.
    Bound(bool),
    /// Unclamped, the record bound as a UAV nowhere earlier in its host
    /// list (written in another list, or not by a shader).
    Elsewhere,
    /// Clamped (the clamp reads the record in a shader).
    Clamped,
}

/// An indirect execution of the title's record, `first` of its host list.
#[cfg(feature = "diagnostics")]
pub(crate) fn execution(e: Execution, first: bool) {
    stats::add(
        match e {
            Execution::Bound(true) => stats::INDIRECT_BOUND_ORDERED,
            Execution::Bound(false) => stats::INDIRECT_BOUND_OPEN,
            Execution::Elsewhere => stats::INDIRECT_ELSEWHERE,
            Execution::Clamped => stats::INDIRECT_CLAMPED,
        },
        1,
    );
    if first {
        stats::add(stats::INDIRECT_FIRST, 1);
    }
}

/// A command binding an unordered access view that a command which may
/// store bound earlier in its host list, with no barrier call between
/// (`indirect`: an indirect execution), counted.
#[cfg(feature = "diagnostics")]
pub(crate) fn unordered(indirect: bool) {
    stats::add(if indirect { stats::UNORDERED_INDIRECT } else { stats::UNORDERED_OTHER }, 1);
}

/// A pipeline sync of the title's: vt+0x418 (`cache`, a cache write-back
/// or invalidate) or vt+0x420 (a wait for earlier work), counted and noted.
#[cfg(feature = "diagnostics")]
pub(crate) fn sync_seen(list: &HostList, cache: bool, flags: u32, control: u32, recorded: &str) {
    stats::add(if cache { stats::SYNC_418 } else { stats::SYNC_420 }, 1);
    list.note_op(|| {
        format!(
            "pipeline sync {} flags {flags:#x} control {control:#x}: {recorded}",
            if cache { "0x418 (caches)" } else { "0x420 (wait for earlier work)" }
        )
    });
}

#[cfg(feature = "diagnostics")]
pub(crate) mod stats {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::Global;

    pub(crate) const CALLS: usize = 0;
    pub(crate) const BUFFER_ENTRIES: usize = 1;
    pub(crate) const TEXTURE_ENTRIES: usize = 2;
    pub(crate) const PASSED: usize = 3;
    pub(crate) const DROPPED_BEFORE: usize = 4;
    pub(crate) const DROPPED_AFTER: usize = 5;
    pub(crate) const EMPTY_CALLS: usize = 6;
    pub(crate) const UNKNOWN_GROUPS: usize = 7;
    pub(crate) const UNKNOWN_VALUES: usize = 8;
    pub(crate) const CALLS_ORDERING_INDIRECT: usize = 9;
    pub(crate) const INDIRECT_FIRST: usize = 10;
    pub(crate) const INDIRECT_BOUND_ORDERED: usize = 11;
    pub(crate) const INDIRECT_BOUND_OPEN: usize = 12;
    pub(crate) const INDIRECT_ELSEWHERE: usize = 13;
    pub(crate) const INDIRECT_CLAMPED: usize = 14;
    pub(crate) const SITE_TITLE: usize = 15;
    pub(crate) const SITE_COPY_BEFORE: usize = 16;
    pub(crate) const SITE_COPY_BETWEEN: usize = 17;
    pub(crate) const SITE_COPY_AFTER: usize = 18;
    pub(crate) const SITE_DUMP: usize = 19;
    pub(crate) const SITE_SYNC: usize = 20;
    pub(crate) const BETWEEN_DRAWS: usize = 21;
    pub(crate) const SYNC_418: usize = 22;
    pub(crate) const SYNC_420: usize = 23;
    pub(crate) const SITE_CLAMP_AFTER: usize = 24;
    pub(crate) const UNORDERED_INDIRECT: usize = 25;
    pub(crate) const UNORDERED_OTHER: usize = 26;
    pub(crate) const ANY_ACCESS: usize = 27;
    pub(crate) const TEXTURES_PASSED: usize = 28;
    pub(crate) const TEXTURES_REFUSED: usize = 29;
    pub(crate) const BRACKETS: usize = 30;
    pub(crate) const TWINS_IN: usize = 31;
    pub(crate) const TWINS_OUT: usize = 32;
    pub(crate) const TWINS_NOT: usize = 33;
    pub(crate) const SITE_BLACKWELL_DOF_AFTER: usize = 34;
    pub(crate) const SITE_WINDOW_VISIBILITY: usize = 35;
    const COUNTERS: usize = 36;

    static COUNT: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];
    /// Entries by their four values (all read, kept or not).
    pub(crate) static PAIRS: Mutex<Option<HashMap<Global, u64>>> = Mutex::new(None);
    /// Buffer entries by the object they name.
    pub(crate) static OBJECTS: Mutex<Option<HashMap<usize, u64>>> = Mutex::new(None);

    pub(crate) fn add(c: usize, n: u64) {
        COUNT[c].fetch_add(n, Relaxed);
    }

    /// What the title's barriers said of a texture a command of the
    /// title's uses (`super::used`). The last one in the same list: left the
    /// whole texture in a layout that holds the use; in one that does not;
    /// named a range of its subresources. With none in the list yet, the
    /// last one of the lists submitted before it (`super::submitted`), the
    /// same three. Or no barrier of the title's in a list submitted before
    /// named the texture.
    #[derive(Clone, Copy)]
    pub(crate) enum Moved {
        Stated = 0,
        Other = 1,
        Ranged = 2,
        EarlierStated = 3,
        EarlierOther = 4,
        EarlierRanged = 5,
        Never = 6,
    }
    /// The uses by their place in the code and [`Moved`].
    pub(crate) static MOVED: Mutex<Option<HashMap<(&'static str, u32), [u64; 7]>>> = Mutex::new(None);
    /// Those of [`Moved::Other`] and [`Moved::EarlierOther`] by the
    /// title's layout and the host state the use needs.
    pub(crate) static MOVED_OTHER: Mutex<Option<HashMap<(u32, u32), u64>>> = Mutex::new(None);
    /// The textures a title barrier named in a list submitted so far, each
    /// with the layout the last one left the whole of it in (none: it named
    /// a range), in the order of submission. By the resource object's
    /// address: one made again at an address has what was said of the one
    /// before.
    pub(crate) static NAMED: Mutex<Option<HashMap<usize, Option<u32>>>> = Mutex::new(None);

    /// The barrier lines of the diagnostics report, per frame.
    pub(crate) fn report(frames: f64) {
        let c: Vec<f64> = COUNT.iter().map(|a| a.swap(0, Relaxed) as f64 / frames).collect();
        let pairs = PAIRS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let objects = OBJECTS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let mut objects: Vec<(usize, u64)> = objects.into_iter().collect();
        objects.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let most = objects.first().map_or_else(
            || "none".to_owned(),
            |&(object, n)| {
                let size = crate::resource::buffer_bytes(object as crate::object::This)
                    .map_or_else(|| "not a title buffer now".to_owned(), |(_, size)| format!("{size:#x} bytes"));
                format!("{:.1} name the most-named object {object:#x} ({size})", n as f64 / frames)
            },
        );
        let others: u64 = objects.iter().skip(1).map(|&(_, n)| n).sum();
        tracing::debug!(
            "  title barriers per frame: {:.1} calls ({:.1} with nothing passed to the host, {:.1} with an entry \
             ordering execute-indirect after it); entries {:.1} buffer, {:.1} texture; of the buffer entries {:.1} \
             kept as global barriers ({:.1} of them given any access, their pair being none a global barrier takes), \
             dropped {:.1} with SyncBefore NONE and {:.1} with SyncAfter NONE; of the texture entries {:.1} passed as \
             texture barriers on their host textures and {:.1} not (the host refused the texture; must be 0); {:.1} \
             groups of an unknown type or count and {:.1} entries with a value outside the title's mappings, each \
             made a full barrier; of the buffer entries {most}, {:.1} name {} other objects",
            c[CALLS],
            c[EMPTY_CALLS],
            c[CALLS_ORDERING_INDIRECT],
            c[BUFFER_ENTRIES],
            c[TEXTURE_ENTRIES],
            c[PASSED],
            c[ANY_ACCESS],
            c[DROPPED_BEFORE],
            c[DROPPED_AFTER],
            c[TEXTURES_PASSED],
            c[TEXTURES_REFUSED],
            c[UNKNOWN_GROUPS],
            c[UNKNOWN_VALUES],
            others as f64 / frames,
            objects.len().saturating_sub(1),
        );
        tracing::debug!(
            "  the layer's own on title textures per frame: {:.1} subresource ranges taken to a copy layout and back at \
             a submission (uploads, the copy back, the capture, the present); at the title's barriers of depth \
             textures with a colour twin, {:.1} twins given what the depth texture holds (entering UNORDERED_ACCESS) \
             and {:.1} depth textures what the twin holds (leaving it), {:.1} not given (a range of a depth texture \
             with a stencil plane; must be 0)",
            c[BRACKETS],
            c[TWINS_IN],
            c[TWINS_OUT],
            c[TWINS_NOT],
        );
        {
            let moved = MOVED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let other = MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let mut sites: Vec<((&'static str, u32), [u64; 7])> = moved.into_iter().collect();
            sites.sort_by_key(|(_, n)| std::cmp::Reverse(n.iter().sum::<u64>()));
            let mut all = [0u64; 7];
            for (_, n) in &sites {
                for (a, n) in all.iter_mut().zip(n) {
                    *a += n;
                }
            }
            let per = |n: u64| n as f64 / frames;
            let row = |n: &[u64; 7]| {
                let n: Vec<String> = n.iter().map(|&n| format!("{:.1}", per(n))).collect();
                n.join(" / ")
            };
            let by_site: Vec<String> = sites
                .iter()
                .take(16)
                .map(|((file, line), n)| format!("{}:{line} {}", file.rsplit(['/', '\\']).next().unwrap_or(file), row(n)))
                .collect();
            let mut other: Vec<((u32, u32), u64)> = other.into_iter().collect();
            other.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
            let other: Vec<String> = other
                .iter()
                .take(8)
                .map(|((layout, wanted), n)| {
                    format!("layout {} for state {wanted:#x} {:.1}", super::layout_name(*layout), per(*n))
                })
                .collect();
            tracing::debug!(
                "  uses of title textures by the title's commands per frame (once a list and texture and kind of use), by \
                 what the title's barriers said of the texture (its last one in the same list left the whole texture \
                 in a layout that holds the use / in one that does not / named a range of it / none in the list yet, \
                 and the last one of the lists submitted before it left it in a layout that holds the use / in one \
                 that does not / named a range of it / no title barrier submitted before named it: a texture the \
                 title does not track, in the common layout): {} in all; by the use's place in the code: {}; those \
                 in a layout that does not hold the use (must be none): {}",
                row(&all),
                by_site.join("; "),
                if other.is_empty() { "none".to_owned() } else { other.join(", ") },
            );
        }
        let mut pairs: Vec<(Global, u64)> = pairs.into_iter().collect();
        pairs.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let all = pairs.len();
        let top: Vec<String> =
            pairs.iter().take(10).map(|(g, n)| format!("{} {:.1}", g.text(), *n as f64 / frames)).collect();
        tracing::debug!(
            "  title barrier entries per frame by their values, the ten most frequent of {all}: {}",
            top.join(", ")
        );
        tracing::debug!(
            "  indirect executions of the title's own record per frame, by what orders the record: {:.1} unclamped \
             with the record in a UAV range bound earlier in its host list, {:.1} of them with a title barrier \
             ordering execute-indirect after the last such bind and {:.1} with none; {:.1} unclamped with the record \
             bound as a UAV nowhere earlier in its host list (written in another list or not by a shader: the dump's \
             scan places them); {:.1} clamped; {:.1} the first of their host list",
            c[INDIRECT_BOUND_ORDERED] + c[INDIRECT_BOUND_OPEN],
            c[INDIRECT_BOUND_ORDERED],
            c[INDIRECT_BOUND_OPEN],
            c[INDIRECT_ELSEWHERE],
            c[INDIRECT_CLAMPED],
            c[INDIRECT_FIRST],
        );
        tracing::debug!(
            "  commands per frame binding an unordered access view that a command which may store bound earlier in \
             the same host list, with no barrier call between: {:.1} indirect executions, {:.1} draws and dispatches \
             (views: textures by resource, buffers by title range, root views by address and set size, a table \
             entry's first view; views a program picks from the heap by index are not seen)",
            c[UNORDERED_INDIRECT],
            c[UNORDERED_OTHER],
        );
        tracing::debug!(
            "  host barrier calls per frame by site: {:.1} for the title's groups, {:.1} before, {:.1} between and \
             {:.1} after copies on the card, {:.1} before the dump's copies, {:.1} for pipeline syncs, {:.1} after a \
             clamp, {:.1} after the depth-of-field resolve, {:.1} after window culling; {:.1} of these between \
             two draws of one target set in a host list (an upper bound on the render passes they end); pipeline \
             syncs seen: {:.1} 0x420, {:.1} 0x418",
            c[SITE_TITLE],
            c[SITE_COPY_BEFORE],
            c[SITE_COPY_BETWEEN],
            c[SITE_COPY_AFTER],
            c[SITE_DUMP],
            c[SITE_SYNC],
            c[SITE_CLAMP_AFTER],
            c[SITE_BLACKWELL_DOF_AFTER],
            c[SITE_WINDOW_VISIBILITY],
            c[BETWEEN_DRAWS],
            c[SYNC_420],
            c[SYNC_418],
        );
    }
}

#[cfg(test)]
mod after_compute_tests {
    use super::*;

    #[test]
    fn the_resolve_wait_is_for_rtx_50_under_windows_only() {
        assert!(dof_barrier_for(50, false));
        assert!(!dof_barrier_for(50, true));
        assert!(!dof_barrier_for(40, false));
        assert!(!dof_barrier_for(0, false));
    }

    #[test]
    fn the_resolve_wait_is_a_global_barrier_the_host_takes() {
        let g = Wait::BlackwellDofAfter.global();
        assert_eq!(g.sync, [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING]);
        assert_eq!(g.access, [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE]);
        assert!(g.global_takes() && g.known());
        assert!(Wait::after_compute("577248728544d74b").is_none());
    }

    #[test]
    fn the_window_culling_wait_orders_indirect_arguments_too() {
        let g = Wait::WindowVisibility.global();
        assert_eq!(g.sync, [SYNC_COMPUTE_SHADING, SYNC_ALL]);
        assert!(g.global_takes() && g.known() && g.orders_indirect());
    }
}

/// `LARP_GPU_SAME_BARRIERS_ONCE`: the choice over made-up calls (no host).
#[cfg(test)]
mod same_tests {
    use super::*;

    const SHADING: u32 = SYNC_ALL_SHADING;
    const WRITTEN: u32 = ACCESS_UNORDERED_ACCESS;
    const READ: u32 = ACCESS_SHADER_RESOURCE;

    fn g(before: u32, after: u32, was: u32, is: u32) -> Global {
        Global { sync: [before, after], access: [was, is] }
    }

    /// Entry `i` of a made-up family: every one differs from every other.
    fn nth(i: u32) -> Global {
        g(SHADING, SHADING, i, WRITTEN)
    }

    #[test]
    fn the_switch_is_off_unless_it_says_one_or_count() {
        assert_eq!(Same::of(None), Same::Passed);
        assert_eq!(Same::of(Some("1")), Same::Once);
        assert_eq!(Same::of(Some("count")), Same::Counted);
        for other in ["", "0", "2", "true", "on", " 1", "1 ", "COUNT", "once"] {
            assert_eq!(Same::of(Some(other)), Same::Passed, "{other:?}");
        }
    }

    #[test]
    fn unset_passes_a_call_as_it_is() {
        let call = vec![nth(1), nth(1), nth(2), nth(1), FULL, FULL];
        let mut passed = call.clone();
        assert_eq!(Same::Passed.apply(&mut passed), (0, 0));
        assert_eq!(passed, call);
    }

    #[test]
    fn count_passes_a_call_as_it_is_and_counts() {
        let call = vec![nth(1), nth(1), nth(2), nth(1), FULL, FULL];
        let mut passed = call.clone();
        assert_eq!(Same::Counted.apply(&mut passed), (3, 0));
        assert_eq!(passed, call);
    }

    #[test]
    fn one_passes_each_distinct_barrier_once_in_the_calls_order() {
        let (a, b, c) = (g(SHADING, SHADING, WRITTEN, READ), g(SHADING, SHADING, READ, WRITTEN), FULL);
        let mut call = vec![a, b, a, a, c, b, c];
        assert_eq!(Same::Once.apply(&mut call), (4, 4));
        assert_eq!(call, [a, b, c]);
        // (Nothing more to take from what is left.)
        assert_eq!(Same::Once.apply(&mut call), (0, 0));
        assert_eq!(call, [a, b, c]);
    }

    #[test]
    fn nothing_is_taken_from_a_call_without_equal_entries() {
        for call in [vec![], vec![FULL], vec![nth(1), nth(2), nth(3)]] {
            let mut left = call.clone();
            assert_eq!(repeated(&call), 0);
            assert_eq!(once(&mut left), 0);
            assert_eq!(left, call);
        }
    }

    #[test]
    fn a_difference_in_any_one_value_keeps_both() {
        let a = g(SHADING, SHADING, WRITTEN, READ);
        let others = [
            g(SYNC_COMPUTE_SHADING, SHADING, WRITTEN, READ),
            g(SHADING, SYNC_COMPUTE_SHADING, WRITTEN, READ),
            g(SHADING, SHADING, READ, READ),
            g(SHADING, SHADING, WRITTEN, WRITTEN),
            // A wider barrier is another barrier: not taken for the narrower one.
            g(SHADING, SHADING | SYNC_EXECUTE_INDIRECT, WRITTEN, READ | ACCESS_INDIRECT_ARGUMENT),
        ];
        for b in others {
            for call in [vec![a, b], vec![b, a]] {
                let mut left = call.clone();
                assert_eq!(once(&mut left), 0, "{call:?}");
                assert_eq!(left, call);
            }
        }
        let mut all = vec![a];
        all.extend(others);
        let whole = all.clone();
        assert_eq!(once(&mut all), 0);
        assert_eq!(all, whole);
    }

    /// What is taken out equals an entry before it that stays; what stays
    /// keeps its order; and the count of `count` is what `1` takes.
    #[test]
    fn what_is_left_states_what_the_call_stated() {
        // (A fixed sequence of numbers, the same every run.)
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = |under: u32| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((state >> 33) as u32) % under
        };
        for round in 0..400 {
            let distinct = 1 + next(48);
            let call: Vec<Global> = (0..next(200)).map(|_| nth(next(distinct))).collect();
            let mut left = call.clone();
            let out = once(&mut left);
            assert_eq!(out, repeated(&call), "round {round}");
            assert_eq!(left.len() + out as usize, call.len(), "round {round}");
            // What is left is the call with entries taken out, in its order.
            let mut rest = call.iter();
            for kept in &left {
                assert!(rest.any(|c| c == kept), "round {round}: an entry out of the call's order");
            }
            // Every barrier of the call is still stated, and the first of each stays where it led.
            let firsts = |v: &[Global]| {
                let mut firsts: Vec<Global> = Vec::new();
                for e in v {
                    if !firsts.contains(e) {
                        firsts.push(*e);
                    }
                }
                firsts
            };
            assert_eq!(firsts(&left), firsts(&call), "round {round}");
            if firsts(&call).len() <= Seen::MOST {
                assert_eq!(left, firsts(&call), "round {round}");
            }
        }
    }

    #[test]
    fn a_call_of_more_distinct_barriers_than_are_held_keeps_the_rest() {
        let most = Seen::MOST as u32;
        let mut call: Vec<Global> = (0..most + 8).map(nth).collect();
        call.extend((0..most + 8).map(nth));
        let whole = call.clone();
        assert_eq!(repeated(&call), most);
        assert_eq!(once(&mut call), most);
        // The first of each, then the second of those not held.
        let mut expected: Vec<Global> = whole[..(most + 8) as usize].to_vec();
        expected.extend((most..most + 8).map(nth));
        assert_eq!(call, expected);
    }

    /// A made-up title call of buffer entries through the read the title's
    /// calls take (`read`, `Read::widen`, `Read::host_access`): entries of
    /// several buffers with one sync and access pair are one global barrier,
    /// an entry that orders execute-indirect is equal to one stated as it is
    /// widened, and whether the call orders execute-indirect stays as read.
    #[test]
    fn buffer_entries_of_one_pair_become_one_global_barrier() {
        let entry = |resource: usize, sync: [u32; 2], access: [u32; 2]| BufferRecord {
            sync,
            access,
            resource,
            offset: 0,
            size: u64::MAX,
        };
        let records = [
            entry(0x1000, [SHADING, SHADING], [WRITTEN, READ]),
            entry(0x2000, [SHADING, SHADING], [WRITTEN, READ]),
            entry(0x3000, [SHADING, SYNC_EXECUTE_INDIRECT], [WRITTEN, ACCESS_INDIRECT_ARGUMENT]),
            entry(0x4000, [SHADING, SHADING], [WRITTEN, READ]),
            entry(
                0x5000,
                [SHADING, SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING],
                [WRITTEN, ACCESS_INDIRECT_ARGUMENT | READ],
            ),
            // Dropped by the read (SyncBefore NONE): not an entry here.
            entry(0x6000, [SYNC_NONE, SHADING], [ACCESS_NO_ACCESS, WRITTEN]),
        ];
        let group = Group { kind: GROUP_BUFFER, count: records.len() as u32, records: records.as_ptr().cast() };
        let mut call = Read::default();
        read(1, std::ptr::from_ref(&group).cast(), &mut call);
        call.widen();
        call.host_access();
        let passed = call.kept.clone();
        assert_eq!(passed.len(), 5);
        let orders = call.orders_indirect;
        assert!(orders);
        assert_eq!(Same::Once.apply(&mut call.kept), (3, 3));
        assert_eq!(call.kept, [passed[0], passed[2]]);
        assert_eq!(call.orders_indirect, orders);
        assert!(call.kept.iter().any(Global::orders_indirect));
    }
}

#[cfg(test)]
mod classify_tests {
    use super::*;
    use crate::draindiet::{CallClass, NowWhy, TextureEntry, Tuple};

    const SHADING: u32 = SYNC_ALL_SHADING;
    const READ: u32 = ACCESS_SHADER_RESOURCE;
    const WRITTEN: u32 = ACCESS_UNORDERED_ACCESS;

    fn buffer(sync: [u32; 2], access: [u32; 2]) -> BufferRecord {
        BufferRecord { sync, access, resource: 0x1000, offset: 0, size: u64::MAX }
    }

    fn texture(resource: usize, layout: [u32; 2], access: [u32; 2]) -> TextureRecord {
        TextureRecord { sync: [SHADING, SHADING], access, layout, resource, sub: WHOLE, flags: 0, _pad: 0 }
    }

    fn buffers(records: &[BufferRecord]) -> Group {
        Group { kind: GROUP_BUFFER, count: records.len() as u32, records: records.as_ptr().cast() }
    }

    fn textures(records: &[TextureRecord]) -> Group {
        Group { kind: GROUP_TEXTURE, count: records.len() as u32, records: records.as_ptr().cast() }
    }

    /// The call's class and tuples; no texture is depth and unordered but
    /// 0xD000.
    fn class(groups: &[Group]) -> (CallClass, Vec<Tuple>) {
        let mut tuples = vec![Tuple::FULL; 3];
        let class =
            classify_with(groups.len() as u32, groups.as_ptr().cast(), &mut tuples, &mut Vec::new(), |r| r == 0xD000);
        (class, tuples)
    }

    /// The call's texture entries as the glue is given them.
    fn seen(groups: &[Group]) -> Vec<TextureEntry> {
        let entry = TextureEntry { resource: 1, unordered: true, changed: true, ..Default::default() };
        let (mut tuples, mut seen) = (Vec::new(), vec![entry; 2]);
        classify_with(groups.len() as u32, groups.as_ptr().cast(), &mut tuples, &mut seen, |r| r == 0xD000);
        seen
    }

    #[test]
    fn the_texture_entries_are_handed_back_with_their_layout_after() {
        // (`moved`: the host layouts differ, whether or not the texture
        // was in use before.)
        let entry = |resource, unordered, changed| TextureEntry { resource, unordered, changed, moved: changed, ..Default::default() };
        let none = TextureRecord {
            sync: [SYNC_NONE, SHADING],
            ..texture(0x7003, [LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS], [ACCESS_NO_ACCESS, WRITTEN])
        };
        let records = [
            // Into unordered access, and out of it: a change either way.
            texture(0x7000, [LAYOUT_SHADER_RESOURCE, LAYOUT_UNORDERED_ACCESS], [READ, WRITTEN]),
            texture(0x7001, [LAYOUT_DIRECT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE], [WRITTEN, READ]),
            // The direct queue's unordered layout is one too.
            texture(0x7002, [LAYOUT_COMMON, LAYOUT_DIRECT_UNORDERED_ACCESS], [ACCESS_COMMON, WRITTEN]),
            // Not in use before (sync none): nothing to finish.
            none,
            // Unordered to unordered, and two title layouts that are one
            // on the host: no change.
            texture(0x7004, [LAYOUT_UNORDERED_ACCESS; 2], [WRITTEN; 2]),
            texture(0x7005, [LAYOUT_SHADER_RESOURCE, LAYOUT_GENERIC_READ], [READ, READ]),
            // A depth texture with unordered access: its twin is what
            // shaders write, and the entry does not move the twin.
            texture(0xD000, [LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNORDERED_ACCESS], [ACCESS_DEPTH_STENCIL_WRITE, WRITTEN]),
            // The same texture again: the entries stay in the title's order.
            texture(0x7000, [LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE], [WRITTEN, READ]),
        ];
        let more = [buffer([SHADING, SHADING], [WRITTEN, READ])];
        assert_eq!(
            seen(&[textures(&records[..4]), buffers(&more), textures(&records[4..])]),
            [
                entry(0x7000, true, true),
                entry(0x7001, false, true),
                entry(0x7002, true, true),
                TextureEntry { moved: true, ..entry(0x7003, true, false) },
                entry(0x7004, true, false),
                entry(0x7005, false, false),
                // (Its twin is copied behind the call: it enters.)
                TextureEntry { moved: true, twin: Some(true), ..entry(0xD000, true, false) },
                entry(0x7000, false, true),
            ]
        );
        // What rides on a call: a depth texture's twin copied behind the
        // call (the entry enters unordered access) or ahead of it (it
        // leaves), never for another texture or between two unordered
        // layouts; a texture taken into use out of the undefined layout.
        let depth = |layout| texture(0xD000, layout, [ACCESS_COMMON; 2]);
        let records = [
            depth([LAYOUT_SHADER_RESOURCE, LAYOUT_UNORDERED_ACCESS]),
            depth([LAYOUT_UNORDERED_ACCESS, LAYOUT_DEPTH_STENCIL_WRITE]),
            depth([LAYOUT_UNORDERED_ACCESS; 2]),
            depth([LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS]),
            depth([LAYOUT_UNORDERED_ACCESS, LAYOUT_UNDEFINED]),
            depth([LAYOUT_SHADER_RESOURCE, LAYOUT_DEPTH_STENCIL_WRITE]),
            texture(0x7000, [LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE], [WRITTEN, READ]),
            TextureRecord { flags: 1, ..texture(0x7001, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET], [ACCESS_NO_ACCESS, ACCESS_COMMON]) },
            texture(0x7002, [LAYOUT_UNDEFINED; 2], [ACCESS_NO_ACCESS; 2]),
        ];
        let seen_here = seen(&[textures(&records)]);
        assert_eq!(
            seen_here.iter().map(|e| e.twin).collect::<Vec<_>>(),
            [Some(true), Some(false), None, None, None, None, None, None, None]
        );
        assert_eq!(
            seen_here.iter().map(|e| e.taken).collect::<Vec<_>>(),
            [
                None,
                None,
                None,
                Some(([LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS], 0)),
                None,
                None,
                None,
                Some(([LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET], 1)),
                None
            ]
        );
        // A call of buffer entries, and one that cannot be read: none
        // (and what was there is gone).
        assert_eq!(seen(&[buffers(&more)]), []);
        let mut seen = vec![entry(1, true, true)];
        classify_with(3, std::ptr::null(), &mut Vec::new(), &mut seen, |_| false);
        assert_eq!(seen, []);
    }

    /// What the host is given of the call's buffer entries today.
    fn base(groups: &[Group]) -> Vec<Tuple> {
        let mut call = Read::default();
        read(groups.len() as u32, groups.as_ptr().cast(), &mut call);
        call.widen();
        call.host_access();
        call.kept.iter().map(|&g| g.into()).collect()
    }

    #[test]
    fn the_full_barrier_is_the_same_on_both_sides() {
        assert_eq!(Tuple::from(FULL), Tuple::FULL);
    }

    #[test]
    fn a_call_of_buffer_entries_is_buffer_only_with_the_hosts_values() {
        let records = [
            buffer([SHADING, SHADING], [WRITTEN, READ]),
            buffer([SHADING, SYNC_EXECUTE_INDIRECT], [WRITTEN, ACCESS_INDIRECT_ARGUMENT]),
            // Dropped: a sync of NONE before, and after.
            buffer([SYNC_NONE, SHADING], [ACCESS_NO_ACCESS, WRITTEN]),
            buffer([SHADING, SYNC_NONE], [WRITTEN, ACCESS_NO_ACCESS]),
            // A pair D3D12 refuses in a global barrier: any access.
            buffer([SHADING, SHADING], [ACCESS_DEPTH_STENCIL_WRITE, READ]),
        ];
        let groups = [buffers(&records[..2]), buffers(&records[2..])];
        let (class, tuples) = class(&groups);
        assert_eq!(class, CallClass::BufferOnly);
        assert_eq!(
            tuples,
            [
                Tuple { sync: [SHADING, SHADING], access: [WRITTEN, READ] },
                Tuple {
                    sync: [SHADING, SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING],
                    access: [WRITTEN, ACCESS_INDIRECT_ARGUMENT | READ]
                },
                Tuple { sync: [SHADING, SHADING], access: [ACCESS_COMMON, ACCESS_COMMON] },
            ]
        );
        assert_eq!(tuples, base(&groups));
    }

    #[test]
    fn the_tuples_are_what_the_host_is_given_for_any_buffer_entries() {
        // Every pair of a few syncs and accesses, also ones outside the
        // title's mappings, in calls of one and of three groups.
        let syncs = [SYNC_NONE, SYNC_ALL, SHADING, SYNC_EXECUTE_INDIRECT, SYNC_COPY, SYNC_COMPUTE_SHADING | SYNC_DEPTH_STENCIL, 0x4000_0000];
        let accesses = [
            ACCESS_COMMON,
            ACCESS_NO_ACCESS,
            WRITTEN,
            READ,
            ACCESS_INDIRECT_ARGUMENT,
            ACCESS_DEPTH_STENCIL_WRITE,
            ACCESS_COPY_DEST | ACCESS_COPY_SOURCE,
            0x4000_0000,
        ];
        let mut records = Vec::new();
        for (i, &before) in syncs.iter().enumerate() {
            for (j, &after) in syncs.iter().enumerate() {
                for k in 0..accesses.len() {
                    records.push(buffer([before, after], [accesses[(i + k) % accesses.len()], accesses[(j * 3 + k) % accesses.len()]]));
                }
            }
        }
        let mut classes = [0; 3];
        for chunk in records.chunks(3) {
            for groups in [vec![buffers(chunk)], chunk.iter().map(|r| buffers(std::slice::from_ref(r))).collect()] {
                let (class, tuples) = class(&groups);
                assert_eq!(tuples, base(&groups));
                let unknown = chunk.iter().any(|r| !Global { sync: r.sync, access: r.access }.known());
                let expected = if unknown {
                    CallClass::Now(NowWhy::Unknown)
                } else if tuples.is_empty() {
                    CallClass::Empty
                } else {
                    CallClass::BufferOnly
                };
                assert_eq!(class, expected);
                classes[match class {
                    CallClass::BufferOnly => 0,
                    CallClass::Empty => 1,
                    CallClass::Now(_) => 2,
                }] += 1;
            }
        }
        assert!(classes.iter().all(|&n| n > 10), "{classes:?}");
    }

    #[test]
    fn a_call_with_nothing_kept_is_empty() {
        let records = [
            buffer([SYNC_NONE, SHADING], [ACCESS_NO_ACCESS, WRITTEN]),
            buffer([SHADING, SYNC_NONE], [WRITTEN, ACCESS_NO_ACCESS]),
        ];
        assert_eq!(class(&[buffers(&records)]), (CallClass::Empty, vec![]));
        assert_eq!(class(&[]), (CallClass::Empty, vec![]));
    }

    #[test]
    fn a_layout_change_goes_now() {
        let records = [texture(0x7000, [LAYOUT_SHADER_RESOURCE, LAYOUT_RENDER_TARGET], [READ, ACCESS_RENDER_TARGET])];
        assert_eq!(class(&[textures(&records)]), (CallClass::Now(NowWhy::Layout), vec![]));
        // With buffer entries: theirs are the tuples.
        let more = [buffer([SHADING, SHADING], [WRITTEN, READ])];
        let groups = [buffers(&more), textures(&records)];
        let (class, tuples) = class(&groups);
        assert_eq!(class, CallClass::Now(NowWhy::Layout));
        assert_eq!(tuples, [Tuple { sync: [SHADING, SHADING], access: [WRITTEN, READ] }]);
        assert_eq!(tuples.len(), 1);
    }

    #[test]
    fn texture_entries_between_equal_layouts_are_told_apart() {
        let same = |records: &[TextureRecord]| class(&[textures(records)]).0 == CallClass::Now(NowWhy::SameLayoutTexture);
        let depth = [LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_DEPTH_STENCIL_WRITE];
        let write = [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_DEPTH_STENCIL_WRITE];
        assert!(same(&[texture(0x7000, depth, write)]));
        // Two title layouts that are one on the host.
        assert!(same(&[texture(0x7000, [LAYOUT_SHADER_RESOURCE, LAYOUT_GENERIC_READ], [READ, READ])]));
        // One entry that changes a layout among them: the call does.
        assert!(!same(&[
            texture(0x7000, depth, write),
            texture(0x7001, [LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_DEPTH_STENCIL_READ], [ACCESS_DEPTH_STENCIL_WRITE, READ]),
        ]));
        // UNDEFINED on either side is a discard, not a wait.
        assert!(!same(&[texture(0x7000, [LAYOUT_UNDEFINED, LAYOUT_UNDEFINED], [ACCESS_NO_ACCESS, ACCESS_NO_ACCESS])]));
        // Unordered access on a side, by layout or by access.
        let unordered = [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS];
        assert!(!same(&[texture(0x7000, unordered, [WRITTEN, WRITTEN])]));
        assert!(!same(&[texture(0x7000, [LAYOUT_COMMON, LAYOUT_COMMON], [READ, WRITTEN])]));
        // A depth texture with unordered access: its unordered layout is
        // the common one on the host, and still it is not the same layout
        // (its twin is copied there).
        assert!(!same(&[texture(0xD000, [LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS], [ACCESS_COMMON, WRITTEN])]));
        assert!(!same(&[texture(0xD000, unordered, [WRITTEN, WRITTEN])]));
    }

    #[test]
    fn what_cannot_be_read_is_unknown_and_a_full_barrier() {
        let full = (CallClass::Now(NowWhy::Unknown), vec![Tuple::FULL]);
        // No groups, or too many.
        let mut tuples = Vec::new();
        assert_eq!(classify_with(3, std::ptr::null(), &mut tuples, &mut Vec::new(), |_| false), full.0);
        assert_eq!(tuples, full.1);
        let records = [buffer([SHADING, SHADING], [WRITTEN, READ])];
        let group = buffers(&records);
        assert_eq!(
            classify_with(MOST_GROUPS + 1, std::ptr::from_ref(&group).cast(), &mut tuples, &mut Vec::new(), |_| false),
            full.0
        );
        assert_eq!(tuples, full.1);
        // A group of an unknown type, of no records, of too many.
        assert_eq!(class(&[Group { kind: 7, ..buffers(&records) }]), full);
        assert_eq!(class(&[Group { count: 0, ..buffers(&records) }]), full);
        assert_eq!(class(&[Group { count: MOST_RECORDS + 1, ..buffers(&records) }]), full);
        assert_eq!(class(&[Group { records: std::ptr::null(), ..buffers(&records) }]), full);
        // A value outside the title's mappings, next to a good entry and
        // to a texture group.
        let odd = [buffer([SHADING, SHADING], [WRITTEN, READ]), buffer([0x4000_0000, SHADING], [WRITTEN, READ])];
        let texture = [texture(0x7000, [LAYOUT_DEPTH_STENCIL_WRITE; 2], [ACCESS_DEPTH_STENCIL_WRITE; 2])];
        let groups = [buffers(&odd), textures(&texture)];
        let (class, tuples) = class(&groups);
        assert_eq!(class, CallClass::Now(NowWhy::Unknown));
        assert_eq!(tuples, [Tuple { sync: [SHADING, SHADING], access: [WRITTEN, READ] }, Tuple::FULL]);
    }

    #[test]
    fn a_copied_call_is_classed_as_the_call_it_copies() {
        let records = [buffer([SHADING, SHADING], [WRITTEN, READ]), buffer([SHADING, SYNC_NONE], [WRITTEN, ACCESS_NO_ACCESS])];
        let groups = [buffers(&records), Group { kind: 7, ..buffers(&records) }, buffers(&records[1..])];
        let mut tuples = Vec::new();
        for groups in [&groups[..1], &groups[..2], &groups[2..], &groups[..0]] {
            let (class, live) = class(groups);
            let owned = own_groups(groups.len() as u32, groups.as_ptr().cast());
            assert_eq!(classify_owned(&owned, &mut tuples), class);
            assert_eq!(tuples, live);
        }
        let owned = own_groups(2, std::ptr::null());
        assert_eq!(classify_owned(&owned, &mut tuples), CallClass::Now(NowWhy::Unknown));
        assert_eq!(tuples, [Tuple::FULL]);
    }

    #[test]
    fn each_kept_buffer_entry_names_its_part_of_its_buffer() {
        let at = |resource: usize, offset: u64, size: u64| BufferRecord { resource, offset, size, ..buffer([SHADING, SHADING], [WRITTEN, READ]) };
        let records = [
            at(0x1000, 0, u64::MAX),
            // Not kept: it names nothing.
            BufferRecord { resource: 0x2000, ..buffer([SHADING, SYNC_NONE], [WRITTEN, ACCESS_NO_ACCESS]) },
            at(0x3000, 16, 32),
            // A value outside the title's mappings: everything.
            BufferRecord { resource: 0x4000, ..buffer([SHADING, 0x4000_0000], [WRITTEN, READ]) },
        ];
        let layouts = [texture(0x7000, [LAYOUT_COMMON, LAYOUT_SHADER_RESOURCE], [ACCESS_COMMON, READ])];
        let groups = [buffers(&records), textures(&layouts), Group { kind: 7, ..buffers(&records) }, buffers(&records[..0])];
        let range = |resource: usize, (offset, size): (u64, u64)| (resource as u64 + offset, size);
        let mut named = vec![(1, 1)];
        named_buffers(groups.len() as u32, groups.as_ptr().cast(), &mut named, range);
        assert_eq!(named, [(0x1000, u64::MAX), (0x3010, 32), (0, u64::MAX), (0, u64::MAX), (0, u64::MAX)]);
        // One for each tuple of the call, whatever the call.
        for groups in [&groups[..], &groups[..1], &groups[1..2], &groups[2..], &groups[..0]] {
            named_buffers(groups.len() as u32, groups.as_ptr().cast(), &mut named, range);
            assert_eq!(named.len(), class(groups).1.len());
        }
        named_buffers(2, std::ptr::null(), &mut named, range);
        assert_eq!(named, [(0, u64::MAX)]);
        named_buffers(MOST_GROUPS + 1, groups.as_ptr().cast(), &mut named, range);
        assert_eq!(named, [(0, u64::MAX)]);
    }

    /// The joined call holds each call's entries, in the title's order, as
    /// the host would get them: the tuples of the joined call are the
    /// calls' tuples one after the other, and its texture entries theirs.
    #[test]
    fn calls_joined_are_one_call_of_all_their_groups_in_order() {
        let a = [buffer([SHADING, SHADING], [WRITTEN, READ]), buffer([SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT], [WRITTEN, ACCESS_INDIRECT_ARGUMENT])];
        let b = [buffer([SYNC_COPY, SHADING], [ACCESS_COPY_DEST, READ])];
        let c = [buffer([SHADING, SYNC_NONE], [WRITTEN, ACCESS_NO_ACCESS])];
        let layouts = [texture(0x7000, [LAYOUT_COMMON, LAYOUT_SHADER_RESOURCE], [ACCESS_COMMON, READ])];
        let calls: [Vec<Group>; 5] = [
            vec![buffers(&a)],
            vec![buffers(&b), buffers(&a[1..])],
            // An empty call, one with an unknown group, one with a layout change.
            vec![buffers(&c)],
            vec![Group { kind: 7, ..buffers(&a) }, buffers(&b)],
            vec![buffers(&b), textures(&layouts), buffers(&a)],
        ];
        let owned: Vec<OwnedGroups> = calls.iter().map(|g| own_groups(g.len() as u32, g.as_ptr().cast())).collect();
        // (As `classify_owned`, without asking a made-up texture what it is.)
        let read = |owned: &OwnedGroups| {
            let groups: Vec<Group> = owned
                .groups
                .iter()
                .map(|&(kind, count, at)| Group { kind, count, records: at.map_or(std::ptr::null(), |at| owned.words[at..].as_ptr().cast()) })
                .collect();
            let (mut tuples, mut seen) = (Vec::new(), Vec::new());
            let class = classify_with(groups.len() as u32, groups.as_ptr().cast(), &mut tuples, &mut seen, |_| false);
            (class, tuples, seen)
        };
        let tuples_of = |owned: &OwnedGroups| {
            let (class, tuples, _) = read(owned);
            (class, tuples)
        };
        for n in 0..=calls.len() {
            let joined = join_groups(&owned[..n].iter().collect::<Vec<_>>()).expect("readable calls");
            let each: Vec<Tuple> = owned[..n].iter().flat_map(|o| tuples_of(o).1).collect();
            let (class, tuples) = tuples_of(&joined);
            assert_eq!(tuples, each, "{n} calls");
            assert_eq!(joined.count as usize, calls[..n].iter().map(Vec::len).sum::<usize>());
            // The joined call is of the most urgent class among them.
            let expected = match n {
                0 => CallClass::Empty,
                1..=3 => CallClass::BufferOnly,
                _ => CallClass::Now(NowWhy::Unknown),
            };
            assert_eq!(class, expected, "{n} calls");
            // Its records are copies: the same bytes, group by group.
            let mut at = 0;
            for call in &owned[..n] {
                for (i, &(kind, count, words)) in call.groups.iter().enumerate() {
                    let (k, c, w) = joined.groups[at + i];
                    assert_eq!((k, c, w.is_some()), (kind, count, words.is_some()));
                    if let (Some(from), Some(to)) = (words, w) {
                        let len = (count as usize * if kind == GROUP_BUFFER { 40 } else { 64 }).div_ceil(8);
                        assert_eq!(call.words[from..from + len], joined.words[to..to + len]);
                    }
                }
                at += call.groups.len();
            }
        }
        // Buffer-only calls with a layout call behind them: a layout call.
        let joined = join_groups(&[&owned[0], &owned[1], &owned[4]]).unwrap();
        assert_eq!(tuples_of(&joined).0, CallClass::Now(NowWhy::Layout));
        assert_eq!(read(&joined).2.iter().map(|e| e.resource).collect::<Vec<_>>(), [0x7000]);
        // A call that could not be read is joined with nothing, and no
        // call holds more groups than the title may pass.
        let unreadable = own_groups(2, std::ptr::null());
        assert!(join_groups(&[&owned[0], &unreadable]).is_none());
        let many: Vec<&OwnedGroups> = std::iter::repeat_n(&owned[1], MOST_GROUPS as usize / 2 + 1).collect();
        assert!(join_groups(&many).is_none());
        assert!(join_groups(&many[1..]).is_some());
    }

    /// D3D12 takes the joined call: sixteen calls of four global barriers
    /// each and a seventeenth, recorded one by one as today and then as
    /// one `Barrier` call of all sixty-eight, between dispatches' places
    /// on a list of the software adapter (or, where that has no enhanced
    /// barriers, the default one) with the debug layer on. It says
    /// nothing of either, the list closes and runs.
    ///
    /// The debug layer is the system's (Graphics Tools) or, where that is
    /// not installed, the one of the Agility runtime in `D3D12\` beside
    /// the test program (the two files `apps/larp` `agility.rs` names;
    /// Windows takes it only in developer mode).
    #[test]
    #[ignore = "requires D3D12 with the debug layer (Graphics Tools) and enhanced barriers"]
    fn the_host_takes_owed_calls_joined_into_one_call() {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        // The values a title's buffer entries become (`host_global`).
        let values: Vec<Global> = [
            Global { sync: [SHADING, SHADING], access: [WRITTEN, READ] },
            Global { sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT], access: [WRITTEN, ACCESS_INDIRECT_ARGUMENT] },
            Global { sync: [SYNC_COPY, SHADING], access: [ACCESS_COPY_DEST, READ] },
            Global { sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING], access: [READ, WRITTEN] },
            Global { sync: [SHADING, SYNC_COPY], access: [WRITTEN, ACCESS_COPY_SOURCE] },
            Global { sync: [SYNC_DEPTH_STENCIL, SHADING], access: [ACCESS_DEPTH_STENCIL_WRITE, READ] },
        ]
        .into_iter()
        .map(host_global)
        .collect();
        let calls: Vec<Vec<Global>> = (0..17).map(|c| (0..4).map(|e| values[(c * 3 + e) % values.len()]).collect()).collect();
        let joined: Vec<Global> = calls.iter().flatten().copied().collect();
        assert_eq!(joined.len(), 68);
        // SAFETY: plain DXGI and D3D12 calls on objects made here.
        unsafe {
            // The debug layer and the devices' maker: the system's, or
            // those of the Agility runtime beside the test program.
            let beside = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("D3D12").join("d3d12SDKLayers.dll")));
            let agility: Option<ID3D12DeviceFactory> = if beside.is_some_and(|layers| layers.exists()) {
                let mut sdk: Option<ID3D12SDKConfiguration1> = None;
                D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut sdk).expect("the runtime's configuration");
                let factory: ID3D12DeviceFactory = sdk
                    .expect("the runtime's configuration")
                    .CreateDeviceFactory(620, windows::core::s!(".\\D3D12\\"))
                    .expect("the Agility runtime in D3D12\\ beside the test program");
                let debug: ID3D12Debug = factory.GetConfigurationInterface(&CLSID_D3D12Debug).expect("the debug layer");
                debug.EnableDebugLayer();
                Some(factory)
            } else {
                let mut debug: Option<ID3D12Debug> = None;
                D3D12GetDebugInterface(&mut debug).expect("the debug layer");
                debug.expect("the debug layer").EnableDebugLayer();
                None
            };
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("a factory");
            let enhanced = |adapter: Option<&windows::core::IUnknown>| -> Option<ID3D12Device> {
                let mut device: Option<ID3D12Device> = None;
                match &agility {
                    Some(agility) => agility.CreateDevice(adapter, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?,
                    None => D3D12CreateDevice(adapter, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?,
                }
                let device = device?;
                let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
                device
                    .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS12, (&raw mut options).cast(), size_of_val(&options) as u32)
                    .ok()?;
                options.EnhancedBarriersSupported.as_bool().then_some(device)
            };
            let warp: Option<windows::core::IUnknown> = factory.EnumWarpAdapter::<IDXGIAdapter>().ok().and_then(|w| w.cast().ok());
            let (device, adapter) = match warp.as_ref().and_then(|w| enhanced(Some(w))) {
                Some(device) => (device, "the software adapter"),
                None => (enhanced(None).expect("an adapter with enhanced barriers"), "the default adapter"),
            };
            let info: ID3D12InfoQueue = device.cast().expect("the debug layer's messages");
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .expect("a queue");
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
            let list: ID3D12GraphicsCommandList7 =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).expect("a list");
            let said = |what: &str| {
                let n = info.GetNumStoredMessages();
                assert!(n == 0 && device.GetDeviceRemovedReason().is_ok(), "{what} on {adapter}: {n} messages");
            };
            info.ClearStoredMessages();
            // Today: each call where the title made it.
            for call in &calls {
                record(&list, call, &[]);
            }
            said("the calls one by one");
            // Regrouped: all of them as one call.
            record(&list, &joined, &[]);
            said("the calls as one");
            list.Close().expect("the list closes");
            said("the close");
            queue.ExecuteCommandLists(&[Some(list.cast().expect("a list"))]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            queue.Signal(&fence, 1).expect("a signal");
            let event = CreateEventW(None, false, false, None).expect("an event");
            fence.SetEventOnCompletion(1, event).expect("an event on the fence");
            assert_eq!(WaitForSingleObject(event, 30_000), WAIT_OBJECT_0, "the list did not run on {adapter}");
            let _ = CloseHandle(event);
            said("the run");
            println!("the joined call of {} global barriers is taken on {adapter}", joined.len());
        }
    }
}

#[cfg(test)]
mod copy_source_layout_tests {
    use super::*;

    #[test]
    fn copy_source_holds_only_compatible_layouts() {
        for layout in [LAYOUT_COMMON, LAYOUT_GENERIC_READ, LAYOUT_COPY_SOURCE, LAYOUT_DIRECT_GENERIC_READ] {
            assert!(holds(layout, ACCESS_COPY_SOURCE), "layout {layout} allows a copy's read");
        }
        for layout in [LAYOUT_RENDER_TARGET, LAYOUT_UNORDERED_ACCESS, LAYOUT_COPY_DEST, LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED] {
            assert!(!holds(layout, ACCESS_COPY_SOURCE), "layout {layout} must be left for a copy's read");
        }
    }

    #[test]
    fn a_subresource_s_layout_follows_the_barriers_that_cover_it() {
        // 4 mips x 3 slices x 1 plane.
        let shape = [4, 3, 1];
        let mip2_slice0 = 2;
        let mip1_slice2 = 1 + 2 * 4;
        let entries = [
            (WHOLE, LAYOUT_SHADER_RESOURCE),
            ([mip2_slice0, 0, 0, 0, 0, 0], LAYOUT_RENDER_TARGET),
            ([1, 2, 1, 2, 0, 1], LAYOUT_UNORDERED_ACCESS),
            ([0, 0, 0, 0, 0, 0], LAYOUT_COPY_SOURCE),
        ];
        assert_eq!(resolve_subresource_layout(shape, LAYOUT_COMMON, entries, mip2_slice0), Some(LAYOUT_RENDER_TARGET));
        assert_eq!(resolve_subresource_layout(shape, LAYOUT_COMMON, entries, mip1_slice2), Some(LAYOUT_UNORDERED_ACCESS));
        assert_eq!(resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 0), Some(LAYOUT_COPY_SOURCE));
        assert_eq!(resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 3), Some(LAYOUT_SHADER_RESOURCE));
        assert_eq!(resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 12), None);
    }
}

/// Tests of the zeros given to pooled textures taken into use. Port of larpcity larp 3f516a15
/// (#6271), GPL-3.0.
#[cfg(test)]
mod zero_tests {
    use super::*;

    /// The clears of a barrier's range: each named subresource once (each
    /// takes its own view slot in [`clear_range`], in this order), for all, one
    /// by index, and a range of mips and slices of an array.
    #[test]
    fn each_subresource_of_a_range_is_cleared_once() {
        let pairs = |(m, s): (std::ops::Range<u32>, std::ops::Range<u32>)| {
            m.flat_map(move |mip| s.clone().map(move |slice| (mip, slice))).collect::<Vec<_>>()
        };
        let all = pairs(clear_ranges(4, 3, [ALL_SUBRESOURCES, 0, 0, 0, 0, 0]));
        assert_eq!(all.len(), 12);
        let mut unique = all.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), 12, "a subresource cleared twice: {all:?}");
        // Subresource 5 of 4 mips: mip 1 of slice 1.
        assert_eq!(pairs(clear_ranges(4, 3, [5, 0, 0, 0, 0, 0])), [(1, 1)]);
        // Mips 1-2 of slices 0-2, and a range cut to the texture's.
        assert_eq!(pairs(clear_ranges(4, 3, [1, 2, 0, 3, 0, 0])), [(1, 0), (1, 1), (1, 2), (2, 0), (2, 1), (2, 2)]);
        assert_eq!(pairs(clear_ranges(4, 3, [3, 5, 2, 9, 0, 0])), [(3, 2)]);
    }

    /// A range's counts may name all that remain: neither runs past its
    /// type nor names nothing.
    #[test]
    fn a_range_of_all_that_remains_is_cut_to_the_texture() {
        assert_eq!(clear_ranges(4, 3, [1, u32::MAX, 2, u32::MAX, 0, 1]), (1..4, 2..3));
    }

    /// A 3-D texture has one slice for the clear: [`clear_range`]'s view of
    /// it takes all its depth slices (`WSize` `u32::MAX`), one mip at a time.
    #[test]
    fn a_three_dimensional_clear_visits_each_mip_once() {
        assert_eq!(clear_ranges(4, 1, [ALL_SUBRESOURCES, 0, 0, 0, 0, 0]), (0..4, 0..1));
    }

    /// Which pooled textures are made with the render target flag added:
    /// those with unordered access and nothing else the flag would change
    /// the clear route for ([`clearable_with`]).
    #[test]
    fn a_pooled_texture_with_unordered_access_alone_is_made_clearable() {
        const TARGET: u32 = 1;
        const DEPTH: u32 = 2;
        const UNORDERED: u32 = 4;
        const DENY_SHADER_RESOURCE: u32 = 8;
        const R11G11B10: u32 = 26;
        const RGBA8_TYPELESS: u32 = 27;
        let any = |_: u32| true;
        assert!(clearable_with(UNORDERED, R11G11B10, 1, any));
        assert!(clearable_with(UNORDERED | DENY_SHADER_RESOURCE, R11G11B10, 1, any));
        // Already a target, or a depth texture: nothing to add.
        assert!(!clearable_with(TARGET | UNORDERED, R11G11B10, 1, any));
        assert!(!clearable_with(DEPTH | UNORDERED, 40, 1, any));
        // No unordered access: it is not copied into either.
        assert!(!clearable_with(0, R11G11B10, 1, any));
        assert!(!clearable_with(TARGET, R11G11B10, 1, any));
        // Several samples, a typeless format, and a format the host does not render to.
        assert!(!clearable_with(UNORDERED, R11G11B10, 4, any));
        assert!(!clearable_with(UNORDERED, RGBA8_TYPELESS, 1, any));
        assert!(!clearable_with(UNORDERED, R11G11B10, 1, |_| false));
        // The host is asked about the texture's own format.
        assert!(clearable_with(UNORDERED, R11G11B10, 1, |format| format == R11G11B10));
        assert!(!clearable_with(UNORDERED, 28, 1, |format| format == R11G11B10));
    }

    /// With the flag a texture the rule takes is given zeros by a clear; a
    /// texture the rule leaves stays on the route it had.
    #[test]
    fn the_flag_the_rule_adds_moves_a_texture_from_the_copy_to_the_clear() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET as TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS as UNORDERED,
        };
        const R11G11B10: u32 = 26;
        const RGBA8_TYPELESS: u32 = 27;
        let layout = [LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS];
        assert!(clearable_with(4, R11G11B10, 1, |_| true));
        assert_eq!(taken(layout, 1, UNORDERED, R11G11B10, 1), Some(Taken::Copied));
        assert_eq!(taken(layout, 1, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Cleared));
        assert!(!clearable_with(4, RGBA8_TYPELESS, 1, |_| true));
        assert_eq!(taken(layout, 1, UNORDERED, RGBA8_TYPELESS, 1), Some(Taken::Copied));
    }

    /// Which entries give a pooled texture zeros, and how: those that
    /// discard it into a layout its shaders read it in, or read and write
    /// it in. The others are told apart for the count.
    #[test]
    fn a_pooled_texture_discarded_for_shaders_is_given_zeros() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL as DEPTH, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET as TARGET,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS as UNORDERED, D3D12_RESOURCE_FLAG_NONE as NONE,
        };
        const R11G11B10: u32 = 26;
        const RGBA8_TYPELESS: u32 = 27;
        let u = LAYOUT_UNDEFINED;
        for to in [
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_DIRECT_UNORDERED_ACCESS,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_COPY_SOURCE,
            LAYOUT_DIRECT_GENERIC_READ,
        ] {
            let taken = |flags, made, format, samples| taken([u, to], flags, made, format, samples);
            assert_eq!(taken(1, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Cleared), "layout {to}");
            assert_eq!(taken(1, UNORDERED, R11G11B10, 1), Some(Taken::Copied), "layout {to}");
            assert_eq!(taken(1, UNORDERED, RGBA8_TYPELESS, 1), Some(Taken::Copied), "layout {to}");
            assert_eq!(taken(1, TARGET | UNORDERED, RGBA8_TYPELESS, 1), Some(Taken::Other), "layout {to}");
            assert_eq!(taken(0, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Kept), "layout {to}");
            assert_eq!(taken(1, TARGET, R11G11B10, 4), Some(Taken::Samples), "layout {to}");
            assert_eq!(taken(1, DEPTH, 40, 1), Some(Taken::Other), "layout {to}");
            assert_eq!(taken(1, NONE, R11G11B10, 1), Some(Taken::Other), "layout {to}");
        }
        for to in [LAYOUT_RENDER_TARGET, LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_COPY_DEST, LAYOUT_RESOLVE_DEST] {
            assert_eq!(taken([u, to], 1, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Written), "layout {to}");
        }
        // Not taken into use: it was before, or is let go.
        assert_eq!(taken([LAYOUT_RENDER_TARGET, LAYOUT_UNORDERED_ACCESS], 1, TARGET, R11G11B10, 1), None);
        assert_eq!(taken([LAYOUT_SHADER_RESOURCE, u], 1, TARGET, R11G11B10, 1), None);
        // The host's own constants for the clear's barriers (D3D12's).
        assert_eq!((SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET), (0x40, 0x8));
    }


    fn tex(resource: usize, sub: u32, from: u32, to: u32, flags: u32) -> Texture {
        Texture {
            sync: [from, to],
            access: [from, to],
            layout: [from, to],
            resource: resource as *mut core::ffi::c_void,
            sub: [sub, 0, 0, 0, 0, 0],
            flags,
        }
    }

    /// [`tex`] with a whole subresource range of its own.
    fn ranged(resource: usize, sub: [u32; 6], from: u32, to: u32, flags: u32) -> Texture {
        Texture {
            sync: [from, to],
            access: [from, to],
            layout: [from, to],
            resource: resource as *mut core::ffi::c_void,
            sub,
            flags,
        }
    }

    /// Runs [`zeroed_batch`] on a fresh scratch and hands out copies of its
    /// three outputs, so the assertions read typed values.
    fn batch(textures: &[Texture], zeroed: &[usize]) -> (Vec<Texture>, Vec<Texture>, Vec<usize>) {
        let mut scratch = BatchScratch::new();
        zeroed_batch(textures, zeroed, &mut scratch);
        (scratch.first.clone(), scratch.then.clone(), scratch.cleared.clone())
    }

    /// A resource named again after its discard-into-read entry: cleared
    /// once in RENDER_TARGET, the intermediate entries dropped (they would
    /// transition it out of RENDER_TARGET, from a layout it is not in),
    /// and restored straight to the layout its last entry names.
    /// Unrelated entries pass through untouched; a different subresource
    /// range of the same resource never collapses.
    #[test]
    fn a_resource_named_twice_is_cleared_once_and_restored_to_its_final_layout() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, 4, 0),
            tex(0x1000, 0, LAYOUT_COPY_SOURCE, LAYOUT_GENERIC_READ, 0),
            tex(0x1000, 1, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, [0], "one clear, at the picked entry");
        assert_eq!(first.len(), 3, "both later same-range entries dropped, the rest kept");
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[0].access[1], ACCESS_RENDER_TARGET);
        assert_eq!(first[0].sync[1], SYNC_RENDER_TARGET);
        assert_eq!(first[1].resource as usize, 0x2000, "the unrelated entry passes through");
        assert_eq!(first[1].layout, textures[2].layout);
        assert_eq!(first[2].sub, textures[4].sub, "another subresource range is not collapsed");
        assert_eq!(first[2].layout, textures[4].layout);
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ], "restored to the final layout");
        assert_eq!(then[0].sync[1], textures[3].sync[1]);
        assert_eq!(then[0].access[1], textures[3].access[1]);
    }

    /// The common case is unchanged: a picked entry named nowhere else is
    /// retargeted, cleared, and restored to its own layout.
    #[test]
    fn a_resource_named_once_keeps_its_whole_batch() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, [0]);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[1].layout, textures[1].layout);
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE]);
    }

    /// The overlap predicate: the whole meets every range; two singles meet
    /// only at the same index; a single meets a range without the mip count;
    /// two ranges meet where their mip and slice spans cross.
    #[test]
    fn ranges_overlap_is_whole_and_index_and_span() {
        let whole = WHOLE;
        let s0 = [0, 0, 0, 0, 0, 0];
        let s1 = [1, 0, 0, 0, 0, 0];
        let r12 = [1, 2, 0, 2, 0, 1];
        assert!(ranges_overlap(whole, s1));
        assert!(ranges_overlap(s1, whole));
        assert!(!ranges_overlap(s0, s1), "two different singles are different subresources");
        assert!(ranges_overlap([0, 0, 0, 1, 0, 1], s0), "singles of one index meet whatever the rest of their arrays carry");
        assert!(!ranges_overlap(s0, [1, 0, 0, 1, 0, 1]), "singles of distinct indices do not meet");
        assert!(ranges_overlap(s1, s1));
        assert!(ranges_overlap(s1, r12), "a single cannot be placed against a range without the mip count");
        assert!(ranges_overlap(r12, [2, 2, 1, 2, 0, 1]), "mips 1-2 slices 0-1 meet mips 2-3 slices 1-2");
        assert!(!ranges_overlap(r12, [3, 1, 2, 1, 0, 1]), "mips 1-2 slices 0-1 meet neither mip 3 slice 2");
        assert!(ranges_overlap(r12, r12));
    }

    /// A whole range picked, named again later by a single subresource: the
    /// ranges overlap without being equal, so the batch stays as the title
    /// stated it — no clear, no rewrite, no restore ([`zeroed_batch`]).
    #[test]
    fn an_overlapping_later_range_leaves_the_batch_as_the_title_stated() {
        let textures = [
            ranged(0x1000, WHOLE, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty(), "the overlap leaves no clear");
        assert!(then.is_empty(), "the overlap leaves no restore");
        assert_eq!(first.len(), 3);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout, "the batch is as the title stated it");
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    /// Two ranges of one resource that cross — mips 1-2 of slices 0-1 and
    /// mips 2-3 of slices 1-2 meet at mip 2, slice 1 — leave the batch as
    /// the title stated it; ranges that do not cross still collapse into
    /// the picked entry.
    #[test]
    fn crossing_ranges_leave_the_batch_and_disjoint_ones_collapse() {
        let crossing = [2, 2, 1, 2, 0, 1];
        let apart = [3, 1, 2, 1, 0, 1];
        let picked = [1, 2, 0, 2, 0, 1];
        let textures = [
            ranged(0x1000, picked, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, crossing, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty(), "the crossing leaves no clear");
        assert!(then.is_empty(), "the crossing leaves no restore");
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, textures[0].layout);
        assert_eq!(first[1].layout, textures[1].layout);
        let textures = [
            ranged(0x1000, picked, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, apart, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
            ranged(0x1000, picked, LAYOUT_COPY_SOURCE, LAYOUT_GENERIC_READ, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, vec![0], "the disjoint range does not leave the batch");
        assert_eq!(first.len(), 2, "the equal later entry dropped, the disjoint one kept");
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[1].sub, apart, "the disjoint range passes through");
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ]);
    }

    /// A single subresource against a later range of mips and slices: the
    /// index cannot be placed against the range without the texture's mip
    /// count, so it is taken to meet it and the batch stays as stated.
    #[test]
    fn a_single_subresource_against_a_later_range_is_taken_to_meet_it() {
        let textures = [
            tex(0x1000, 5, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, [1, 2, 0, 2, 0, 1], LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty());
        assert!(then.is_empty());
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, textures[0].layout);
        assert_eq!(first[1].layout, textures[1].layout);
    }

    /// The single form names one index and ignores the rest of its array
    /// ([`subresource_in_range`]), so two singles of one resource with
    /// different arrays but the same index meet: the pick is not injected,
    /// the batch stands as the title stated it — no clear, no restore, and
    /// the later entry's shader-read-to-copy-source stands against the
    /// layout the resource is actually in ([`zeroed_batch`]).
    #[test]
    fn two_singles_of_one_index_leave_the_batch_as_the_title_stated() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, [0, 0, 0, 1, 0, 1], LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty(), "the same-index single leaves no clear");
        assert!(then.is_empty(), "the same-index single leaves no restore");
        assert_eq!(first.len(), 2);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout, "the batch is as the title stated it");
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    /// The boundary: singles of distinct indices are different
    /// subresources, so the pick still collapses — index 0 cleared in
    /// RENDER_TARGET and restored to its own layout, index 1's entry
    /// passing through as stated ([`zeroed_batch`]).
    #[test]
    fn singles_of_distinct_indices_still_collapse() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, [1, 0, 0, 1, 0, 1], LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, [0], "distinct indices do not meet: the pick stands");
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[1].layout, textures[1].layout);
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE]);
    }

    /// Both overlapping entries picked: a whole range and a single
    /// subresource of one resource, both discarded into a read layout.
    /// The first sees the later overlap and the second sees the earlier
    /// one, so neither is injected — no clear, no restore, and every
    /// barrier stands as the title stated it ([`zeroed_batch`]).
    #[test]
    fn both_overlapping_entries_in_the_set_leave_the_batch_as_the_title_stated() {
        let textures = [
            ranged(0x1000, WHOLE, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
        ];
        let (first, then, cleared) = batch(&textures, &[0, 1]);
        assert!(cleared.is_empty(), "the overlap leaves no clear");
        assert!(then.is_empty(), "the overlap leaves no restore");
        assert_eq!(first.len(), 2);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout, "the batch is as the title stated it");
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    /// A picked entry whose overlapping range comes first and is no
    /// candidate itself: the symmetric check still sees it, so the batch
    /// stays as the title stated it.
    #[test]
    fn an_overlapping_earlier_range_leaves_the_batch_as_the_title_stated() {
        let textures = [
            ranged(0x1000, WHOLE, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
        ];
        let (first, then, cleared) = batch(&textures, &[1]);
        assert!(cleared.is_empty(), "the earlier overlap leaves no clear");
        assert!(then.is_empty(), "the earlier overlap leaves no restore");
        assert_eq!(first.len(), 2);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout, "the batch is as the title stated it");
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    /// When the clears' view slots cannot be reserved, the injection drops:
    /// the title's own batch stands with nothing cleared and nothing
    /// restored, never a transition through RENDER_TARGET as though the
    /// clear had happened ([`zero_plan`]). Nothing to reserve: the
    /// injection stands without a reservation.
    #[test]
    fn a_failed_view_reserve_leaves_the_batch_as_the_title_stated() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
        ];
        let mut scratch = BatchScratch::new();
        assert!(
            zero_plan(&textures, &[0], 16, |_| Err(()), &mut scratch).is_none(),
            "the reserve failure drops the injection"
        );
        assert!(zero_plan(&textures, &[0], 16, |_| Ok(()), &mut scratch).is_some());
        assert_eq!(scratch.cleared, vec![0]);
        assert_eq!(scratch.then.len(), 1);
        assert_eq!(scratch.first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        let calls = std::cell::Cell::new(0);
        zero_plan(&textures, &[0], 0, |_| {
            calls.set(calls.get() + 1);
            Ok(())
        }, &mut scratch)
        .unwrap();
        assert_eq!(calls.get(), 0, "nothing to reserve: no reservation is made");
    }

    /// A failed plan after a planned one carries no stale state: the failure
    /// empties the scratch's clears and restores, so the caller's "nothing
    /// cleared, nothing restored" does not pick up the last call's
    /// ([`zero_plan`]). Without that emptying the next call would clear the
    /// last call's picks a second time and record its restores.
    #[test]
    fn a_failed_plan_after_a_planned_one_carries_no_stale_state() {
        let planned = [tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1)];
        let failed = [tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0)];
        let mut scratch = BatchScratch::new();
        assert!(zero_plan(&planned, &[0], 0, |_| Ok(()), &mut scratch).is_some());
        assert_eq!(scratch.cleared, vec![0], "the planned call clears its pick");
        assert!(zero_plan(&failed, &[0], 16, |_| Err(()), &mut scratch).is_none());
        assert!(scratch.cleared.is_empty(), "the failure leaves no clear behind");
        assert!(scratch.then.is_empty(), "the failure leaves no restore behind");
        assert!(scratch.first.is_empty(), "the failure leaves no rewritten entries behind");
    }

    /// A call that takes a texture into use and lets it go again may take
    /// another of the same memory into use behind it: the first is given no
    /// zeros, which would land in the second.
    #[test]
    fn a_texture_the_call_lets_go_again_is_given_no_zeros() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
        ];
        let (first, then, cleared) = batch(&textures, &[0, 2]);
        assert_eq!(cleared, [2]);
        assert_eq!(first.iter().map(|t| t.layout).collect::<Vec<_>>(), [
            [LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE],
            [LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED],
            [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET],
        ]);
        assert_eq!(then.iter().map(|t| t.resource as usize).collect::<Vec<_>>(), [0x2000]);
        let (there, back) = copied_batch(&textures, &[0, 2]);
        assert_eq!(there.iter().map(|t| t.resource as usize).collect::<Vec<_>>(), [0x2000]);
        assert_eq!(back.len(), 1);
    }

    /// The copies' barriers leave from and return to where the title's
    /// chain of the texture ends, once for a texture named twice, and wait
    /// for all work ahead; a range that overlaps another gets none.
    #[test]
    fn zeros_are_copied_in_behind_the_titles_batch() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
            tex(0x1000, 0, LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
            ranged(0x2000, WHOLE, LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ, 0),
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_GENERIC_READ, 1),
        ];
        let (there, back) = copied_batch(&textures, &[0, 2, 4]);
        assert_eq!((there.len(), back.len()), (1, 1));
        let (there, back) = (there[0], back[0]);
        assert_eq!((there.resource as usize, back.resource as usize), (0x1000, 0x1000));
        assert_eq!((there.layout, back.layout), ([LAYOUT_GENERIC_READ, LAYOUT_COPY_DEST], [LAYOUT_COPY_DEST, LAYOUT_GENERIC_READ]));
        assert_eq!((there.sync, back.sync), ([SYNC_ALL, SYNC_COPY], [SYNC_COPY, textures[4].sync[1]]));
        assert_eq!((there.access[1], back.access), (ACCESS_COPY_DEST, [ACCESS_COPY_DEST, textures[4].access[1]]));
        assert_eq!((there.flags, back.flags), (0, 0), "the zeros are not discarded");
    }

    /// Zeros wait for the memory's last use where the title's entry waits
    /// for nothing; a wait the title states stays as it is.
    #[test]
    fn zeros_wait_for_what_used_the_memory_before() {
        let mut entry = tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1);
        for (stated, waits) in [(SYNC_NONE, SYNC_ALL), (SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING)] {
            entry.sync = [stated, SYNC_COMPUTE_SHADING];
            entry.access[0] = ACCESS_NO_ACCESS;
            wait_for_the_memory(&mut entry);
            assert_eq!((entry.sync, entry.access[0]), ([waits, SYNC_COMPUTE_SHADING], ACCESS_NO_ACCESS));
        }
    }

    /// `LARP_ZERO_SYNC`: where the title's chain ends waiting for nothing
    /// after, the barrier behind the layer's zeros waits for everything; with
    /// the switch off it is build 49's.
    #[test]
    fn the_restore_behind_zeros_waits_for_everything_with_its_switch() {
        use crate::pixguards::{Guards, with};
        let mut entry = tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_GENERIC_READ, 1);
        entry.sync = [SYNC_NONE, SYNC_NONE];
        entry.access = [ACCESS_NO_ACCESS, ACCESS_NO_ACCESS];
        let stated = [entry, tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1)];
        let (_, then, _) = batch(&stated, &[0, 1]);
        assert_eq!(then[0].sync, [SYNC_RENDER_TARGET, SYNC_NONE]);
        let (_, back) = copied_batch(&stated, &[0, 1]);
        assert_eq!(back[0].sync, [SYNC_COPY, SYNC_NONE]);
        with(Guards { zero_sync: true, ..Guards::DEFAULT }, || {
            let (first, then, cleared) = batch(&stated, &[0, 1]);
            assert_eq!(cleared, [0, 1]);
            assert_eq!((then[0].sync, then[0].access), ([SYNC_RENDER_TARGET, SYNC_ALL], [ACCESS_RENDER_TARGET, ACCESS_NO_ACCESS]));
            assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ]);
            // A wait the title states, and the title's own batch, stay.
            assert_eq!(then[1].sync, [SYNC_RENDER_TARGET, stated[1].sync[1]]);
            assert_eq!(first[0].sync[0], SYNC_NONE);
            let (there, back) = copied_batch(&stated, &[0, 1]);
            assert_eq!((back[0].sync, back[0].access), ([SYNC_COPY, SYNC_ALL], [ACCESS_COPY_DEST, ACCESS_NO_ACCESS]));
            assert_eq!(there[0].sync, [SYNC_ALL, SYNC_COPY]);
            assert_eq!(back[1].sync, [SYNC_COPY, stated[1].sync[1]]);
        });
    }

    /// `LARP_ZERO_SPLIT`: a texture whose entries are part of a split
    /// barrier is given no zeros and its entries stand as stated; another
    /// texture of the call still is.
    #[test]
    fn no_zeros_across_a_split_barrier_with_its_switch() {
        use crate::pixguards::{Guards, SYNC_SPLIT, with};
        let mut split = tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_GENERIC_READ, 1);
        split.sync[1] = SYNC_SPLIT;
        let stated = [split, tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1)];
        // Build 49: both picked.
        assert_eq!(batch(&stated, &[0, 1]).2, [0, 1]);
        assert_eq!(copied_batch(&stated, &[0, 1]).0.len(), 2);
        with(Guards { zero_split: true, ..Guards::DEFAULT }, || {
            let (first, then, cleared) = batch(&stated, &[0, 1]);
            assert_eq!(cleared, [1]);
            assert_eq!((first[0].layout, first[0].sync), (stated[0].layout, stated[0].sync));
            assert_eq!(then.iter().map(|t| t.resource as usize).collect::<Vec<_>>(), [0x2000]);
            let (there, back) = copied_batch(&stated, &[0, 1]);
            assert_eq!(there.iter().map(|t| t.resource as usize).collect::<Vec<_>>(), [0x2000]);
            assert_eq!(back.len(), 1);
        });
    }

    /// `LARP_COMPUTE_WRITTEN`: the compute queue's unordered access (26)
    /// and copy destination (29) are layouts the title writes in. A pooled
    /// texture discarded into 29 is left as it is, as one discarded into
    /// the direct queue's (23) is; one into 26 gets zeros either way, as
    /// its shaders may read what they did not write.
    #[test]
    fn compute_queue_write_layouts_count_as_written_with_their_switch() {
        use crate::pixguards::{Guards, with};
        use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS};
        let (target, shaders) = (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        // DXGI_FORMAT_R11G11B10_FLOAT.
        let format = 26;
        assert!(!written_layout(26) && !written_layout(29));
        assert_eq!(taken([LAYOUT_UNDEFINED, 29], 1, target, format, 1), Some(Taken::Cleared));
        with(Guards { compute_written: true, ..Guards::DEFAULT }, || {
            assert!(written_layout(26) && written_layout(29) && written_layout(23));
            assert!(!written_layout(25) && !written_layout(27) && !written_layout(28));
            assert_eq!(taken([LAYOUT_UNDEFINED, 29], 1, target, format, 1), Some(Taken::Written));
            assert_eq!(taken([LAYOUT_UNDEFINED, 23], 1, target, format, 1), Some(Taken::Written));
            assert_eq!(taken([LAYOUT_UNDEFINED, 26], 1, target, format, 1), Some(Taken::Cleared));
            assert_eq!(taken([LAYOUT_UNDEFINED, 26], 1, shaders, format, 1), Some(Taken::Copied));
        });
    }

    /// The boxes of a subresource cover each row of each slice once, none
    /// taking more than the buffer of zeros holds.
    #[test]
    fn boxes_of_zeros_cover_a_subresource_once() {
        // 3840x2160 and 160x90x128 of 8 bytes a texel, one row past a
        // buffer, slices larger than it, and a single texel.
        for (height, depth, pitch) in [(2160, 1, 30720), (90, 128, 1280), (1025, 1, 8192), (1100, 3, 8192), (1, 1, 256)] {
            let mut seen = vec![0u8; (height * depth) as usize];
            for [y, z, rows, slices] in zero_boxes(height, depth, pitch) {
                assert!(u64::from(rows) * u64::from(slices) * u64::from(pitch) <= ZERO_TEXELS);
                for z in z..z + slices {
                    for y in y..y + rows {
                        seen[(z * height + y) as usize] += 1;
                    }
                }
            }
            assert!(seen.iter().all(|&n| n == 1), "{height} rows, {depth} slices of {pitch} bytes a row");
        }
        assert_eq!(zero_boxes(2160, 1, 30720).count(), 8);
        assert_eq!(zero_boxes(90, 128, 1280).count(), 2);
    }

    /// Every texture dimension the allocator places a render target in has
    /// a view kind, so no pooled target's clear is silently skipped; a
    /// buffer is no render target.
    #[test]
    fn every_texture_dimension_has_a_render_target_view_kind() {
        use windows::Win32::Graphics::Direct3D12::*;
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE1D, false), Some(RtvKind::Texture1D));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE1D, true), Some(RtvKind::Texture1DArray));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE2D, false), Some(RtvKind::Texture2D));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE2D, true), Some(RtvKind::Texture2DArray));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE3D, true), Some(RtvKind::Texture3D));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_BUFFER, false), None);
    }
}
