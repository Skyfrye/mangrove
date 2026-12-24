//! Streamed mip levels held on the card only, under handles.
//!
//! The title's mip streaming kept the address of a range of its memory in a
//! texture's memory field (+0x18) and in a job entry, read the levels' bytes
//! into that range and made its views at the address. Its functions that did
//! so are replaced whole (`apps/larp` `mips.rs`) and ask this module for a
//! handle where they asked the pager for a range: the levels' bytes pass
//! through a buffer of this module's for the time of their read, are detiled
//! into upload memory and copied into a host texture, and the title's views
//! of the texture are host views of the handle's texture.
//!
//! A mip handle is one range of the title's: a level set the title loads whole
//! into a range of its own ([`Kind::Whole`]: one handle per load), or a
//! texture's in-place memory from its first in-place residency to its
//! release ([`Kind::InPlace`]: the handle stays while the level set changes
//! under it, [`set_levels`]). A piece of a range is named by its offset from
//! the value the title's memory field held for the range; nothing is added
//! to a handle.
//!
//! Every function here may be called on any thread and takes no lock of the
//! title's; none calls into the title. The title's mip functions call them
//! on the stream tick's thread under `g_tex_mip_lock`, the view writers on
//! whatever thread makes or views a texture.
//!
//! **Handles.** Bit 62 ([`HANDLE`]), a generation of 16 bits and an index of
//! 24 bits (bits 24-39 and 0-23); the bits between are 0, as a view's
//! record carries the 40 below them where a placed view has its address
//! (`crate::descriptor` `MIP`). An index goes back to the end of a queue at
//! its handle's release and its generation moves on (never to 0), so a
//! handle used after its release names no record (counted), and generation
//! 0 names none ever: a value of another shape is recorded so.
//!
//! **Changes.** A handle's level set changes only through a change: the
//! hand-out's (the levels from `first`), or one [`set_levels`] opens. Each
//! has a host texture of its own (`crate::texevents::Hosted`, made by the
//! first that needs it) of the levels from its first on, and the new levels
//! (those the handle did not hold before it: all of a hand-out's). A read
//! of the change ([`read_into`]) gets a buffer of the read's size; when all
//! its bytes have landed, the levels of the change whose bytes lie whole in
//! it (by the class layout's offsets, slice after slice) are detiled into
//! upload memory and their uploads into the change's texture queued, on the
//! thread that landed the last bytes. A change is complete when it was
//! [`issued`] and all its buffers are detiled, and the changes of a handle
//! complete in the order they were opened (the first waits for none; a
//! later one for the one before): at completion the levels it keeps are
//! copied on the card from the texture the handle shows (the one before
//! it), its texture becomes the handle's (the registry's entry at the
//! handle, `crate::texevents::handle_shows`), and the slots showing the
//! handle are made again at the next drain, after its copies.
//!
//! A texture per change, where the console mapped pages into one range: a
//! host texture whose levels come and go in place would be a reserved
//! (tiled) one, which Direct3D 12 guarantees at this layer's floor only for
//! a single 2D texture (an array or cube with a full chain needs tier 4, a
//! volume tier 3; vkd3d-proton refuses the same). One path serves every
//! kind. The bytes are detiled on the CPU: detiling on the card would save
//! the CPU's second pass over them, not the buffer.
//!
//! **Completion.** A buffer's bytes land in pieces (a read is cut into
//! requests that finish on several workers in any order): each request
//! that names memory in a buffer says so when it ends ([`landed`], with the
//! bytes of its destination), and the buffer is complete when every byte of
//! it has landed. A byte two requests bring (requests that overlap, or one
//! said twice) counts once, and is said: the sizes said adding up to the
//! buffer's is no completion, as bytes no request has written yet would be
//! detiled. The storage queue writes a request's status entry after that
//! call, so a change is complete, and its copies queued, before the title's
//! poll can see its reads done.
//!
//! **Order.** The uploads, card copies and exchanges are one list in the
//! order they were queued (`Host::texture_send`, ahead of the submission's
//! lists): a change's uploads come before its completion, which comes after
//! the completion of the change before it, so a card copy follows its
//! source's uploads. Until the drain that sends a new texture's copies, a
//! making of a slot showing the handle finds the texture before it
//! (`crate::texevents::handle_shows`), whose copies are ahead of every list
//! sent since; a slot made again is held on its old texture until the
//! new one's copies run before every list that can read it
//! (`crate::texevents::hold`).
//!
//! **Locks.** One lock over the handles and their buffers, taken before the
//! registry's and the upload queue's, never under either. The detiling runs
//! with no lock; what it made is queued under the handles' lock, with the
//! completion that may follow.
//!
//! **Release.** The record goes, and the entry with it
//! (`crate::texevents::handle_released`): the slots showing its texture keep
//! it until their lists have finished (`crate::texevents::linger`), and the
//! texture is retired when no list, slot or queued copy holds it
//! (`crate::host::retire`). Buffers of a released handle are kept until
//! their bytes have landed, and dropped then.
//!
//! A buffer's memory is not dropped with the buffer: what holds it is the
//! buffer (until every byte has landed) and each storage request that names
//! memory in it, from the request's enqueue, where its destination is asked
//! ([`destination`], a [`Hold`]), to its end ([`landed`], or the request
//! dropped unrun). It is freed with the last of them, so a request still to
//! start or still writing never writes memory that is gone, whatever the
//! bytes said landed; and while a request holds it no other buffer is made
//! at its address, so a request's end names its own buffer.
//!
//! **Kept textures.** A mip handle's texture is named by its content
//! ([`Name`]): the hash of its mip file's path (the file record's +36), the
//! texinfo's index in that file, and the first title level it holds; what
//! names the bytes of a level set for the whole run.
//! Not the file's index or the texinfo's address (reused
//! after an unregister), not the texture's key alone (two files may hold
//! it). The name has no kind: a level's texels on the card are the same
//! whichever read brought them, whole or in place, shifted or not (the
//! host texture of a description and first level is one shape,
//! `crate::texevents::handle_shape`; the kind and `shifted` change only
//! where the read's bytes lie, which the detiling undoes). That is a
//! premise, checked by `LARP_KEPT_CHECK` ([`kept_check`]).
//!
//! The store ([`Store`], under the handles' lock) indexes every complete
//! such texture on the card by its name, with its users: the handles that
//! show it and the open changes that took it. A texture enters it when a
//! change that made it completes with every piece of its levels in it (its
//! own reads and the card copies of the levels it keeps, from a texture
//! that was whole too); one of a name whose texture a handle shows already
//! is shown, not indexed, and retired as before. A texture whose users are
//! gone is kept (the kept side): where it was retired before, at its
//! handle's release and when a completed change puts another texture in
//! its place. One the host never made is not kept; one the title's CPU
//! reads (`cpu_read`) is never named. Loaded handles have no name.
//!
//! Where a change is opened ([`hand_out`], [`set_levels`]) the store is
//! asked for the name at the change's first level. Found (shown, or kept:
//! the kept one goes back to the shown side), the change takes that
//! texture as a user: no buffer, no read, no detiling, no upload, no card
//! copy, and it is complete when it is [`issued`] (in its turn among the
//! handle's changes, as a drop in place is). The front end asks
//! ([`wants_reads`]) and makes no storage read for such a change; the
//! job's stamp, lists and the pool's count stay the title's. Not found, the
//! change is as before.
//!
//! The order that makes a found texture safe to show: a texture is in the
//! store only once the change that made it completed, and that change
//! queued every op that writes the texture (its uploads, the card copies
//! into it) before its own exchange, under the queue's lock; nothing writes
//! a texture after that. The found change's exchange is queued after them,
//! so the drain sends the texture's copies (if they are still queued: a
//! texture shown, or kept, before its first drain) ahead of the exchange
//! and of the slots it makes again; the texture's `sent` is its first
//! drain's, kept (`crate::texevents::Hosted::set_sent`), so a slot made
//! to show a texture drained long ago is not held, and one drained in the
//! same submission is held until that submission's lists are behind it, as
//! any new texture. A texture shown by two handles is two registry entries
//! of one `Hosted` (`crate::texevents::handle_shows`): the `Arc` is the
//! card resource and its drain state, shared; what is per entry (its
//! slots, their holds and lingers) is the registry's, by handle.
//!
//! **The limit.** The kept textures are a cache of the card's budget
//! (`crate::cardmem`): they may hold what the target leaves. While the
//! card's use is far under the target nothing is dropped, and the host
//! textures' heaps grow as they fill (`crate::texheap`). Near it they stop
//! growing, and the kept side is dropped least recently kept first until
//! the heaps' free space is the budget's reserve and what the use is past
//! the target less the reserve: `free >= use + reserve - target`, so that
//! what is in use and not free space fits under the target with the
//! reserve, which the next textures take. With the use past the target
//! from other pools that asks for more free space than the reserve, down
//! to nothing kept: a heap all of whose textures went is given back to the
//! system by the allocator. The measure is the heaps' free space and not
//! the system's figure alone, because a dropped texture's piece goes back
//! to its heap and the heap stays while a texture is in it: the memory in
//! use does not fall at once, and dropping while it is above a limit
//! emptied the store (in a driven run with a limit of 15 GB, 3.4 GB of kept
//! textures went in six seconds with the use unchanged, and nothing was
//! kept after). Looked
//! at once a frame, where a texture is kept or a submission is sent
//! ([`submission`]); the bytes dropped count as free until their textures
//! can have gone. Nothing a user holds is dropped. The title's pool count never holds a kept texture: the release
//! counts as before.
//!
//! **Loaded handles.** A third kind beside the two above: a loaded
//! texture's (one whose place constructor is `tex_init_loaded_q`, replaced
//! whole in the front end), from its place to its release. Its bytes come
//! with its resource's physical chunk, read into the arena before the place,
//! so the handle is handed out with them ([`hand_out_loaded`]): they are
//! detiled there, on the placing thread, by the full layout of the
//! description, its upload queued with the handle's exchange, and the handle
//! is complete at once and never changes its level set (the mip handles'
//! calls refuse it, counted). Its views are the handle's as for the other
//! kinds. Its texture rests in the shader-read and copy-source states
//! (`crate::texevents::Hosted::for_loaded`): a view and a copy out of it
//! both read it there with no move.
//!
//! The handle lives while the texture's memory field or a resource object
//! of the layer's names it: the field by the front end's word
//! ([`field_names`]: once `tex_create_d3d_resource` returned, and at the
//! replaced `tex_release`), an object from its making at the handle
//! ([`object_asked`], `crate::resource` `at_handle`: its texture is the
//! handle's, which a list moves for a use its resting state does not hold
//! and back before it closes, `HostList::own_use`) to its last Release
//! ([`object_gone`]). One that nothing names when the field is first said
//! is released there, counted.
//!
//! A CPU reader's image of a level ([`level_image`]) is made when it
//! asks, since which textures are read is known only then: from the
//! upload memory while the upload has not gone to the queue, else by a copy
//! on the card into a read-back buffer that the asking thread waits for. A
//! texture with an object is refused there (said): its state between lists
//! is the title's lists' to change.
//!
//! The arena pages that hold nothing but loaded textures' bytes are given
//! up at the end of the place ([`placed_pages`], `crate::streamed::placed`):
//! the ranges handed out on the placing thread are noted until then.
//!
//! **Premises.** What the design takes from the title and could be wrong is
//! counted and said once per kind in every build, with the counts in the
//! periodic line ([`line`]): a handle not known, or used after its release;
//! a view or object of another description than the handle's; bytes
//! landing past a buffer, at a handle, or twice in a buffer (requests that
//! overlap); a buffer never completed (a view naming levels whose
//! reads have not landed, a release with reads still to land, a read that
//! failed); a level's place in the layout disagreeing with a read's or a
//! loaded texture's bytes or size; a read with no change open; a handle of
//! one kind used as the other; an object at a loaded handle in a layout
//! that writes, or mapped; a texture view or object in a resource's chunk
//! of the streaming arena;
//! a CPU reader's texture with an object; a level not read back; pages the
//! system would not take back; of the kept textures: a mip texture with no
//! name; a name found with another description than the change's (the name
//! does not name one texture); a read made for a change answered from the
//! store; levels detiled again that differ from what filled the found
//! texture (`LARP_KEPT_CHECK`); no budget reported for the card.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::View;
use crate::texevents::{Hosted, Shape};

/// The bit every handle has set and no address has.
pub const HANDLE: u64 = 1 << 62;

/// Whether `value`, read where the title keeps a texture's memory, is a
/// handle (of this module's making or not: [`view`] and the others count one
/// they do not know).
pub const fn is_handle(value: u64) -> bool {
    value & HANDLE != 0
}

/// Bits of a handle's index, and of its generation above it.
const INDEX_BITS: u32 = 24;
const GENERATION_BITS: u32 = 16;
/// The bits of a handle a view's record carries (`crate::descriptor`).
pub(crate) const RECORD_BITS: u32 = INDEX_BITS + GENERATION_BITS;
const RECORD_MASK: u64 = (1 << RECORD_BITS) - 1;

fn handle_of(index: u32, generation: u16) -> u64 {
    HANDLE | u64::from(generation) << INDEX_BITS | u64::from(index)
}

/// The index and generation of `value`, if it has a handle's shape.
fn parts(value: u64) -> Option<(u32, u16)> {
    if !is_handle(value) || value & !(HANDLE | RECORD_MASK) != 0 {
        return None;
    }
    Some(((value & ((1 << INDEX_BITS) - 1)) as u32, (value >> INDEX_BITS) as u16))
}

/// The bits a view's record carries for `value` (a handle where a view's
/// address was): a value of another shape is recorded with generation 0,
/// which no handle has.
pub(crate) fn to_record(value: u64) -> u64 {
    match parts(value) {
        Some(_) => value & RECORD_MASK,
        None => value & ((1 << INDEX_BITS) - 1),
    }
}

/// The handle a view's record names by [`to_record`]'s bits.
pub(crate) fn from_record(bits: u64) -> u64 {
    HANDLE | bits & RECORD_MASK
}

/// What a handle stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A level set read whole into a range of its own (the title's fresh
    /// range): the levels from `first` on, laid out from offset 0.
    Whole,
    /// A texture's in-place memory: every level at its place in the full
    /// layout, per slice, of which the levels from `first` on are resident.
    InPlace,
}

/// A range the title asks for.
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub kind: Kind,
    /// The title's texinfo (its address: a name for the diagnostics).
    pub texinfo: usize,
    /// The class's key (the class table entry's first qword).
    pub class: u64,
    /// The console description of the class's full texture, as the title's
    /// `tex_desc_to_d3d_desc_thunk(class + 8, bind 8, allow_swizzle 1)`
    /// writes it and as the title's views of the texture carry it.
    pub desc: [u32; 14],
    /// The first title level (of `desc`'s levels) the range will hold when
    /// its reads have landed.
    pub first: u32,
    /// The bytes the title asked its allocator for.
    pub size: u64,
    /// The title's CPU reads this texture's finest level
    /// ([`cpu_image`]): a plain image of level 0 is kept when it is detiled.
    pub cpu_read: bool,
    /// A whole range whose bytes are the image of the description shifted
    /// to start at `first` (width and height halved `first` times, `first`
    /// levels fewer), not a prefix of the full description's image: the
    /// title's cube view of a whole range (`desc_rewrite_texture_srv_mip_range`
    /// 0x144ECC6C6), whose faces lie one such image apart.
    pub shifted: bool,
    /// What names its content but the first level ([`Name`]); none where
    /// the front end found no file record for the texinfo.
    pub content: Option<Content>,
}

/// A mip texture's content but its first level: the hash of its mip file's
/// path (the file record's +36) and the texinfo's index in that file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Content {
    pub path: u32,
    pub index: u32,
}

/// What names a mip handle's texture: its content and the first title level
/// it holds (module comment, "Kept textures").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Name {
    path: u32,
    index: u32,
    first: u32,
}

/// With [`kept_check`]: a hash of the detiled bytes of each (level, slice)
/// piece of a texture, with the kind and `shifted` of the handle whose read
/// brought it.
type Hashes = BTreeMap<(u32, u32), (u64, Kind, bool)>;

/// A change of a handle's level set ([`hand_out`], [`set_levels`]).
struct Change {
    /// Its number in the handle's changes.
    id: u64,
    /// The first title level the handle holds once it is complete.
    first: u32,
    /// The title levels it brings, `[from, to)`: those the handle did not
    /// hold before it (none for a drop).
    new: (u32, u32),
    /// The texture of its levels; none where the layout library does not
    /// know the description, or the host makes no such texture.
    shape: Option<Arc<Shape>>,
    hosted: Option<Arc<Hosted>>,
    /// Its buffers not yet landed and detiled.
    open: u32,
    issued: bool,
    /// The new levels' pieces detiled from its buffers, (level, slice).
    done: BTreeSet<(u32, u32)>,
    /// The name of its texture, if the handle's content has one.
    name: Option<Name>,
    /// Its texture was found in the store ([`Store::find`]): the change is
    /// one of its users and reads nothing (but with [`kept_check`]); with
    /// the texture's hashes.
    found: bool,
    found_hashes: Option<Arc<Hashes>>,
    /// With [`kept_check`]: the hashes of the pieces its reads brought.
    hashes: Hashes,
    /// When it was opened: how long the handle showed its texture before
    /// while this one's levels were on their way (`crate::cardmem`'s line).
    opened: std::time::Instant,
    /// With levels to read (not found, `new` not empty): counted among the
    /// changes on their way while this lives ([`Reading`]).
    reading: Option<Reading>,
}

/// A change that reads levels, from its opening to its end, counted among
/// those on their way now ([`ON_THE_WAY`]) for `crate::texwatch`'s line:
/// how many streamed textures wait for levels the title asked for, and for
/// how long. Counted by its own life (made with the change, dropped with
/// it), so every way a change ends takes it out: complete, its handle
/// released, a handle that got no index.
struct Reading {
    /// A later change of its handle ([`set_levels`]): the handle shows its
    /// coarser levels meanwhile. Not: a hand-out's first, whose texture
    /// shows the handle it had before, or nothing.
    grows: bool,
    /// When it was opened (`crate::cardmem::now_ms`), and the levels it
    /// brings.
    opened_ms: u64,
    levels: u32,
    /// It completed ([`complete`]); else its end is its handle's.
    done: bool,
}

/// Reading changes on their way now, by [`Reading::grows`]: how many, and
/// the sum of when they were opened (their mean age is now less the sum
/// over the count); the levels the growing ones bring; and those that ended
/// with their handle before their levels came, since the start.
static ON_THE_WAY: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];
static ON_THE_WAY_LEVELS: AtomicU64 = AtomicU64::new(0);
static LET_GO_READING: AtomicU64 = AtomicU64::new(0);

impl Reading {
    fn new(grows: bool, levels: u32) -> Reading {
        let opened_ms = crate::cardmem::now_ms();
        let at = &ON_THE_WAY[usize::from(grows)];
        at[0].fetch_add(1, Relaxed);
        at[1].fetch_add(opened_ms, Relaxed);
        if grows {
            ON_THE_WAY_LEVELS.fetch_add(u64::from(levels), Relaxed);
        }
        Reading { grows, opened_ms, levels, done: false }
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        let at = &ON_THE_WAY[usize::from(self.grows)];
        at[0].fetch_sub(1, Relaxed);
        at[1].fetch_sub(self.opened_ms, Relaxed);
        if self.grows {
            ON_THE_WAY_LEVELS.fetch_sub(u64::from(self.levels), Relaxed);
        }
        if !self.done {
            LET_GO_READING.fetch_add(1, Relaxed);
        }
    }
}

/// Mip handles alive by the first level the title last asked them for (0,
/// 1, 2, 3 and more): kept where a handle gets its index ([`insert`]), where
/// a change moves its target ([`open_change`]) and where its record goes
/// ([`free`]). Loaded handles are not in it.
static ASKED_FROM: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// [`ASKED_FROM`]'s place for a first level.
fn asked_from(first: u32) -> &'static AtomicU64 {
    &ASKED_FROM[first.min(3) as usize]
}

/// What `crate::texwatch`'s line says of the handles.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Watch {
    /// Mip handles alive by the first level asked for: 0, 1, 2, 3 and more.
    pub(crate) asked_from: [u64; 4],
    /// Reading changes on their way: a hand-out's (count, mean age in ms),
    /// and those growing a handle in place (count, mean age, the levels
    /// they bring).
    pub(crate) handed: (u64, u64),
    pub(crate) growing: (u64, u64, u64),
    /// Reading changes that ended with their handle before their levels
    /// came, since the start.
    pub(crate) let_go: u64,
    /// Premises found wrong since the start, all kinds ([`premise`]).
    pub(crate) premises: u64,
}

/// [`Watch`] now: atomics only, no lock.
pub(crate) fn watch() -> Watch {
    let now = crate::cardmem::now_ms();
    // Two loads that a change opened or ended between can tear: a mean age
    // of a moment, not an account.
    let on_the_way = |grows: bool| {
        let at = &ON_THE_WAY[usize::from(grows)];
        let (n, opened) = (at[0].load(Relaxed), at[1].load(Relaxed));
        (n, if n == 0 { 0 } else { now.saturating_sub(opened / n) })
    };
    let (grown, grown_age) = on_the_way(true);
    Watch {
        asked_from: std::array::from_fn(|i| ASKED_FROM[i].load(Relaxed)),
        handed: on_the_way(false),
        growing: (grown, grown_age, ON_THE_WAY_LEVELS.load(Relaxed)),
        let_go: LET_GO_READING.load(Relaxed),
        premises: WRONG.iter().map(|w| w.load(Relaxed)).sum(),
    }
}

/// A handle's record.
struct Record {
    range: Range,
    /// `range.desc` as the views' descriptions are compared
    /// (`crate::resource::placed_desc_key`).
    key: [u32; 14],
    /// The texture the handle shows (the registry's entry at the handle):
    /// its first title level, shape and texture. None before the first
    /// change is complete.
    shown: Option<(u32, Arc<Shape>, Arc<Hosted>)>,
    /// The name under which the store has the texture shown, if it is the
    /// store's (the handle is one of its users); whether it holds every
    /// piece of its levels; with [`kept_check`], its pieces' hashes.
    shown_name: Option<Name>,
    shown_whole: bool,
    shown_hashes: Option<Arc<Hashes>>,
    /// The first level of the last change opened.
    target: u32,
    /// Changes not complete, oldest first.
    changes: VecDeque<Change>,
    next_change: u64,
    /// With `range.cpu_read`: level 0's slices detiled so far, and the
    /// image once they all are.
    cpu_slices: BTreeMap<u32, Vec<u8>>,
    cpu_image: Option<CpuImage>,
    /// A loaded handle's own ([`hand_out_loaded`]); none for a mip handle.
    /// A loaded handle's `range` is its texture as one load: the texture
    /// object for the texinfo, no class, kind [`Kind::Whole`] from level 0,
    /// its bytes' size; it has no changes, and shows its one texture from
    /// its hand-out on.
    loaded: Option<Box<Loading>>,
}

/// A transient buffer: the destination of one read of a handle.
struct Buffer {
    handle: u64,
    /// The change it was asked for; none: its bytes are dropped (a handle
    /// not known, or with no change open).
    change: Option<u64>,
    /// Its place in the range's image (from the value of the memory field).
    offset: u64,
    /// Its bytes: the map's reference, given up when every byte has landed
    /// (module comment, "Release").
    memory: Arc<Memory>,
    /// The pieces said landed ([`landed`]): disjoint ranges from its start,
    /// start to end, those that meet or touch joined; the bytes they cover;
    /// whether a request into it failed.
    landed: BTreeMap<usize, usize>,
    covered: usize,
    failed: bool,
    /// With [`kept_check`], a read of a change answered from the store:
    /// what its bytes are compared with.
    check: Option<Box<Check>>,
}

/// A transient buffer's bytes, freed with the last reference to them: the
/// map's, and one per storage request that names memory in them, from the
/// request's enqueue to its end ([`Hold`]).
///
/// With the pool ([`read_pool`], `LARP_MIPS_READ_POOL=1`, off by default; port of VODKA 0.8.1's,
/// on there) the bytes are a block of a power-of-two size class, taken from the blocks earlier
/// buffers gave back where there is one, and given back to them at the end (up to
/// [`POOL_BYTES`]). A reused block is not cleared: the storage queue writes every byte of a
/// request's destination (those its decode does not reach as zeros, `larp_hle` dstorage), and a
/// buffer is read only once every byte of it has landed from requests that did not fail. The
/// read's thread then neither zeroes nor faults pages in (VODKA: 14 ms in one frame of a trace,
/// under the handles' lock).
struct Memory {
    at: *mut u8,
    len: usize,
    /// The block's size for a pooled one ([`class_of`]); 0 for a boxed slice of `len` bytes.
    cap: usize,
}

// SAFETY: plain heap memory, written by the storage workers through their
// requests' destinations (each request its own bytes) and read by the
// detiling once every byte has landed.
unsafe impl Send for Memory {}
unsafe impl Sync for Memory {}

/// `LARP_MIP_READ_UNZEROED=1` (off by default): a read's buffer is not zeroed first. Its bytes
/// are read only once every request into it has landed and none failed (`landed`), so the
/// zeros were never seen; zeroing them was most of `read_into`'s time on the render thread
/// (fast-drive profile fd8, 12-19: 7.4 % of the render thread's samples in long ticks, the
/// title's residency update calling it).
fn unzeroed_reads() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_MIP_READ_UNZEROED").is_ok_and(|v| v.trim() == "1");
        tracing::info!(on, "mips: a read's buffer is {} (LARP_MIP_READ_UNZEROED=1: not zeroed first; its bytes are read only once all have landed)", if on { "not zeroed" } else { "zeroed" });
        on
    })
}

/// The alignment of a pooled buffer's bytes.
const MEMORY_ALIGN: usize = 64;
/// The smallest size class of the pool: 4 KiB.
const POOL_MIN_SHIFT: u32 = 12;
/// The classes, 4 KiB to 2 GiB; a larger buffer is not pooled.
const POOL_CLASSES: usize = 20;
/// The most bytes the pool keeps for later buffers.
const POOL_BYTES: usize = 128 << 20;

/// The class of a buffer of `len` bytes and its block's size; None past the largest.
fn class_of(len: usize) -> Option<(usize, usize)> {
    let cap = len.max(1).checked_next_power_of_two()?.max(1 << POOL_MIN_SHIFT);
    let class = (cap.trailing_zeros() - POOL_MIN_SHIFT) as usize;
    (class < POOL_CLASSES).then_some((class, cap))
}

/// Blocks given back, by class (their addresses), and their bytes.
struct Pool {
    free: [Vec<usize>; POOL_CLASSES],
    bytes: usize,
}

impl Pool {
    const fn new() -> Pool {
        Pool { free: [const { Vec::new() }; POOL_CLASSES], bytes: 0 }
    }

    /// A block of `class` given back before.
    fn take(&mut self, class: usize, cap: usize) -> Option<usize> {
        let at = self.free.get_mut(class)?.pop()?;
        self.bytes -= cap;
        Some(at)
    }

    /// Keeps the block at `at` of `class` for a later buffer; false (the caller frees it) when
    /// the pool holds [`POOL_BYTES`] already.
    fn give(&mut self, class: usize, cap: usize, at: usize) -> bool {
        if self.bytes + cap > POOL_BYTES {
            return false;
        }
        let Some(free) = self.free.get_mut(class) else { return false };
        free.push(at);
        self.bytes += cap;
        true
    }
}

static POOL: Mutex<Pool> = Mutex::new(Pool::new());
/// Buffers given a block from the pool, and given one of their own.
static POOL_HITS: AtomicU64 = AtomicU64::new(0);
static POOL_MISSES: AtomicU64 = AtomicU64::new(0);

/// Whether read buffers come from the pool ([`Memory`]): `LARP_MIPS_READ_POOL=1`.
fn read_pool() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::vodka_opt_in(&ON, "LARP_MIPS_READ_POOL", "pooled mip read buffers")
}

impl Memory {
    /// `len` bytes (not 0) for a read: a pooled block ([`read_pool`]), else zeroed bytes of their
    /// own or, with [`unzeroed_reads`], bytes not written yet. Call with no lock of this module's
    /// held.
    fn for_read(len: usize) -> Arc<Memory> {
        if read_pool()
            && let Some((class, cap)) = class_of(len)
        {
            let reused = POOL.lock().unwrap_or_else(|e| e.into_inner()).take(class, cap);
            let at = match reused {
                Some(at) => {
                    POOL_HITS.fetch_add(1, Relaxed);
                    at as *mut u8
                }
                None => {
                    POOL_MISSES.fetch_add(1, Relaxed);
                    let layout = std::alloc::Layout::from_size_align(cap, MEMORY_ALIGN).expect("a class's layout");
                    // SAFETY: a layout of non-zero size.
                    let at = unsafe { std::alloc::alloc(layout) };
                    if at.is_null() {
                        std::alloc::handle_alloc_error(layout);
                    }
                    at
                }
            };
            let n = POOL_HITS.load(Relaxed) + POOL_MISSES.load(Relaxed);
            if n.is_power_of_two() && n >= 1024 {
                tracing::debug!(
                    hits = POOL_HITS.load(Relaxed),
                    misses = POOL_MISSES.load(Relaxed),
                    "mips: read buffers from the pool (LARP_MIPS_READ_POOL)"
                );
            }
            return Arc::new(Memory { at, len, cap });
        }
        if unzeroed_reads() { Memory::unzeroed(len) } else { Memory::zeroed(len) }
    }

    /// `len` zeroed bytes.
    fn zeroed(len: usize) -> Arc<Memory> {
        let at = Box::into_raw(vec![0u8; len].into_boxed_slice()).cast::<u8>();
        Arc::new(Memory { at, len, cap: 0 })
    }

    /// `len` bytes not written yet: [`Memory::bytes`] is called only once requests have
    /// written every one of them.
    fn unzeroed(len: usize) -> Arc<Memory> {
        // The same layout as `zeroed`'s boxed slice of bytes, freed the same way in `drop`.
        let at = Box::into_raw(Box::<[u8]>::new_uninit_slice(len)).cast::<u8>();
        Arc::new(Memory { at, len, cap: 0 })
    }

    /// The bytes, to read.
    ///
    /// # Safety
    /// Every byte has landed: no request writes them but one that brings
    /// bytes already landed again (said, [`OUTSIDE`]).
    unsafe fn bytes(&self) -> &[u8] {
        // SAFETY: `zeroed`'s allocation, live while `self` is; the caller's.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        if self.cap != 0 {
            // A pooled block (no request holds the bytes any more: this was the last reference)
            // goes back for a later buffer, else is freed.
            if let Some((class, cap)) = class_of(self.len)
                && POOL.lock().unwrap_or_else(|e| e.into_inner()).give(class, cap, self.at as usize)
            {
                return;
            }
            let layout = std::alloc::Layout::from_size_align(self.cap, MEMORY_ALIGN).expect("a block's layout");
            // SAFETY: the block `for_read` allocated with this layout, freed only here.
            unsafe { std::alloc::dealloc(self.at, layout) };
            return;
        }
        // SAFETY: the box `zeroed` made, freed only here.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.at, self.len)) });
    }
}

/// What a storage request whose destination lies in a transient buffer
/// holds, from its enqueue ([`destination`]) to its end ([`landed`], or the
/// request dropped unrun): the buffer's memory, and the bytes of it the
/// request writes, `[from, from + len)` from its start.
pub struct Hold {
    memory: Arc<Memory>,
    from: usize,
    len: usize,
}

/// A read made only for [`kept_check`]: the found texture and what filled
/// it, and what the read brings had the change not been found.
struct Check {
    name: Name,
    key: [u32; 14],
    kind: Kind,
    shifted: bool,
    first: u32,
    new: (u32, u32),
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    expected: Option<Arc<Hashes>>,
}

/// An index of handles: its next handle's generation and its record.
struct Slot {
    generation: u16,
    record: Option<Record>,
}

#[derive(Default)]
struct Mips {
    slots: Vec<Slot>,
    free: VecDeque<u32>,
    /// By the address of their bytes.
    buffers: BTreeMap<usize, Buffer>,
    store: Store,
}

static MIPS: Mutex<Option<Mips>> = Mutex::new(None);

fn with_mips<R>(f: impl FnOnce(&mut Mips) -> R) -> R {
    let mut g = MIPS.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Mips::default))
}

/// Buffers registered and not landed: with none, a request's destination
/// is title memory, with no look at the map ([`destination`]).
static BUFFERS: AtomicU64 = AtomicU64::new(0);

/// What a drain puts on the queue for the handles (`Host::texture_send`),
/// in the order queued.
pub(crate) enum Op {
    /// Detiled levels into a change's texture: per subresource, the
    /// footprint of its bytes in `buffer`.
    Upload { into: Arc<Hosted>, buffer: ID3D12Resource, copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> },
    /// Levels a change keeps, from the texture the handle showed into the
    /// change's: (source subresource, destination subresource).
    Copy { from: Arc<Hosted>, into: Arc<Hosted>, subresources: Vec<(u32, u32)> },
    /// `hosted` is the handle's texture from now on: the copies before
    /// this go ahead of the submission whose drain has it, and the slots
    /// showing the handle are made again after them.
    Shows { handle: u64, hosted: Arc<Hosted> },
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Op {}

static OPS: Mutex<Vec<Op>> = Mutex::new(Vec::new());

/// Whether [`OPS`] has ops: set under its lock where they are queued, cleared under it where
/// they are taken, read without it, so a submission with none takes no lock ([`take`];
/// DelusionFix #615). Every push to [`OPS`] sets it ([`queued`]).
static HAS_OPS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Ops were put in `ops` ([`OPS`], held): [`HAS_OPS`].
fn queued(ops: &[Op]) {
    if !ops.is_empty() {
        HAS_OPS.store(true, std::sync::atomic::Ordering::Release);
    }
}

fn queue(ops: impl IntoIterator<Item = Op>) {
    let mut queue = OPS.lock().unwrap_or_else(|e| e.into_inner());
    queue.extend(ops);
    queued(&queue);
}

/// What waits for the submission about to start, in order.
pub(crate) fn take() -> Vec<Op> {
    if !HAS_OPS.load(std::sync::atomic::Ordering::Acquire) {
        return Vec::new();
    }
    let mut queue = OPS.lock().unwrap_or_else(|e| e.into_inner());
    HAS_OPS.store(false, std::sync::atomic::Ordering::Release);
    std::mem::take(&mut *queue)
}

/// The record of `handle`, or the premise its use breaks: not of a
/// handle's shape or never handed out ([`UNKNOWN`]), released ([`STALE`]).
fn record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record_in(&mut m.slots, handle)
}

/// [`record`], in the handles' slots alone (beside the store).
fn record_in(slots: &mut [Slot], handle: u64) -> Result<&mut Record, usize> {
    let (index, generation) = parts(handle).ok_or(UNKNOWN)?;
    let slot = slots.get_mut(index as usize).ok_or(UNKNOWN)?;
    if generation == 0 {
        return Err(UNKNOWN);
    }
    if slot.generation != generation {
        return Err(STALE);
    }
    slot.record.as_mut().ok_or(STALE)
}

/// Opens a change of `r` to the levels from `first` on, bringing `new`:
/// with the store's texture of its name if it has one (no read), else a
/// texture of its own.
fn open_change(store: &mut Store, r: &mut Record, first: u32, new: (u32, u32)) {
    let shape = crate::texevents::handle_shape(&r.key, first);
    let name = r.range.content.filter(|_| !r.range.cpu_read).map(|c| Name { path: c.path, index: c.index, first });
    let found = match (&shape, name) {
        (Some(_), Some(name)) => store.find(name, &r.key, r.range.texinfo, new.0 < new.1),
        _ => None,
    };
    let (hosted, found, found_hashes) = match found {
        Some((hosted, hashes)) => (Some(hosted), true, hashes),
        None => (shape.as_deref().and_then(Hosted::for_handle), false, None),
    };
    if shape.is_none() {
        premise(PLACE, || {
            format!(
                "the layout library knows no console layout of texinfo {:#x}'s description (class {:#x}): its levels \
                 are not uploaded",
                r.range.texinfo, r.range.class
            )
        });
    }
    let id = r.next_change;
    r.next_change += 1;
    // (A hand-out's record has no index yet and is counted at its first
    // level where it gets one, [`insert`].)
    if id > 0 && r.target.min(3) != first.min(3) {
        asked_from(r.target).fetch_sub(1, Relaxed);
        asked_from(first).fetch_add(1, Relaxed);
    }
    r.target = first;
    let reading = (!found && new.0 < new.1).then(|| Reading::new(id > 0, new.1 - new.0));
    r.changes.push_back(Change {
        id,
        first,
        new,
        shape,
        hosted,
        open: 0,
        issued: false,
        done: BTreeSet::new(),
        name,
        found,
        found_hashes,
        hashes: Hashes::new(),
        opened: std::time::Instant::now(),
        reading,
    });
}

/// The levels of `r`'s description.
fn levels_of(r: &Record) -> u32 {
    crate::texevents::handle_shape(&r.key, 0).map_or(0, |s| s.layout().desc.mips)
}

/// A handle for `range`, with a host texture of its levels being filled: the
/// change is open until [`issued`]. Never 0.
pub fn hand_out(range: &Range) -> u64 {
    add(if range.kind == Kind::Whole { HANDED_WHOLE } else { HANDED_IN_PLACE }, 1);
    let key = crate::resource::placed_desc_key(&range.desc);
    if range.content.is_none() && !range.cpu_read {
        let texinfo = range.texinfo;
        premise(KEPT_UNNAMED, || format!("texinfo {texinfo:#x} handed out with no name: its textures are not kept"));
    }
    let mut record = Record {
        range: *range,
        key,
        shown: None,
        shown_name: None,
        shown_whole: false,
        shown_hashes: None,
        target: range.first,
        changes: VecDeque::new(),
        next_change: 0,
        cpu_slices: BTreeMap::new(),
        cpu_image: None,
        loaded: None,
    };
    let mips = levels_of(&record);
    with_mips(|m| {
        open_change(&mut m.store, &mut record, range.first, (range.first, mips.max(range.first)));
        insert(m, record)
    })
}

/// `record` under a handle of its own: [`HANDLE`] (no record's) when every
/// index is in use.
fn insert(m: &mut Mips, record: Record) -> u64 {
    let index = match m.free.pop_front() {
        Some(i) => i,
        None if m.slots.len() < 1 << INDEX_BITS => {
            m.slots.push(Slot { generation: 1, record: None });
            m.slots.len() as u32 - 1
        }
        None => {
            premise(UNKNOWN, || "every handle index is in use: a handle of no record is handed out".into());
            let_go(&mut m.store, &record);
            return HANDLE;
        }
    };
    let slot = &mut m.slots[index as usize];
    if record.loaded.is_none() {
        asked_from(record.target).fetch_add(1, Relaxed);
    }
    slot.record = Some(record);
    handle_of(index, slot.generation)
}

/// The record of a mip handle, or the premise its use breaks ([`record`]'s,
/// or [`OTHER_KIND`] for a loaded handle).
fn mip_record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record(m, handle).and_then(|r| if r.loaded.is_some() { Err(OTHER_KIND) } else { Ok(r) })
}

/// `handle`'s record goes and its index is free: a handle used from now on
/// names no record. Its registry entry leaves with it
/// (`crate::texevents::handle_released`, under the handles' lock: a change
/// that completes on a worker finds the record gone, and shows nothing at
/// the handle again).
fn free(m: &mut Mips, handle: u64) {
    let Some((index, _)) = parts(handle) else { return };
    let Some(slot) = m.slots.get_mut(index as usize) else { return };
    if let Some(r) = slot.record.take().filter(|r| r.loaded.is_none()) {
        asked_from(r.target).fetch_sub(1, Relaxed);
    }
    slot.generation = slot.generation.wrapping_add(1).max(1);
    m.free.push_back(index);
    crate::texevents::handle_released(handle);
}

/// The in-place handle's level set becomes the levels from `first` on
/// (fewer than it holds: a growth, whose new levels' reads follow; more: a
/// drop, with no read). The change is open until [`issued`]; the handle
/// shows its levels as before until the change is complete. A change may be
/// opened while an earlier one of the handle still waits for its reads: they
/// complete in the order they were opened.
pub fn set_levels(handle: u64, first: u32) {
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            return premise(kind, || format!("set_levels({handle:#x}, {first})"));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        let before = r.target;
        add(if first < before { GROWN } else { SHRUNK }, 1);
        open_change(&mut m.store, r, first, (first, before.max(first)));
    });
}

/// Whether the front end makes the storage reads of the handle's open
/// change: not for one whose texture was found in the store (but with
/// [`kept_check`], which reads it to compare). A handle not known reads, as
/// before ([`read_into`] counts it).
pub fn wants_reads(handle: u64) -> bool {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => kept_check() || !r.changes.back().is_some_and(|c| !c.issued && c.found),
        Err(_) => true,
    })
}

/// The front end made no read of `len` bytes for a change answered from
/// the store (counted).
pub fn not_read(len: u64) {
    add(READS_SAVED, 1);
    add(READ_BYTES_SAVED, len);
}

/// The destination of one read of the handle's open change: real memory of
/// `len` bytes, for the bytes the title's memory held from `offset` (from
/// the value of the memory field) on. The title's read is issued with this
/// address; the bytes that land in it are this module's. Never null: for a
/// handle not known, or with no open change, the bytes are dropped when they
/// have landed (counted, said once).
pub fn read_into(handle: u64, offset: u64, len: u64) -> *mut u8 {
    if len == 0 {
        return std::ptr::NonNull::<u8>::dangling().as_ptr();
    }
    add(READS, 1);
    add(READ_BYTES, len);
    // The buffer (zeroed, up to megabytes) is made before the handles' lock is taken: a
    // submission's look at the store and other reads wait for that lock (DelusionFix #615).
    let memory = Memory::for_read(len as usize);
    let at = memory.at;
    with_mips(|m| {
        let mut check = None;
        let change = match mip_record(m, handle) {
            Err(kind) => {
                premise(kind, || format!("read_into({handle:#x}, {offset:#x}, {len:#x})"));
                None
            }
            Ok(r) => {
                if offset.saturating_add(len) > r.range.size {
                    let size = r.range.size;
                    premise(PLACE, || {
                        format!("a read {offset:#x}+{len:#x} of handle {handle:#x} runs past its range of {size:#x} bytes")
                    });
                }
                let (key, kind, shifted) = (r.key, r.range.kind, r.range.shifted);
                match r.changes.back_mut().filter(|c| !c.issued) {
                    // A change answered from the store: read only for the
                    // check, which the change does not wait for.
                    Some(c) if c.found => {
                        if let (true, Some(name), Some(shape), Some(hosted)) =
                            (kept_check(), c.name, c.shape.clone(), c.hosted.clone())
                        {
                            check = Some(Box::new(Check {
                                name,
                                key,
                                kind,
                                shifted,
                                first: c.first,
                                new: c.new,
                                shape,
                                hosted,
                                expected: c.found_hashes.clone(),
                            }));
                        } else {
                            premise(KEPT_READ, || {
                                format!("read_into({handle:#x}, {offset:#x}, {len:#x}) of a change answered from the store")
                            });
                        }
                        None
                    }
                    Some(c) => {
                        c.open += 1;
                        Some(c.id)
                    }
                    None => {
                        premise(NO_CHANGE, || format!("read_into({handle:#x}, {offset:#x}, {len:#x}) with no change open"));
                        None
                    }
                }
            }
        };
        m.buffers.insert(
            at as usize,
            Buffer { handle, change, offset, memory, landed: BTreeMap::new(), covered: 0, failed: false, check },
        );
        BUFFERS.fetch_add(1, Relaxed);
        at
    })
}

/// Every read of the handle's open change has been asked for
/// ([`read_into`]): the change is complete when they have all landed, at
/// once if there is none.
pub fn issued(handle: u64) {
    // When a validated change has no pending storage reads (e.g. a mip-level
    // drop that only copies kept levels on the GPU), speculatively pre-create
    // its host texture off the submit thread before `advance` queues `Op::Copy`,
    // so `Host::mips_send` does not stall on D3D12MA / CreateHeap.
    // `try_precreate` does not cache transient allocation failures, so the
    // submit/drain path can still retry authoritatively if VRAM is tight.
    let precreate = crate::texevents::precreate_on().then(|| with_mips(|m| {
        if mip_record(m, handle).is_err() {
            return None;
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return None };
        let c = r.changes.iter().rev().find(|c| !c.issued)?;
        if c.open == 0 && !c.found {
            c.hosted.as_ref().filter(|h| h.made().is_none()).cloned()
        } else {
            None
        }
    })).flatten();
    if let Some(hosted) = precreate {
        hosted.try_precreate();
    }
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            return premise(kind, || format!("issued({handle:#x})"));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        match r.changes.iter_mut().rev().find(|c| !c.issued) {
            Some(c) => c.issued = true,
            None => return premise(NO_CHANGE, || format!("issued({handle:#x}) with no change open")),
        }
        advance(&mut m.store, handle, r);
    });
}

/// Whether a read into the handle is still to land (the title's question
/// before it releases or drops: `tex_mip_release_ready_q`,
/// `tex_mip_drop_ready_q` are true when this is false).
pub fn reads_pending(handle: u64) -> bool {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => r.changes.iter().any(|c| c.open > 0),
        Err(kind) => {
            premise(kind, || format!("reads_pending({handle:#x})"));
            false
        }
    })
}

/// The handle is the title's no longer. Its texture is freed when no
/// submission in flight can read it and no slot shows it.
pub fn release(handle: u64) {
    with_mips(|m| {
        let pending = match mip_record(m, handle) {
            Ok(r) => r.changes.iter().any(|c| c.open > 0),
            Err(kind) => return premise(kind, || format!("release({handle:#x})")),
        };
        if pending {
            premise(UNLANDED, || format!("handle {handle:#x} released with reads still to land (dropped as they land)"));
        }
        add(RELEASED, 1);
        if let Ok(r) = record_in(&mut m.slots, handle) {
            let_go(&mut m.store, r);
        }
        free(m, handle);
    });
}

/// The store's textures `r` uses (its found changes', the one it shows) are
/// let go: those no other user holds are kept ([`Store::release`]).
fn let_go(store: &mut Store, r: &Record) {
    for c in r.changes.iter().filter(|c| c.found) {
        if let (Some(name), Some(hosted)) = (c.name, &c.hosted) {
            store.release(name, hosted);
        }
    }
    if let (Some(name), Some((_, _, hosted))) = (r.shown_name, &r.shown) {
        store.release(name, hosted);
    }
}

/// The title's view write for a texture whose memory field is a handle: the
/// arguments of the console's device method 0x230 as the title's view writer
/// built them (`resource` the texture's description, `desc` the view's, with
/// the handle where the address was: words 10 and 11), and the slot. The
/// slot is made at the next submission after the texture's copies; a handle
/// with no texture yet, or not known, gets a null slot.
///
/// # Safety
/// `resource` and `desc` are readable for the call; `slot` is a descriptor
/// slot the title owns, or 0.
pub unsafe extern "system" fn view(resource: *const [u32; 14], desc: *const [u32; 16], slot: u64) {
    if resource.is_null() || desc.is_null() {
        premise(UNKNOWN, || "a view of a handle with no description".into());
        return;
    }
    // SAFETY: the caller's descriptions.
    let (resource, desc) = unsafe { (resource.read_unaligned(), desc.read_unaligned()) };
    view_of(&resource, &desc, slot, false);
}

/// [`view`], also for device method 0x230 called with a handle
/// (`via_device`: a view writer the front end does not replace; counted).
pub(crate) fn view_of(resource: &[u32; 14], desc: &[u32; 16], slot: u64, via_device: bool) {
    let _zone = larp_tracy::zone_fine!("mips: a view of a handle");
    let handle = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    add(if via_device { VIEWS_DEVICE } else { VIEWS }, 1);
    let first = crate::resource::first_mip(desc);
    with_mips(|m| match record(m, handle) {
        Err(kind) => premise(kind, || format!("a view of {handle:#x} at slot {slot:#x}")),
        Ok(r) => {
            if crate::resource::placed_desc_key(resource) != r.key {
                let (texinfo, class) = (r.range.texinfo, r.range.class);
                premise(OTHER_DESC, || {
                    format!(
                        "a view of handle {handle:#x} (texinfo {texinfo:#x}, class {class:#x}) with description \
                         {resource:x?}, not the handle's {:x?}",
                        r.key
                    )
                });
            }
            // Levels below those shown that a change still on its way
            // brings: the title swapped them in before their reads landed.
            if let Some((shown, ..)) = r.shown
                && first < shown
                && r.changes.iter().any(|c| c.first <= first)
            {
                premise(UNLANDED, || {
                    format!("a view of handle {handle:#x} from level {first}, whose reads have not all landed (shown from {shown})")
                });
            }
        }
    });
    if slot != 0 {
        crate::descriptor::write_mip_view(slot, View::Placed(false, *resource, *desc));
    }
}


/// Where a storage request's destination `[at, at + len)` lies.
pub enum Destination {
    /// In title memory (none of this module's).
    Title,
    /// Inside a transient buffer ([`read_into`]): written there, in the
    /// memory the hold keeps until the request has ended ([`landed`]).
    Buffer(Hold),
    /// At a handle, or partly inside a buffer: no memory to write (counted,
    /// said once).
    Refused,
}

/// Where the storage queue writes a request's bytes, asked when the request
/// is enqueued and kept with it to its end (`larp_hle` dstorage
/// `enqueue_request`, `into_destination`, [`landed`]): from then on the
/// request names the memory, so a buffer's memory is held from then on.
pub fn destination(at: usize, len: usize) -> Destination {
    if is_handle(at as u64) {
        premise(OUTSIDE, || format!("a read names {at:#x}+{len:#x}: a handle, as its destination"));
        return Destination::Refused;
    }
    if BUFFERS.load(Relaxed) == 0 {
        return Destination::Title;
    }
    let end = at.saturating_add(len);
    let found = with_mips(|m| {
        let before = m.buffers.range(..=at).next_back().filter(|&(&a, b)| a + b.memory.len > at);
        let after = m.buffers.range(at..end).next().filter(|&(&a, _)| a > at);
        match (before, after) {
            (Some((&a, b)), None) if end <= a + b.memory.len => {
                Some(Destination::Buffer(Hold { memory: b.memory.clone(), from: at - a, len }))
            }
            (None, None) => Some(Destination::Title),
            _ => None,
        }
    });
    found.unwrap_or_else(|| {
        premise(OUTSIDE, || format!("a read into {at:#x}+{len:#x} runs past a mip handle's buffer"));
        Destination::Refused
    })
}

/// Adds `[from, to)` to `landed` (a buffer's pieces landed: disjoint ranges,
/// start to end), joined with those it meets or touches: the bytes it adds
/// to those covered, and whether it meets bytes already landed.
fn cover(landed: &mut BTreeMap<usize, usize>, from: usize, to: usize) -> (usize, bool) {
    let joined: Vec<(usize, usize)> =
        landed.range(..=to).rev().take_while(|&(_, &end)| end >= from).map(|(&s, &e)| (s, e)).collect();
    let (mut start, mut end, mut before, mut twice) = (from, to, 0, false);
    for (s, e) in joined {
        landed.remove(&s);
        twice |= s < to && e > from;
        before += e - s;
        start = start.min(s);
        end = end.max(e);
    }
    landed.insert(start, end);
    (end - start - before, twice)
}

/// A storage request into `into` ended, `ok` or failed (`larp_hle`
/// dstorage, on the worker, before the status entry after it is written).
/// If that lies in a transient buffer, the bytes it names are landed; the
/// buffer whose every byte has then landed is detiled here and its uploads
/// queued, and the changes this completes are completed here. The request's
/// hold on the buffer's memory goes at the end.
pub fn landed(into: Destination, ok: bool) {
    let Destination::Buffer(hold) = into else { return };
    if hold.len == 0 {
        return;
    }
    // The buffer, once all its bytes have landed, with what its change
    // needs for the detiling (or, a read for the check, the found texture).
    enum Work {
        Change { id: u64, shape: Arc<Shape>, hosted: Arc<Hosted>, new: (u32, u32), cpu: bool, image: Image, origin: (Kind, bool) },
        Check(Box<Check>, Image),
    }
    type Image = Option<(Option<larp_formats::texture::Layout>, u32)>;
    let complete = with_mips(|m| {
        // The hold keeps the memory, so no other buffer starts at its
        // address: the entry there, if any, is the hold's buffer. None: every
        // byte of it had landed before, all this request's among them.
        let start = hold.memory.at as usize;
        let (from, len) = (hold.from, hold.len);
        let Some(b) = m.buffers.get_mut(&start) else {
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of a buffer at {start:#x} landed after all its bytes had")
            });
            return None;
        };
        let size = b.memory.len;
        if from + len > size {
            // (Not by `destination`, which refuses it: its bytes are not
            // counted.)
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} runs past it")
            });
            return None;
        }
        let (added, twice) = cover(&mut b.landed, from, from + len);
        b.covered += added;
        b.failed |= !ok;
        if twice {
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!(
                    "a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} brings bytes \
                     that had landed (requests that overlap): counted once"
                )
            });
        }
        if b.covered < size {
            return None;
        }
        let mut b = m.buffers.remove(&start)?;
        BUFFERS.fetch_sub(1, Relaxed);
        let handle = b.handle;
        if b.failed {
            premise(UNLANDED, || format!("a read into handle {handle:#x}'s buffer failed: its levels are not uploaded"));
        }
        // A read for the check alone: compared whether the handle lives or
        // not, with no change to wait for it.
        if let Some(check) = b.check.take() {
            if b.failed {
                return None;
            }
            let image = (check.shifted && check.first > 0).then(|| (shifted_layout(&check.key, check.first), check.first));
            return Some((b, Work::Check(check, image)));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return None };
        let id = b.change?;
        let cpu = r.range.cpu_read;
        let origin = (r.range.kind, r.range.shifted);
        let c = r.changes.iter_mut().find(|c| c.id == id)?;
        if let (Some(shape), Some(hosted), false) = (c.shape.clone(), c.hosted.clone(), b.failed) {
            let image = (r.range.shifted && c.first > 0).then(|| (shifted_layout(&r.key, c.first), c.first));
            return Some((b, Work::Change { id, shape, hosted, new: c.new, cpu, image, origin }));
        }
        // (Nothing to detile: the change goes on without it.)
        c.open -= 1;
        advance(&mut m.store, handle, r);
        None
    });
    let Some((b, work)) = complete else { return };
    let handle = b.handle;
    let shifted_image = |image: Image| match image {
        Some((Some(layout), first)) => Some((layout, first)),
        Some((None, first)) => {
            premise(PLACE, || {
                format!(
                    "the layout library knows no console layout of handle {handle:#x}'s description shifted to level \
                     {first}: its read is detiled by the full one"
                )
            });
            None
        }
        None => None,
    };
    // SAFETY: every byte of it has landed.
    let bytes = unsafe { b.memory.bytes() };
    let (id, d, shape, new, origin) = match work {
        Work::Check(check, image) => {
            let image = shifted_image(image);
            let d = detile(&check.shape, &check.hosted, check.new, b.offset, bytes, false, image.as_ref(), DETILED_BYTES, true);
            // (Its upload is not queued: the found texture stays as it is.)
            compare(&check, handle, &d.hashes);
            return;
        }
        Work::Change { id, shape, hosted, new, cpu, image, origin } => {
            // Speculatively pre-create the host texture here on the IO
            // completion thread (outside `MIPS` and `Host::submit`) so
            // `Host::mips_send` never stalls the submit thread on D3D12MA /
            // CreateHeap for streamed mip upgrades. Transient failures are
            // not cached (`try_precreate`).
            if hosted.made().is_none() {
                hosted.try_precreate();
            }
            let image = shifted_image(image);
            let d = detile(&shape, &hosted, new, b.offset, bytes, cpu, image.as_ref(), DETILED_BYTES, kept_check());
            (id, d, shape, new, origin)
        }
    };
    if d.misplaced {
        let (offset, size) = (b.offset, b.memory.len);
        premise(PLACE, || {
            format!(
                "a read {offset:#x}+{size:#x} of handle {handle:#x} does not hold whole the levels {}..{} it brings where \
                 the layout puts them (size {:#x}, slice size {:#x}, {} slices, {:?}, thick {}, {} samples): what it \
                 does not hold whole is not uploaded",
                new.0,
                new.1,
                shape.layout().size,
                shape.layout().slice_size,
                shape.layout().slices,
                shape.layout().desc.dimension,
                shape.layout().thick,
                shape.layout().desc.samples,
            )
        });
    }
    // The buffer goes here, its bytes in upload memory: the map's reference
    // to its memory with it, which the memory outlives while a request still
    // holds it.
    drop(b);
    with_mips(|m| {
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        // Queued under the handles' lock, before a completion it allows.
        if let Some(upload) = d.upload {
            queue([upload]);
        }
        for (slice, image) in d.cpu {
            r.cpu_slices.insert(slice, image);
        }
        if r.range.cpu_read && r.cpu_image.is_none() {
            r.cpu_image = cpu_image_of(r, &shape);
        }
        let Some(c) = r.changes.iter_mut().find(|c| c.id == id) else { return };
        c.done.extend(d.done);
        c.hashes.extend(d.hashes.into_iter().map(|(piece, hash)| (piece, (hash, origin.0, origin.1))));
        c.open -= 1;
        advance(&mut m.store, handle, r);
    });
}

/// `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`.
const PLACEMENT: u64 = 512;

/// What a buffer's detiling made.
struct Detiled {
    upload: Option<Op>,
    /// The upload memory's mapping, from the start of its buffer (the
    /// footprints' offsets are from there): null with no upload.
    base: *const u8,
    /// The pieces detiled, (level, slice).
    done: Vec<(u32, u32)>,
    /// A level the change brings lies partly in the buffer, or none whole.
    misplaced: bool,
    /// Level 0's slices as plain images, for [`cpu_image`].
    cpu: Vec<(u32, Vec<u8>)>,
    /// Asked for ([`kept_check`]): a hash of each piece detiled, (level,
    /// slice).
    hashes: Vec<((u32, u32), u64)>,
}

/// A hash of a piece detiled into upload memory at `data` (its footprint's
/// offset from there): the bytes of its rows, not the rows' padding.
///
/// # Safety
/// `data` holds the footprint.
unsafe fn piece_hash(data: *const u8, f: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT, rows: u32, row_bytes: u64) -> u64 {
    let mut h = blake3::Hasher::new();
    let (rows, pitch) = (rows as usize, f.Footprint.RowPitch as usize);
    for row in 0..f.Footprint.Depth as usize * rows {
        // SAFETY: the caller's.
        h.update(unsafe { std::slice::from_raw_parts(data.add(f.Offset as usize + row * pitch), row_bytes as usize) });
    }
    let bytes = h.finalize();
    u64::from_le_bytes(bytes.as_bytes()[..8].try_into().expect("eight bytes"))
}

/// The console layout of the description `key` shifted to start at level
/// `first`, as the title shifts it (`desc_rewrite_texture_srv_mip_range`
/// 0x144ECC6C6: the width and the height shifted right by `first`, `first`
/// levels fewer).
fn shifted_layout(key: &[u32; 14], first: u32) -> Option<larp_formats::texture::Layout> {
    let mut k = *key;
    let width = ((u64::from(k[5]) << 32) | u64::from(k[4])) >> (first & 0x3F);
    k[4] = width as u32;
    k[5] = (width >> 32) as u32;
    k[6] >>= first & 0x1F;
    let levels = ((k[7] >> 16) as u16).wrapping_sub(first as u16);
    k[7] = (k[7] & 0xFFFF) | (u32::from(levels) << 16);
    crate::resource::placed_layout(&k)
}

/// Where the layout puts level `level` of slice `slice` in the range's
/// image: `[start, end)`.
fn place(layout: &larp_formats::texture::Layout, level: u32, slice: u32) -> (u64, u64) {
    let m = &layout.mips[level as usize];
    let start = u64::from(slice) * layout.slice_size + m.offset;
    let extent = match m.tail {
        Some(_) => layout.alignment,
        None => u64::from(m.pitch) * u64::from(m.rows) * u64::from(layout.desc.element_bytes),
    };
    (start, start + extent)
}

/// The subresource of `hosted` (of `shape`) that holds title level `level`
/// of slice `slice`, if it holds it.
fn subresource(shape: &Shape, hosted: &Hosted, level: u32, slice: u32) -> Option<u32> {
    let (base, held) = shape.levels();
    if level < held.max(base) {
        return None;
    }
    let d = hosted.desc();
    let mips = u32::from(d.MipLevels).max(1);
    let slices = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    (level - base < mips && slice < slices).then_some(slice * mips + level - base)
}

/// The footprint of subresource `sub` of a texture of description `d`, its
/// rows, the bytes of a row with no padding, and its bytes.
fn footprint(d: &D3D12_RESOURCE_DESC, sub: u32) -> Option<(D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64, u64)> {
    let host = crate::host::host()?;
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let (mut rows, mut row_bytes, mut bytes) = (0u32, 0u64, 0u64);
    // SAFETY: outputs for one subresource.
    unsafe {
        host.device.GetCopyableFootprints(
            d,
            sub,
            1,
            0,
            Some(&mut footprint),
            Some(&mut rows),
            Some(&mut row_bytes),
            Some(&mut bytes),
        );
    }
    (bytes != u64::MAX && bytes > 0).then_some((footprint, rows, row_bytes, bytes))
}

/// `layout` with the levels `pieces` names of slice `slice` placed where they
/// lie in a buffer that holds the range's image from `offset`, `len` bytes:
/// one slice of the buffer's size, those levels at their offsets in it (the
/// others at 0, never detiled from it). Its detiling of a level reads the
/// level's bytes where the full layout's would read them in the image.
fn relocated(
    layout: &larp_formats::texture::Layout,
    slice: u32,
    offset: u64,
    len: u64,
    pieces: &[(u32, u32)],
    shift: u32,
) -> larp_formats::texture::Layout {
    let mut r = layout.clone();
    r.slices = 1;
    r.slice_size = len;
    r.size = len;
    for (level, m) in r.mips.iter_mut().enumerate() {
        m.offset = if pieces.contains(&(level as u32 + shift, slice)) { place(layout, level as u32, slice).0 - offset } else { 0 };
    }
    r
}

/// Detiles the levels of `new` whose bytes lie whole in a buffer holding the
/// range's image from `offset` (`bytes`) into upload memory, as uploads into
/// `hosted`, of `shape`. A buffer that holds the whole image is detiled by
/// the layout as it is, whatever its kind (a volume's one level set, read
/// whole). A buffer that holds a part of it is cut by the levels' places,
/// for which the layout's slices must be the title's: one after the other,
/// every level of a slice in it (not 3D, thick or several samples).
///
/// `image`: the layout the range's bytes are in and the title level its
/// level 0 is, where that is not the texture's own ([`Range::shifted`]).
/// The bytes detiled are counted in `count`. With `hashes`, each piece
/// detiled is hashed ([`Detiled::hashes`]).
#[allow(clippy::too_many_arguments)]
fn detile(
    shape: &Shape,
    hosted: &Arc<Hosted>,
    new: (u32, u32),
    offset: u64,
    bytes: &[u8],
    cpu: bool,
    image: Option<&(larp_formats::texture::Layout, u32)>,
    count: usize,
    hashes: bool,
) -> Detiled {
    let _zone = larp_tracy::zone!("mips: detile a read");
    let mut d = Detiled {
        upload: None,
        base: std::ptr::null(),
        done: Vec::new(),
        misplaced: false,
        cpu: Vec::new(),
        hashes: Vec::new(),
    };
    let (layout, shift) = match image {
        Some((layout, shift)) => (layout, *shift),
        None => (shape.layout(), 0),
    };
    let three_d = layout.desc.dimension == larp_formats::texture::Dimension::Tex3d;
    let len = bytes.len() as u64;
    let end = offset + len;
    let whole = offset == 0 && len >= layout.size;
    if !whole && (layout.thick || three_d || layout.desc.samples != 1) {
        d.misplaced = true;
        return d;
    }
    let slices = if three_d { 1 } else { layout.slices };
    let mut pieces = Vec::new();
    for level in new.0.max(shift)..new.1.min(layout.desc.mips + shift) {
        for slice in 0..slices {
            if whole {
                pieces.push((level, slice));
                continue;
            }
            let (a, b) = place(layout, level - shift, slice);
            if a >= offset && b <= end {
                pieces.push((level, slice));
            } else if a < end && b > offset {
                d.misplaced = true;
            }
        }
    }
    if pieces.is_empty() {
        d.misplaced = true;
        return d;
    }
    // Each piece's footprint in the upload memory, from its start.
    let mut parts = Vec::with_capacity(pieces.len());
    let mut total = 0u64;
    for &(level, slice) in &pieces {
        let Some(sub) = subresource(shape, hosted, level, slice) else {
            d.misplaced = true;
            continue;
        };
        let Some((mut f, rows, row_bytes, n)) = footprint(hosted.desc(), sub) else {
            d.misplaced = true;
            continue;
        };
        total = total.next_multiple_of(PLACEMENT);
        f.Offset = total;
        total += n;
        parts.push((level, slice, sub, f, rows, row_bytes));
    }
    if parts.is_empty() {
        return d;
    }
    let Some((buffer, at, data)) = crate::texevents::upload_memory(total) else {
        add(NO_UPLOAD, 1);
        return d;
    };
    let mut copies = Vec::with_capacity(parts.len());
    let slices: BTreeSet<u32> = parts.iter().map(|p| p.1).collect();
    for slice in slices {
        // (The title's slice in the layout as it is; the one slice of a
        // relocated one.)
        let (r, in_layout) = if whole { (layout.clone(), slice) } else { (relocated(layout, slice, offset, len, &pieces, shift), 0) };
        let these: Vec<&(u32, u32, u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64)> =
            parts.iter().filter(|p| p.1 == slice).collect();
        let detile_parts: Vec<crate::texture::Part> = these
            .iter()
            .map(|&&(mip, _, _, footprint, rows, _)| crate::texture::Part { mip: mip - shift, slice: in_layout, footprint, rows })
            .collect();
        if !crate::texture::detile_into(&r, bytes, data, &detile_parts) {
            add(NOT_DETILED, 1);
            continue;
        }
        for &&(level, slice, sub, f, rows, row_bytes) in &these {
            d.done.push((level, slice));
            if hashes {
                // SAFETY: the upload memory holds the footprint, written by
                // the detiling just now.
                d.hashes.push(((level, slice), unsafe { piece_hash(data, &f, rows, row_bytes) }));
            }
            add(count, u64::from(f.Footprint.RowPitch) * u64::from(rows) * u64::from(f.Footprint.Depth));
            let mut f = f;
            f.Offset += at;
            copies.push((sub, f));
        }
        // The title's CPU reads level 0: a plain image of it, tight rows.
        if cpu && these.iter().any(|p| p.0 == 0) {
            let m = &layout.mips[0];
            let row_bytes = m.width as usize * layout.desc.element_bytes as usize;
            let mut image = vec![0u8; row_bytes * m.height as usize];
            let slice_bytes = image.len();
            if r.detile(bytes, 0, in_layout, &mut image, row_bytes, slice_bytes).is_ok() {
                d.cpu.push((slice, image));
            }
        }
    }
    if !copies.is_empty() {
        d.upload = Some(Op::Upload { into: hosted.clone(), buffer, copies });
        d.base = data.wrapping_sub(at as usize).cast_const();
    }
    d
}

/// The plain image of level 0 of `r` (of `shape`'s layout), once each of its
/// slices was detiled.
fn cpu_image_of(r: &mut Record, shape: &Shape) -> Option<CpuImage> {
    let layout = shape.layout();
    if (r.cpu_slices.len() as u32) < layout.slices {
        return None;
    }
    let m = layout.mips.first()?;
    let slices = std::mem::take(&mut r.cpu_slices);
    let bytes: Vec<u8> = slices.into_values().flatten().collect();
    Some(CpuImage {
        bytes: bytes.into(),
        width: layout.desc.width,
        height: layout.desc.height,
        depth: layout.slices,
        row_bytes: m.width * layout.desc.element_bytes,
        rows: m.height,
    })
}

/// Completes `r`'s changes that are complete, oldest first: each only once
/// the one before it is.
fn advance(store: &mut Store, handle: u64, r: &mut Record) {
    while r.changes.front().is_some_and(|c| c.issued && c.open == 0) {
        let Some(c) = r.changes.pop_front() else { break };
        complete(store, handle, r, c);
    }
}

/// The change `c` of `handle` is complete: the levels it keeps are copied on
/// the card from the texture the handle shows into its own, which the
/// handle shows from now on, and the drain makes the slots showing the
/// handle again after those copies. Its texture enters the store if it
/// holds every piece of its levels; the texture shown before is let go
/// ([`Store::release`]). A change found in the store shows its texture with
/// no copy (module comment, "Kept textures": the order).
fn complete(store: &mut Store, handle: u64, r: &mut Record, mut c: Change) {
    if let Some(reading) = c.reading.as_mut() {
        reading.done = true;
    }
    let (Some(shape), Some(hosted)) = (c.shape, c.hosted) else { return };
    if c.found {
        let Some(name) = c.name else { return };
        // The texture it shows already: the change's hold is let go.
        if r.shown.as_ref().is_some_and(|(_, _, h)| Arc::ptr_eq(h, &hosted)) {
            store.release(name, &hosted);
            return;
        }
        exchange(handle, r, c.first, shape.clone(), hosted.clone(), Vec::new());
        if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
            store.release(old_name, old);
        }
        r.shown = Some((c.first, shape, hosted));
        (r.shown_name, r.shown_whole, r.shown_hashes) = (Some(name), true, c.found_hashes);
        return;
    }
    let layout = shape.layout();
    let slices = if layout.desc.dimension == larp_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
    let missing = (c.new.0..c.new.1.min(layout.desc.mips))
        .flat_map(|level| (0..slices).map(move |slice| (level, slice)))
        .filter(|p| !c.done.contains(p))
        .count();
    if missing > 0 {
        premise(PLACE, || {
            format!(
                "handle {handle:#x}: {missing} of the (level, slice) pieces of levels {}..{} it brings were in no read \
                 whole: not uploaded",
                c.new.0, c.new.1
            )
        });
    }
    // The levels it holds already, with nothing brought: no change.
    if c.new.0 == c.new.1 && r.shown.as_ref().is_some_and(|(first, ..)| *first == c.first) {
        return;
    }
    // Whether it will hold every piece of its levels, and their hashes.
    let mut whole = missing == 0;
    let mut hashes = c.hashes;
    let mut ops = Vec::new();
    let kept: Vec<u32> = (c.first..layout.desc.mips).filter(|l| !(c.new.0..c.new.1).contains(l)).collect();
    if !kept.is_empty() {
        match &r.shown {
            Some((_, old_shape, old)) => {
                whole &= r.shown_whole;
                let mut subresources = Vec::new();
                let mut lacking = 0;
                let mut bytes = 0;
                for &level in &kept {
                    for slice in 0..slices {
                        match (subresource(old_shape, old, level, slice), subresource(&shape, &hosted, level, slice)) {
                            (Some(from), Some(to)) => {
                                subresources.push((from, to));
                                bytes += footprint(hosted.desc(), to).map_or(0, |f| f.3);
                                if let Some(&h) = r.shown_hashes.as_ref().and_then(|h| h.get(&(level, slice))) {
                                    hashes.insert((level, slice), h);
                                }
                            }
                            _ => lacking += 1,
                        }
                    }
                }
                if lacking > 0 {
                    whole = false;
                    premise(PLACE, || format!("handle {handle:#x}: {lacking} pieces of the levels it keeps are not in its texture"));
                }
                add(CARD_COPIES, subresources.len() as u64);
                add(CARD_BYTES, bytes);
                if !subresources.is_empty() {
                    ops.push(Op::Copy { from: old.clone(), into: hosted.clone(), subresources });
                }
            }
            None => {
                whole = false;
                premise(PLACE, || {
                    format!("handle {handle:#x} keeps levels {kept:?} it never held (its first change brought none): not uploaded")
                });
            }
        }
    }
    exchange(handle, r, c.first, shape.clone(), hosted.clone(), ops);
    if c.new.0 < c.new.1 {
        crate::cardmem::read_change_done(c.opened.elapsed());
    }
    let hashes = kept_check().then(|| Arc::new(hashes));
    let indexed = match c.name {
        Some(name) if whole => store.enter(name, r.key, &hosted, hashes.clone()).then_some(name),
        _ => None,
    };
    if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
        store.release(old_name, old);
    }
    r.shown = Some((c.first, shape, hosted));
    (r.shown_name, r.shown_whole, r.shown_hashes) = (indexed, whole, hashes);
}

/// `hosted` (of `shape`, from title level `first`) is `handle`'s texture
/// from now on, after `ops`: the registry's entry and the ops under the
/// queue's lock, so a drain takes both or neither (its making of the
/// handle's slots finds the new entry). A texture no drain has sent waits
/// behind the handle's entry until the drain that takes these ops has
/// sent them (`crate::texevents::handle_shows`, `handle_sent`): that drain
/// finds it waiting, as the registry has it before the ops are queued.
fn exchange(handle: u64, r: &Record, first: u32, shape: Arc<Shape>, hosted: Arc<Hosted>, mut ops: Vec<Op>) {
    ops.push(Op::Shows { handle, hosted: hosted.clone() });
    add(EXCHANGED, 1);
    let mut ops_queued = OPS.lock().unwrap_or_else(|e| e.into_inner());
    crate::texevents::handle_shows(handle, r.key, first, shape, hosted);
    ops_queued.extend(ops);
    queued(&ops_queued);
}

/// A plain image of a texture's level ([`cpu_image`]: level 0;
/// [`level_image`]: the level asked for): tight rows (of blocks for a
/// block-compressed format), slices in order.
#[derive(Clone, Debug)]
pub struct CpuImage {
    pub bytes: std::sync::Arc<[u8]>,
    /// The level's width and height in texels, and its depth (a volume's)
    /// or slices.
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// The bytes of one row (of blocks) in `bytes`, and the rows of a slice.
    pub row_bytes: u32,
    pub rows: u32,
}

/// The plain image of level 0 kept for a handle handed out with
/// [`Range::cpu_read`]; none while level 0 has not been detiled for it.
pub fn cpu_image(handle: u64) -> Option<CpuImage> {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => r.cpu_image.clone(),
        Err(kind) => {
            premise(kind, || format!("cpu_image({handle:#x})"));
            None
        }
    })
}

// ---------------------------------------------------------------------------
// Kept textures (module comment).

/// Frames after a drop when its bytes are taken to be free space of the
/// heaps by the allocator's own count: the slots that showed the texture keep it for up to
/// `crate::texevents`' two frames of linger, and its memory goes when the
/// submissions running at the drop have finished (`crate::host::retire`).
const GOING_FRAMES: u64 = 3;

/// A texture of the store.
struct Stored {
    hosted: Arc<Hosted>,
    /// The description it is of: a name found with another is not taken.
    key: [u32; 14],
    /// The handles that show it and the open changes that took it; none:
    /// kept, at `since` in [`Store::kept`], of `bytes`.
    users: u32,
    since: u64,
    bytes: u64,
    /// With [`kept_check`]: its pieces' hashes.
    hashes: Option<Arc<Hashes>>,
}

/// Every complete mip texture on the card by its name (module comment,
/// "Kept textures"). Under the handles' lock.
#[derive(Default)]
struct Store {
    by_name: HashMap<Name, Stored>,
    /// The kept side, least recently kept first: by when, the name.
    kept: BTreeMap<u64, Name>,
    tick: u64,
    kept_bytes: u64,
    /// Bytes dropped that the system may count still: submissions started
    /// and the frame at the drop, the bytes.
    going: VecDeque<(u64, u64, u64)>,
    /// The frame of the last look at the card's memory ([`Store::trim`]).
    looked: u64,
    /// With `LARP_KEPT_MIPS_MB`: the most kept, as of that look ([`kept_limit`]).
    limit: Option<u64>,
    /// [`Store::limit`] is give-back mode's or a frame reset's
    /// ([`GIVE_BACK_KEPT`]), not the ceiling's.
    limit_small: bool,
    /// The names dropped last ([`DROPS_REMEMBERED`] at most) with when
    /// (`crate::cardmem::now_ms`), and their order: a change that does not
    /// find its name here was answered from the kept ones had the drop not
    /// been (counted, with how long after the drop).
    dropped: HashMap<Name, u64>,
    dropped_order: VecDeque<(Name, u64)>,
    /// With `LARP_KEPT_AGAIN=1` (`crate::keptagain`): the kept textures
    /// asked for again soon after their drop, passed over when they come up
    /// to be dropped.
    again: crate::keptagain::Guard,
    /// The frame of the last pass-over and the pass-overs in it
    /// ([`Store::pass_over`]).
    passes: (u64, usize),
}

/// The drops whose names [`Store::dropped`] remembers: about six minutes of
/// them at the 330 a second of a play of 70 minutes (12-15), 5 MB.
const DROPS_REMEMBERED: usize = 1 << 17;

/// Why a kept texture is dropped ([`Store::drop_oldest`]), for the count.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DropFor {
    /// The cache's own ceiling (`LARP_KEPT_MIPS_MB`, [`kept_limit`]).
    Ceiling,
    /// Give-back mode's or a frame reset's small cache ([`GIVE_BACK_KEPT`]).
    Small,
    /// The free space the card's target asks of the heaps, or no budget
    /// reported.
    Target,
    /// No budget reported: nothing is kept, and none is passed over
    /// ([`Store::pass_over`]). Counted as [`DropFor::Target`].
    NoBudget,
}

impl Store {
    /// The texture of `name` for a change of a handle of description `key`
    /// (texinfo `texinfo`, for the premise), now one of its users, with its
    /// hashes; none: not on the card (counted). `reads`: the change brings
    /// levels, which the title reads if this finds none; one that only lets
    /// levels go is then made by copies on the card, with no read
    /// ([`set_levels`]), and shows nothing late.
    fn find(
        &mut self,
        name: Name,
        key: &[u32; 14],
        texinfo: usize,
        reads: bool,
    ) -> Option<(Arc<Hosted>, Option<Arc<Hashes>>)> {
        let not_found = if reads { crate::cardmem::NOT_FOUND } else { crate::cardmem::NOT_FOUND_NO_READ };
        let Some(s) = self.by_name.get_mut(&name) else {
            add(NOT_FOUND, 1);
            crate::cardmem::add(not_found, 1);
            if let Some(ms) = self.back_after_drop(name, reads, crate::cardmem::now_ms()) {
                crate::cardmem::back_after_drop(ms);
            }
            if self.again.active() {
                let key = (name.path, name.index, name.first);
                if reads {
                    let limit = crate::keptagain::limit(self.kept.len());
                    self.again.asked(key, crate::cardmem::now_ms(), limit);
                } else {
                    self.again.forget(key);
                }
            }
            return None;
        };
        if s.key != *key {
            let other = s.key;
            premise(KEPT_OTHER_DESC, || {
                format!("{name:?} (texinfo {texinfo:#x}) asked for with description {key:x?}; the store's is of {other:x?}")
            });
            add(NOT_FOUND, 1);
            crate::cardmem::add(not_found, 1);
            return None;
        }
        if s.hosted.unmade() {
            add(NOT_FOUND, 1);
            crate::cardmem::add(not_found, 1);
            return None;
        }
        if s.users == 0 {
            self.kept.remove(&s.since);
            KEPT_COUNT.store(self.kept.len() as u64, Relaxed);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            add(FROM_KEPT, 1);
            crate::cardmem::add(crate::cardmem::FOUND_KEPT, 1);
        } else {
            add(FROM_SHOWN, 1);
            crate::cardmem::add(crate::cardmem::FOUND_SHOWN, 1);
        }
        s.users += 1;
        let found = (s.hosted.clone(), s.hashes.clone());
        if self.again.active() {
            self.again.found((name.path, name.index, name.first), crate::cardmem::now_ms());
            self.hold_share();
        }
        Some(found)
    }

    /// `hosted`, a complete texture of `name` that a handle shows from now
    /// on, made by a change that was not found: the store's, with that
    /// handle its user, unless a texture of the name has users already (it
    /// was read again while another was on its way: shown, not indexed). A
    /// kept one of the name is dropped for it.
    fn enter(&mut self, name: Name, key: [u32; 14], hosted: &Arc<Hosted>, hashes: Option<Arc<Hashes>>) -> bool {
        if let Some(s) = self.by_name.get(&name) {
            if s.users > 0 {
                add(NOT_INDEXED, 1);
                return false;
            }
            self.kept.remove(&s.since);
            KEPT_COUNT.store(self.kept.len() as u64, Relaxed);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            add(SUPERSEDED, 1);
        }
        self.by_name.insert(name, Stored { hosted: hosted.clone(), key, users: 1, since: 0, bytes: 0, hashes });
        self.hold_share();
        true
    }

    /// One user of `name`'s texture `hosted` lets it go (a handle released,
    /// another texture shown in its place, a found change discarded). With
    /// none left it is kept, if the host made it; else it leaves the store.
    fn release(&mut self, name: Name, hosted: &Arc<Hosted>) {
        let Some(s) = self.by_name.get_mut(&name).filter(|s| Arc::ptr_eq(&s.hosted, hosted)) else { return };
        s.users = s.users.saturating_sub(1);
        if s.users > 0 {
            return;
        }
        let Some(bytes) = s.hosted.bytes() else {
            self.by_name.remove(&name);
            return;
        };
        self.tick += 1;
        (s.since, s.bytes) = (self.tick, bytes);
        self.kept.insert(self.tick, name);
        KEPT_COUNT.store(self.kept.len() as u64, Relaxed);
        self.kept_bytes += bytes;
        add(KEPT_ENTERED, 1);
        self.trim();
    }

    /// Drops kept textures, least recently kept first, until the host
    /// textures' heaps have the free space the card's budget asks for
    /// (module comment, "The limit"; the bytes dropped whose textures may
    /// not have gone yet count as free). With no budget reported, nothing
    /// is kept. Looked at once a frame, at the first call of it: a frame
    /// keeps tens of textures and sends tens of submissions. With
    /// `LARP_KEPT_MIPS_MB` ([`kept_limit`]) no more than that is kept, held at
    /// every keep (a frame can keep tens).
    fn trim(&mut self) {
        if self.kept.is_empty() {
            return;
        }
        let frame = crate::frame::current();
        if self.again.active() {
            self.hold_share();
            crate::keptagain::HOLDING.store(self.again.holding() as u64, Relaxed);
        }
        if self.looked == frame {
            self.trim_to_limit(frame);
            return;
        }
        if self.again.active() {
            crate::keptagain::second();
        }
        self.limit_small = false;
        self.looked = frame;
        TRIM_FRAME.store(frame, Relaxed);
        let finished = crate::host::finished();
        self.going.retain(|&(started, at, _)| finished < started || frame < at + GOING_FRAMES);
        let Some(f) = crate::cardmem::figures() else {
            premise(KEPT_NO_BUDGET, || "the system reports no budget for the card's memory: nothing is kept".into());
            self.limit = kept_ceiling().map(|_| 0);
            while self.drop_oldest(frame, DropFor::NoBudget).is_some() {}
            return;
        };
        self.limit = kept_limit(f.target(), kept_ceiling());
        // (`LARP_COMMIT_PRESSURE=1`: little Windows commit headroom left cuts what is kept, [`crate::commitpressure`].)
        self.limit = crate::commitpressure::kept_under(self.limit, crate::commitpressure::level());
        // Give-back mode (`crate::cardmem::giving_back`): the kept textures
        // held at [`GIVE_BACK_KEPT`], and the free space asked of the heaps
        // the reserve only. Over the target the ask below is the whole excess
        // (1.1 GB in a tester's collapse, b21-vs-later.md 3.3), which drops
        // every kept texture each frame and frees nothing the system sees:
        // the heaps stay part-filled. Their free space goes back by the
        // compaction there.
        let giving_back = crate::cardmem::giving_back();
        if giving_back {
            self.limit_small = self.limit.is_none_or(|l| l > GIVE_BACK_KEPT);
            self.limit = Some(self.limit.map_or(GIVE_BACK_KEPT, |l| l.min(GIVE_BACK_KEPT)));
        }
        self.trim_to_limit(frame);
        let going: u64 = self.going.iter().map(|g| g.2).sum();
        let asked = if giving_back {
            f.reserve()
        } else {
            let whole = target_ask(f.used, f.target(), f.reserve(), None);
            let asked = target_ask(f.used, f.target(), f.reserve(), kept_room());
            if asked < whole {
                room_held(whole, asked);
            }
            asked
        };
        if asked == 0 {
            return;
        }
        let dedicated = crate::host::host().map_or(0, |h| h.adapter_memory());
        let Some(holes) = free_block_bytes(credits_holes(dedicated, kept_holes_switch()), crate::texheap::bytes) else {
            return;
        };
        let mut free = holes + going;
        let why = if giving_back { DropFor::Small } else { DropFor::Target };
        while free < asked {
            let Some(bytes) = self.drop_oldest(frame, why) else { break };
            free += bytes;
        }
    }

    /// With a limit ([`Store::limit`]): the least recently kept leave until the rest are
    /// under it.
    fn trim_to_limit(&mut self, frame: u64) {
        let Some(limit) = self.limit else { return };
        let why = if self.limit_small { DropFor::Small } else { DropFor::Ceiling };
        while self.kept_bytes > limit {
            if self.drop_oldest(frame, why).is_none() {
                break;
            }
        }
    }

    /// The least recently kept texture leaves the store (counted, by
    /// `why`): its bytes, none with nothing kept.
    fn drop_oldest(&mut self, frame: u64, why: DropFor) -> Option<u64> {
        if self.again.active() && why != DropFor::NoBudget {
            let (&since, &name) = self.kept.first_key_value()?;
            if self.pass_over(name, since, frame) {
                return Some(0);
            }
        }
        let (_, name) = self.kept.pop_first()?;
        KEPT_COUNT.store(self.kept.len() as u64, Relaxed);
        let s = self.by_name.remove(&name)?;
        self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
        self.going.push_back((crate::host::started(), frame, s.bytes));
        add(DROPPED, 1);
        add(DROPPED_BYTES, s.bytes);
        crate::cardmem::add(crate::cardmem::KEPT_DROPPED, 1);
        crate::cardmem::add(crate::cardmem::KEPT_DROPPED_BYTES, s.bytes);
        match why {
            DropFor::Ceiling => crate::cardmem::add(crate::cardmem::KEPT_DROPPED_CEILING, 1),
            DropFor::Small => crate::cardmem::add(crate::cardmem::KEPT_DROPPED_SMALL, 1),
            DropFor::Target | DropFor::NoBudget => {}
        }
        self.remember_drop(name, crate::cardmem::now_ms());
        if self.again.active() {
            self.again.dropped((name.path, name.index, name.first), crate::cardmem::now_ms());
            self.hold_share();
        }
        Some(s.bytes)
    }

    /// With `LARP_KEPT_AGAIN=1`: no more of the kept textures are protected
    /// than their share (`crate::keptagain::limit`).
    fn hold_share(&mut self) {
        if self.again.active() {
            self.again.hold_to(crate::keptagain::limit(self.kept.len()));
        }
    }

    /// With `LARP_KEPT_AGAIN=1`: whether the least recently kept texture
    /// `name`, kept at `since`, is protected and stays, kept as if new
    /// (`crate::keptagain`). Not with a limit of nothing, and no more times
    /// in a frame than textures are kept: the store's limits are held as
    /// before, a frame later at most, and every loop that drops ends.
    fn pass_over(&mut self, name: Name, since: u64, frame: u64) -> bool {
        if self.limit == Some(0) {
            return false;
        }
        if self.passes.0 != frame {
            self.passes = (frame, 0);
        }
        if self.passes.1 >= self.kept.len() {
            return false;
        }
        self.hold_share();
        let Some(bytes) = self.by_name.get(&name).map(|s| s.bytes) else {
            return false;
        };
        if !self.again.pass_over((name.path, name.index, name.first), bytes, crate::cardmem::now_ms()) {
            return false;
        }
        self.passes.1 += 1;
        self.kept.remove(&since);
        self.tick += 1;
        let tick = self.tick;
        if let Some(s) = self.by_name.get_mut(&name) {
            s.since = tick;
        }
        self.kept.insert(tick, name);
        true
    }

    /// A change of `name` found no texture of it at `now`: the ms since the
    /// name's drop from the kept ones, if it is remembered and the change
    /// `reads` (a kept texture had saved those reads, and the time the
    /// handle shows its coarser levels while they are on their way). A
    /// change that only lets levels go costs copies on the card and shows
    /// nothing late: not counted. The drop is forgotten either way, the
    /// name's texture is made again.
    fn back_after_drop(&mut self, name: Name, reads: bool, now: u64) -> Option<u64> {
        let at = self.dropped.remove(&name)?;
        reads.then(|| now.saturating_sub(at))
    }

    /// `name` was dropped at `at`: remembered among the last
    /// [`DROPS_REMEMBERED`] ([`Store::dropped`]).
    fn remember_drop(&mut self, name: Name, at: u64) {
        self.dropped.insert(name, at);
        self.dropped_order.push_back((name, at));
        while self.dropped_order.len() > DROPS_REMEMBERED {
            let Some((old, old_at)) = self.dropped_order.pop_front() else { break };
            // (Not one dropped again since: that drop is later in the order.)
            if self.dropped.get(&old) == Some(&old_at) {
                self.dropped.remove(&old);
            }
        }
    }
}

/// The most bytes of kept textures in give-back mode ([`Store::trim`]).
const GIVE_BACK_KEPT: u64 = 64 << 20;

/// `LARP_KEPT_MIPS_MB` (upstream #889 and #1256; defaults to `auto`): `auto` (the default),
/// the most kept is the card's target over 24, clamped to 128..=512 MiB (~280–320 MiB on
/// 8 GB cards, 512 MiB on large cards); `<n>`, n MiB; `none`/`off`/`unlimited`, no limit
/// beyond the card's budget ([`Store::trim`]). Held at every keep so moving through the
/// world cannot grow kept mip textures without bound.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ceiling {
    Auto,
    Mb(u64),
}

fn parse_kept_ceiling(value: Option<&str>) -> Option<Ceiling> {
    let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Some(Ceiling::Auto);
    };
    if v.eq_ignore_ascii_case("none")
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("unlimited")
    {
        return None;
    }
    if v.eq_ignore_ascii_case("auto") {
        return Some(Ceiling::Auto);
    }
    Some(v.parse().ok().map_or(Ceiling::Auto, Ceiling::Mb))
}

fn kept_ceiling() -> Option<Ceiling> {
    static CEILING: std::sync::OnceLock<Option<Ceiling>> = std::sync::OnceLock::new();
    *CEILING.get_or_init(|| {
        let raw = std::env::var("LARP_KEPT_MIPS_MB").ok();
        let c = parse_kept_ceiling(raw.as_deref());
        match c {
            Some(c) => tracing::info!(ceiling = ?c, "mip textures: kept ceiling active (LARP_KEPT_MIPS_MB; set 'none' to disable)"),
            None => tracing::info!("mip textures: kept ceiling disabled (LARP_KEPT_MIPS_MB=none)"),
        }
        c
    })
}

/// The free space the card's target asks of the streamed textures' heaps
/// ([`Store::trim`]), which kept textures are dropped for: what the textures
/// of the next frames take (`reserve`) less what the heaps may still grow by
/// under the target, and, past the target, the excess besides.
///
/// `room` (`LARP_KEPT_ROOM_MB`, [`kept_room`]): no more than that is asked.
/// A dropped kept texture is free space of a heap that stays, so the drop
/// lowers nothing the system counts: past the target the whole ask is never
/// met, and every texture is dropped the frame after it is kept. A tester's
/// 16 GB card (build 49, 12-15) spent 128 of its 204 minutes so: the use
/// within 0.9 GB of the target or past it, 545 to 1,050 MB free in these
/// heaps, the kept textures at 0 to 200 MB, 6.2 million drops for the target
/// and 3.7 million reads of a texture dropped under 10 s before. What a
/// placement needs is room in the heaps there are, and that is `room`.
fn target_ask(used: u64, target: u64, reserve: u64, room: Option<u64>) -> u64 {
    let asked = used.saturating_add(reserve).saturating_sub(target);
    room.map_or(asked, |r| asked.min(r))
}

/// `LARP_KEPT_ROOM_MB` as set: a number of MB over 0; anything else: off.
fn parse_kept_room(value: Option<&str>) -> Option<u64> {
    value?.trim().parse::<u64>().ok().filter(|&mb| mb > 0).map(|mb| mb.saturating_mul(1 << 20))
}

/// `LARP_KEPT_ROOM_MB=<n>` (off by default: as before): the most free space
/// the card's target asks of the streamed textures' heaps ([`target_ask`]),
/// in bytes. Read once, said once.
fn kept_room() -> Option<u64> {
    static ROOM: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *ROOM.get_or_init(|| {
        let room = parse_kept_room(std::env::var("LARP_KEPT_ROOM_MB").ok().as_deref());
        if let Some(r) = room {
            tracing::info!(
                "mip textures: the card's target asks at most {} MB of free space of the streamed textures' heaps \
                 (LARP_KEPT_ROOM_MB): kept textures are dropped for the target until the heaps have that, not until \
                 they have the reserve and the whole excess over the target",
                r >> 20
            );
        }
        room
    })
}

/// Looks at which [`kept_room`] held the ask under what the target asked
/// before, the most of those asks and of the asks made instead, in bytes,
/// and when the line was last said ([`room_held`]).
static ROOM_HELD: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// How often [`room_held`]'s line is said, in ms.
const ROOM_LINE_MS: u64 = 60_000;

/// A look asked `asked` of the heaps where the target asked `whole` before
/// (`LARP_KEPT_ROOM_MB`): counted, and said once a minute.
fn room_held(whole: u64, asked: u64) {
    ROOM_HELD[0].fetch_add(1, Relaxed);
    ROOM_HELD[1].fetch_max(whole, Relaxed);
    ROOM_HELD[2].fetch_max(asked, Relaxed);
    let now = crate::cardmem::now_ms();
    let last = ROOM_HELD[3].load(Relaxed);
    if now.saturating_sub(last) < ROOM_LINE_MS || ROOM_HELD[3].compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let looks = ROOM_HELD[0].swap(0, Relaxed);
    let whole = ROOM_HELD[1].swap(0, Relaxed);
    let asked = ROOM_HELD[2].swap(0, Relaxed);
    tracing::info!("{}", room_line(looks, whole, asked));
}

/// [`room_held`]'s line.
fn room_line(looks: u64, whole: u64, asked: u64) -> String {
    format!(
        "mip textures: kept textures' room (LARP_KEPT_ROOM_MB): since the last line {looks} looks asked the streamed \
         textures' heaps for {} MB of free space at most where the target asked up to {} MB before",
        asked >> 20,
        whole >> 20
    )
}

#[cfg(test)]
mod kept_room_tests {
    use super::{parse_kept_room, room_line, target_ask};

    const MB: u64 = 1 << 20;

    /// Off unless a number of MB over 0 is named.
    #[test]
    fn off_unless_a_size_is_named() {
        assert_eq!(parse_kept_room(None), None);
        assert_eq!(parse_kept_room(Some("")), None);
        assert_eq!(parse_kept_room(Some("0")), None);
        assert_eq!(parse_kept_room(Some("on")), None);
        assert_eq!(parse_kept_room(Some("-4")), None);
        assert_eq!(parse_kept_room(Some(" 256 ")), Some(256 * MB));
        assert_eq!(parse_kept_room(Some("128")), Some(128 * MB));
    }

    /// With the switch off the ask is what it was: nothing while the use and
    /// the reserve fit under the target, then what they pass it by.
    #[test]
    fn off_the_ask_is_the_reserve_and_the_excess() {
        let (target, reserve) = (13_411 * MB, 894 * MB);
        assert_eq!(target_ask(10_893 * MB, target, reserve, None), 0);
        assert_eq!(target_ask(target - reserve, target, reserve, None), 0);
        assert_eq!(target_ask(13_000 * MB, target, reserve, None), 483 * MB);
        assert_eq!(target_ask(target, target, reserve, None), reserve);
        // The tester's last line: 212 MB past the target.
        assert_eq!(target_ask(13_623 * MB, target, reserve, None), 1_106 * MB);
    }

    /// With it on the ask rises as before up to the room and stays there,
    /// however far the use is past the target.
    #[test]
    fn on_the_ask_stops_at_the_room() {
        let (target, reserve, room) = (13_411 * MB, 894 * MB, Some(256 * MB));
        assert_eq!(target_ask(10_893 * MB, target, reserve, room), 0);
        assert_eq!(target_ask(12_617 * MB, target, reserve, room), 100 * MB);
        assert_eq!(target_ask(13_000 * MB, target, reserve, room), 256 * MB);
        assert_eq!(target_ask(13_623 * MB, target, reserve, room), 256 * MB);
        assert_eq!(target_ask(u64::MAX, target, reserve, room), 256 * MB);
        // A room over the reserve changes nothing under the target.
        assert_eq!(target_ask(target, target, reserve, Some(2_048 * MB)), reserve);
    }

    /// The tester's last line (22:06, build 49): 766 MB free in the heaps
    /// and nothing kept. Before, the target asked 1,106 MB, so whatever was
    /// kept was dropped; with a room of 256 MB the heaps have 510 MB over it,
    /// which is what may stay kept.
    #[test]
    fn the_testers_heaps_had_the_room() {
        let (used, target, reserve, free) = (13_623 * MB, 13_411 * MB, 894 * MB, 766 * MB);
        assert!(free < target_ask(used, target, reserve, None));
        let asked = target_ask(used, target, reserve, Some(256 * MB));
        assert!(free >= asked);
        assert_eq!(free - asked, 510 * MB);
    }

    #[test]
    fn the_line_names_both_asks() {
        let line = room_line(1_600, 1_106 * MB, 256 * MB);
        assert!(line.contains("1600 looks"));
        assert!(line.contains("256 MB of free space at most"));
        assert!(line.contains("up to 1106 MB before"));
    }
}

/// The most the store keeps for the card's `target` under ceiling `c` ([`Ceiling`]).
fn kept_limit(target: u64, c: Option<Ceiling>) -> Option<u64> {
    match c? {
        Ceiling::Auto => Some((target / 24).clamp(128 << 20, 512 << 20)),
        Ceiling::Mb(mb) => Some(mb.saturating_mul(1 << 20)),
    }
}

#[cfg(test)]
mod dropped_names_tests {
    use super::{DROPS_REMEMBERED, Name, Store};

    /// The store remembers the last drops only, and of a name dropped twice
    /// the later drop.
    #[test]
    fn the_last_drops_are_remembered_with_their_latest_time() {
        let name = |index: u32| Name { path: 7, index, first: 0 };
        let mut store = Store::default();
        store.remember_drop(name(0), 10);
        store.remember_drop(name(1), 11);
        // Dropped again later: the later time, and it outlives the first
        // drop's place in the order.
        store.remember_drop(name(0), 500);
        for i in 0..DROPS_REMEMBERED as u32 - 2 {
            store.remember_drop(name(100 + i), 600);
        }
        // One more than is remembered: the first drop of name 0 left the
        // order, and its later drop stays.
        assert_eq!(store.dropped_order.len(), DROPS_REMEMBERED);
        assert_eq!(store.dropped.get(&name(0)), Some(&500));
        assert_eq!(store.dropped.get(&name(1)), Some(&11));
        store.remember_drop(name(2), 700);
        assert_eq!(store.dropped.get(&name(1)), None, "older than the last drops remembered");
        assert_eq!(store.dropped.get(&name(0)), Some(&500));
        store.remember_drop(name(3), 701);
        assert_eq!(store.dropped.get(&name(0)), None);
        assert_eq!(store.dropped.len(), DROPS_REMEMBERED);
        assert_eq!(store.dropped_order.len(), DROPS_REMEMBERED);
    }

    /// Only a change that reads levels counts as a texture asked for again
    /// after its drop: one that lets levels go is made by copies on the
    /// card and shows nothing late. Either forgets the drop.
    #[test]
    fn only_a_change_that_reads_counts_as_back_after_a_drop() {
        let name = |index: u32| Name { path: 7, index, first: 2 };
        let mut store = Store::default();
        store.remember_drop(name(0), 1_000);
        store.remember_drop(name(1), 1_000);
        assert_eq!(store.back_after_drop(name(0), true, 4_500), Some(3_500));
        assert_eq!(store.back_after_drop(name(0), true, 5_000), None, "made again: no drop to come back from");
        assert_eq!(store.back_after_drop(name(1), false, 4_500), None, "no read: nothing late");
        assert_eq!(store.back_after_drop(name(1), true, 5_000), None, "forgotten by the change that made it again");
        assert_eq!(store.back_after_drop(name(2), true, 5_000), None, "never dropped");
    }
}

#[cfg(test)]
mod kept_again_tests {
    // Ported from larp-more-better crates/larp-gpu/src/mips.rs (v0.5.1, 09feacd),
    // GPL-3.0-or-later: the store's tests, fitted to this store; and this tree's own.
    use super::{DropFor, Hosted, Name, Store, Stored};
    use crate::keptagain::{Guard, PROTECTED_SHARE, limit};

    fn n(path: u32) -> Name {
        Name { path, index: 0, first: 0 }
    }

    fn stored(store: &mut Store, name: Name, users: u32, bytes: u64) {
        store.tick += 1;
        let since = if users == 0 { store.tick } else { 0 };
        store.by_name.insert(name, Stored { hosted: Hosted::for_test(), key: [0; 14], users, since, bytes, hashes: None });
        if users == 0 {
            store.kept.insert(since, name);
            store.kept_bytes += bytes;
        }
    }

    /// Four kept textures, 0 the least recently kept, of which 0 was
    /// dropped before and asked for again a second later.
    fn four_with_the_oldest_asked_again(on: bool) -> Store {
        let mut store = Store { again: Guard::forced(on), limit: Some(64 << 20), ..Store::default() };
        store.again.dropped((0, 0, 0), 0);
        store.again.asked((0, 0, 0), 1_000, limit(4));
        for path in 0..4 {
            stored(&mut store, n(path), 0, 1 << 20);
        }
        store
    }

    /// Off (the default): the least recently kept goes, as before, whatever
    /// the guard holds.
    #[test]
    fn off_the_least_recently_kept_goes_first() {
        let mut store = four_with_the_oldest_asked_again(false);
        assert_eq!(store.drop_oldest(1, DropFor::Ceiling), Some(1 << 20));
        assert!(!store.by_name.contains_key(&n(0)));
        assert_eq!(store.kept.values().copied().collect::<Vec<_>>(), vec![n(1), n(2), n(3)]);
        assert_eq!(store.kept_bytes, 3 << 20);
    }

    /// On: the one asked for again soon is kept as if new and the next goes.
    #[test]
    fn on_one_asked_again_soon_is_passed_over_and_the_next_goes() {
        let mut store = four_with_the_oldest_asked_again(true);
        assert_eq!(store.drop_oldest(1, DropFor::Ceiling), Some(0), "passed over: nothing freed by this call");
        assert_eq!(store.kept.values().copied().collect::<Vec<_>>(), vec![n(1), n(2), n(3), n(0)]);
        assert_eq!(store.by_name[&n(0)].since, store.tick);
        assert_eq!(store.drop_oldest(1, DropFor::Ceiling), Some(1 << 20));
        assert!(store.by_name.contains_key(&n(0)));
        assert!(!store.by_name.contains_key(&n(1)));
        assert_eq!(store.kept_bytes, 3 << 20);
    }

    /// The limits hold: a limit under the protected bytes is reached in the
    /// same call, and with no budget or a limit of nothing none is passed over.
    #[test]
    fn on_the_limits_are_held_as_before() {
        let mut store = four_with_the_oldest_asked_again(true);
        store.limit = Some(0);
        store.trim_to_limit(1);
        assert!(store.kept.is_empty());
        assert_eq!(store.kept_bytes, 0);

        let mut store = four_with_the_oldest_asked_again(true);
        assert_eq!(store.drop_oldest(1, DropFor::NoBudget), Some(1 << 20));
        assert!(!store.by_name.contains_key(&n(0)));

        let mut store = Store { again: Guard::forced(true), limit: Some(1 << 20), ..Store::default() };
        for path in 0..4 {
            store.again.dropped((path, 0, 0), 0);
            store.again.asked((path, 0, 0), 1, 4);
            stored(&mut store, n(path), 0, 1 << 20);
        }
        store.trim_to_limit(1);
        assert_eq!(store.kept_bytes, 1 << 20, "every one protected: the limit is reached all the same");
    }

    /// A miss that reads earns protection; one that does not forgets the drop.
    #[test]
    fn only_a_miss_that_reads_earns_protection() {
        let mut store = Store { again: Guard::forced(true), limit: Some(64 << 20), ..Store::default() };
        for path in 0..8 {
            stored(&mut store, n(path), 0, 1 << 20);
        }
        store.drop_oldest(1, DropFor::Ceiling);
        store.drop_oldest(1, DropFor::Ceiling);
        assert!(store.find(n(0), &[0; 14], 0, true).is_none());
        assert_eq!(store.again.holding(), 1);
        assert!(store.find(n(1), &[0; 14], 0, false).is_none());
        assert!(store.find(n(1), &[0; 14], 0, true).is_none());
        assert_eq!(store.again.holding(), 1, "its drop was forgotten by the miss that did not read");

        let mut off = Store { again: Guard::forced(false), limit: Some(64 << 20), ..Store::default() };
        stored(&mut off, n(0), 0, 1 << 20);
        off.drop_oldest(1, DropFor::Ceiling);
        assert!(off.find(n(0), &[0; 14], 0, true).is_none());
        assert_eq!(off.again.holding(), 0, "off: nothing is noted");
    }

    #[test]
    fn protections_shrink_with_the_kept_textures_a_find_takes_out() {
        let mut store = Store { again: Guard::forced(true), ..Store::default() };
        for path in 0..8 {
            stored(&mut store, n(path), 0, 1 << 20);
            store.again.dropped((path, 0, 0), 0);
            store.again.asked((path, 0, 0), 1, limit(8));
        }
        assert_eq!(store.again.holding(), 6);
        for path in 0..4 {
            assert!(store.find(n(path), &[0; 14], 0, true).is_some());
            assert!(store.again.holding() <= limit(store.kept.len()));
        }
        assert_eq!(store.kept.len(), 4);
        assert_eq!(store.again.holding(), 3);
    }

    #[test]
    fn protected_kept_textures_never_pass_three_quarters_and_one_pass_over_each_a_frame() {
        let mut store = Store { again: Guard::forced(true), limit: Some(64 << 20), ..Store::default() };
        for path in 0..8 {
            let key = (path, 0, 0);
            store.again.dropped(key, 0);
            store.again.asked(key, 1, limit(8));
        }
        assert_eq!(store.again.holding(), 6);
        assert!(store.again.holding() * PROTECTED_SHARE.1 <= 8 * PROTECTED_SHARE.0);
        for path in 0..8 {
            stored(&mut store, n(path), 0, 1 << 20);
        }
        let frame = 5;
        let mut passes = 0;
        let mut drops = 0;
        while drops < 8 {
            let Some(bytes) = store.drop_oldest(frame, DropFor::Target) else { break };
            if bytes == 0 {
                passes += 1;
            } else {
                drops += 1;
            }
            assert!(passes <= 8, "pass-overs a frame are bounded by the kept count");
            assert!(store.again.holding() <= limit(store.kept.len()), "the share follows the kept count");
        }
        assert!(store.kept.is_empty());
        assert!(passes <= 8);
        assert_eq!(drops, 8);
    }
}

#[cfg(test)]
mod kept_ceiling_tests {
    use super::{Ceiling, kept_limit, parse_kept_ceiling};

    #[test]
    fn the_kept_ceiling_defaults_to_auto_and_scales_with_the_target() {
        assert_eq!(parse_kept_ceiling(None), Some(Ceiling::Auto));
        assert_eq!(parse_kept_ceiling(Some("lots")), Some(Ceiling::Auto));
        assert_eq!(parse_kept_ceiling(Some(" AUTO ")), Some(Ceiling::Auto));
        assert_eq!(parse_kept_ceiling(Some("none")), None);
        assert_eq!(parse_kept_ceiling(Some(" OFF ")), None);
        assert_eq!(parse_kept_ceiling(Some("unlimited")), None);
        assert_eq!(parse_kept_ceiling(Some("256")), Some(Ceiling::Mb(256)));
        assert_eq!(kept_limit(7680 << 20, None), None);
        assert_eq!(kept_limit(0, Some(Ceiling::Auto)), Some(128 << 20));
        assert_eq!(kept_limit(7680 << 20, Some(Ceiling::Auto)), Some(320 << 20));
        assert_eq!(kept_limit(u64::MAX, Some(Ceiling::Auto)), Some(512 << 20));
        assert_eq!(kept_limit(7680 << 20, Some(Ceiling::Mb(0))), Some(0));
        assert_eq!(kept_limit(7680 << 20, Some(Ceiling::Mb(1024))), Some(1024 << 20));
    }
}

/// The bytes of the kept textures (`crate::hostmem`'s line), under the
/// handles' lock.
pub(crate) fn kept_bytes() -> u64 {
    with_mips(|m| m.store.kept_bytes)
}

/// Kept textures ([`Store::kept`]'s length) and the frame of the store's last look at the
/// card's memory ([`Store::trim`]), mirrored for [`submission`]: with nothing kept, or looked
/// in this frame already, a submission takes no lock (DelusionFix #615).
static KEPT_COUNT: AtomicU64 = AtomicU64::new(0);
static TRIM_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);

/// The store's look at the card's memory once a submission
/// (`Host::mips_send`): once a frame, with anything kept ([`Store::trim`]).
pub(crate) fn submission() {
    if KEPT_COUNT.load(Relaxed) == 0 || TRIM_FRAME.load(Relaxed) == crate::frame::current() {
        return;
    }
    with_mips(|m| m.store.trim());
}

/// Diagnostics builds with `LARP_KEPT_CHECK=1` (read once): a change
/// answered from the store is still read and detiled as before, and the
/// hash of each piece it detiles is compared with the hash of what filled
/// the found texture there ([`Stored::hashes`], made at its fill and
/// carried through the card copies of the levels a change keeps). The
/// found texture is the one shown all the same.
fn kept_check() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("LARP_KEPT_CHECK").is_some_and(|v| v == "1"))
    }
    #[cfg(not(feature = "diagnostics"))]
    false
}

/// How many differences [`compare`] says, each with its piece.
const DIFFERENCES_SAID: u64 = 8;
static DIFFERENCES: AtomicU64 = AtomicU64::new(0);

/// The pieces a read for the check detiled (`hashes`) against what filled
/// the found texture: counted compared and different, the first few said.
fn compare(check: &Check, handle: u64, hashes: &[((u32, u32), u64)]) {
    for &((level, slice), hash) in hashes {
        let Some(&(expected, kind, shifted)) = check.expected.as_ref().and_then(|e| e.get(&(level, slice))) else {
            add(CHECK_UNCOMPARED, 1);
            continue;
        };
        add(CHECK_COMPARED, 1);
        if expected == hash {
            continue;
        }
        add(CHECK_DIFFERENT, 1);
        let what = || {
            format!(
                "{:?}: level {level} slice {slice} read by handle {handle:#x} ({:?}, shifted {}) differs from what filled \
                 the found texture there (read by a handle {kind:?}, shifted {shifted})",
                check.name, check.kind, check.shifted
            )
        };
        if DIFFERENCES.fetch_add(1, Relaxed) < DIFFERENCES_SAID {
            tracing::debug!("kept mip textures: the check: {}", what());
        }
        premise(KEPT_DIFFERENT, what);
    }
}

// ---------------------------------------------------------------------------
// Loaded handles.

/// A loaded texture at its place (`tex_init_loaded_q`, replaced whole in
/// the front end): what [`hand_out_loaded`] takes.
#[derive(Clone, Copy, Debug)]
pub struct Loaded {
    /// The title's texture object (its address: a name for the
    /// diagnostics).
    pub texture: usize,
    /// The console description as it stands when the title creates the
    /// texture's resource (the level count cut to what its bytes hold).
    pub desc: [u32; 14],
    /// The texture's bytes in title memory, whole there (a resource's
    /// chunks are read before its place), and their size.
    pub memory: usize,
    pub size: u64,
}

/// A loaded handle's own part of its record.
struct Loading {
    /// The texture's memory field names the handle ([`field_names`]), and
    /// whether the front end has said so once (before that the handle lives
    /// whatever names it: the title is creating its resource).
    field: bool,
    told: bool,
    /// The layer's resource objects at the handle that live
    /// (`crate::resource` `at_handle`).
    objects: u32,
    /// Its upload while the drain has not sent it ([`sent`]): where
    /// [`level_image`] reads its levels; and whether the drain has sent its
    /// upload and exchange (its texture is in its resting state from then).
    unsent: Option<Unsent>,
    sent: bool,
}

/// A loaded handle's upload memory, kept until its upload is on the queue.
struct Unsent {
    /// Keeps the memory mapped; [`level_image`] takes a clone of it, so it
    /// can read the rows after letting the handles' lock go.
    buffer: ID3D12Resource,
    /// The mapping's start: the footprints' offsets are from there.
    base: *const u8,
    copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
}
// SAFETY: the mapping of a live upload buffer the card only reads. The
// detiling has written it whole before the record is published, and the
// memory is a buffer of its own or a cut of an arena that only grows
// (`crate::texevents::upload_memory`): no later cut writes these bytes, so
// a reader holding a clone of `buffer` may read them with no lock.
unsafe impl Send for Unsent {}

thread_local! {
    /// The loaded textures handed out on this thread since its last place
    /// ended ([`placed_pages`]): handle, memory, bytes.
    static NOTES: std::cell::RefCell<Vec<(u64, usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A handle for loaded texture `l`, its texture complete at once: the bytes
/// at `l.memory` are detiled here, on the calling thread, into upload
/// memory by the full layout of `l.desc` (the levels and places the texture
/// events take for the description, `crate::texevents::handle_shape`), and
/// their upload is queued for the next submission's drain; the handle shows
/// that texture from now on, and its level set never changes. The texture
/// rests in the shader-read and copy-source states
/// (`crate::texevents::Hosted::for_loaded`). Its range is noted for this
/// thread's place ([`placed_pages`]). Never 0.
pub fn hand_out_loaded(l: &Loaded) -> u64 {
    let _zone = larp_tracy::zone!("mips: a loaded texture handed out");
    add(LOADED_HANDED, 1);
    let key = crate::resource::placed_desc_key(&l.desc);
    let shape = crate::texevents::handle_shape(&key, 0);
    let hosted = shape.as_deref().and_then(Hosted::for_loaded);
    let texture = l.texture;
    let range = Range {
        kind: Kind::Whole,
        texinfo: l.texture,
        class: 0,
        desc: l.desc,
        first: 0,
        size: l.size,
        cpu_read: false,
        shifted: false,
        content: None,
    };
    let mut record = Record {
        range,
        key,
        shown: None,
        shown_name: None,
        shown_whole: false,
        shown_hashes: None,
        target: 0,
        changes: VecDeque::new(),
        next_change: 0,
        cpu_slices: BTreeMap::new(),
        cpu_image: None,
        loaded: Some(Box::new(Loading { field: false, told: false, objects: 0, unsent: None, sent: false })),
    };
    let mut ops = Vec::new();
    match (&shape, &hosted) {
        (Some(shape), Some(hosted)) if l.memory != 0 && l.size != 0 => {
            // SAFETY: the texture's bytes, which the title's own constructor
            // gave the card as its memory: committed and readable, written
            // by the storage read before the place.
            let bytes = unsafe { std::slice::from_raw_parts(l.memory as *const u8, l.size as usize) };
            let mips = shape.layout().desc.mips;
            let d = detile(shape, hosted, (0, mips), 0, bytes, false, None, LOADED_BYTES, false);
            let layout = shape.layout();
            let slices = if layout.desc.dimension == larp_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
            let missing = (mips * slices) as usize - d.done.len().min((mips * slices) as usize);
            if d.misplaced || missing > 0 {
                premise(PLACE, || {
                    format!(
                        "loaded texture {texture:#x}: {missing} of its (level, slice) pieces are not in its {:#x} bytes \
                         where the layout puts them (size {:#x}): not uploaded",
                        l.size, layout.size
                    )
                });
            }
            if let Some(Op::Upload { buffer, copies, .. }) = &d.upload
                && let Some(loading) = record.loaded.as_mut()
            {
                loading.unsent = Some(Unsent { buffer: buffer.clone(), base: d.base, copies: copies.clone() });
            }
            ops.extend(d.upload);
            ops.push(Op::Shows { handle: 0, hosted: hosted.clone() });
            record.shown = Some((0, shape.clone(), hosted.clone()));
        }
        _ => premise(PLACE, || {
            format!(
                "the layout library knows no console layout of loaded texture {texture:#x}'s description, or it has \
                 no bytes: it is not uploaded"
            )
        }),
    }
    let handle = with_mips(|m| {
        let handle = insert(m, record);
        if handle == HANDLE {
            return handle;
        }
        // The entry and the ops under the queue's lock, as at a change's
        // completion: a drain takes both or neither.
        if let (Some(shape), Some(hosted)) = (&shape, &hosted)
            && let Some(Op::Shows { handle: h, .. }) = ops.last_mut()
        {
            *h = handle;
            let mut ops_queued = OPS.lock().unwrap_or_else(|e| e.into_inner());
            crate::texevents::handle_shows(handle, key, 0, shape.clone(), hosted.clone());
            ops_queued.extend(ops);
            queued(&ops_queued);
        }
        handle
    });
    if handle != HANDLE {
        NOTES.with(|n| n.borrow_mut().push((handle, l.memory, l.size as usize)));
    }
    handle
}

/// Whether `handle` is a loaded handle that lives.
pub fn is_loaded(handle: u64) -> bool {
    with_mips(|m| record(m, handle).is_ok_and(|r| r.loaded.is_some()))
}

/// Whether the texture's memory field names loaded handle `handle`: true
/// when `tex_create_d3d_resource` has returned and kept it there, false
/// when it has not (it kept 0, or took a committed way) and from the
/// replaced `tex_release`. The handle is released when neither the field
/// nor an object of the layer's names it any more; one that nothing names
/// when the front end first says is counted. Idempotent; a handle of the
/// other kind, or one not known, is left alone.
pub fn field_names(handle: u64, names: bool) {
    with_mips(|m| {
        let Ok(r) = record(m, handle) else { return };
        let Some(l) = r.loaded.as_mut() else { return };
        let first = !l.told;
        l.told = true;
        l.field = names;
        if l.field || l.objects > 0 {
            return;
        }
        if first {
            add(UNNAMED, 1);
        }
        add(LOADED_RELEASED, 1);
        free(m, handle);
    });
}

/// The answer to an object asked for at a handle (`crate::resource`
/// `create_at_address`, device method 0x428).
pub(crate) enum AtHandle {
    /// A mip handle, or one not known: success with no object, as before.
    Mip,
    /// A loaded handle: an object whose texture is this one, in this
    /// resting state (a host resource state).
    Loaded(ID3D12Resource, u32),
    /// Refused (said).
    Refused,
}

/// An object of description `words` in initial layout `layout` (the title's
/// barrier layout) asked for at `handle`. At a loaded handle the object
/// names the handle from here until [`object_gone`] (also when its texture
/// cannot be made: then it is gone here).
pub(crate) fn object_asked(handle: u64, words: &[u32; 14], layout: u32) -> AtHandle {
    let hosted = with_mips(|m| {
        let r = match record(m, handle) {
            Ok(r) => r,
            Err(kind) => {
                add(OBJECTS_ASKED, 1);
                premise(kind, || format!("a resource object asked for at {handle:#x}"));
                return Err(AtHandle::Mip);
            }
        };
        if r.loaded.is_none() {
            add(OBJECTS_ASKED, 1);
            return Err(AtHandle::Mip);
        }
        let texinfo = r.range.texinfo;
        // The description's layout word (11) names how the memory at the
        // address is tiled. The title leaves it 0 where the place named
        // one, in the place's own tracked path (`tex_create_d3d_resource`,
        // its description made with no swizzle allowed, 0x14193E066) and in
        // the promotion of a placed texture
        // (`tex_ensure_d3d_resource_at_address` 0x1456F7FC0): the object is
        // of the same texels, which the handle's texture holds detiled, so
        // a 0 there is the handle's own.
        let mut asked = crate::resource::placed_desc_key(words);
        if asked[11] == 0 {
            asked[11] = r.key[11];
        }
        if asked != r.key {
            premise(OTHER_DESC, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x} (texture {texinfo:#x}) with description \
                     {words:x?}, not the handle's {:x?}: refused",
                    r.key
                )
            });
            return Err(AtHandle::Refused);
        }
        // The layouts that write: render target, unordered access, depth
        // write, copy and resolve destination, and the queue-specific
        // unordered access and copy destination ones.
        const WRITES: [u32; 9] = [2, 3, 4, 8, 10, 20, 23, 26, 29];
        if WRITES.contains(&layout) {
            premise(LAYOUT, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x} (texture {texinfo:#x}) in layout {layout}, \
                     which writes"
                )
            });
        }
        let Some((_, _, hosted)) = r.shown.clone() else {
            premise(PLACE, || format!("a resource object asked for at loaded handle {handle:#x}, which has no texture: refused"));
            return Err(AtHandle::Refused);
        };
        if let Some(l) = r.loaded.as_mut() {
            l.objects += 1;
        }
        Ok(hosted)
    });
    let hosted = match hosted {
        Ok(hosted) => hosted,
        Err(answer) => return answer,
    };
    // Made outside the handles' lock (the object names the handle already,
    // so it lives meanwhile).
    match hosted.texture(crate::texevents::Maker::Slot) {
        Some(texture) => {
            add(OBJECTS_MADE, 1);
            AtHandle::Loaded(texture, hosted.rest().0 as u32)
        }
        None => {
            premise(PLACE, || format!("a resource object asked for at loaded handle {handle:#x}, whose texture the host did not make: refused"));
            object_gone(handle);
            AtHandle::Refused
        }
    }
}

/// The layer's object at loaded handle `handle` is gone (the title's last
/// Release landed, or the object was refused): it names the handle no
/// more.
pub(crate) fn object_gone(handle: u64) {
    with_mips(|m| {
        let Ok(r) = record(m, handle) else { return };
        let Some(l) = r.loaded.as_mut() else { return };
        l.objects = l.objects.saturating_sub(1);
        if !l.told || l.field || l.objects > 0 {
            return;
        }
        add(LOADED_RELEASED, 1);
        free(m, handle);
    });
}

/// The title mapped the layer's object at loaded handle `handle`: it is
/// given the handle, which faults where it is used as an address.
pub(crate) fn object_mapped(handle: u64) {
    premise(MAPPED, || format!("the resource object at loaded handle {handle:#x} was mapped: given the handle"));
}

/// A texture view (`view`) or object of the title's, of description `desc`,
/// at `address` in the streaming arena. A resource's texture there is a
/// loaded texture, at its handle; the title's kind-3 external allocations
/// are in the arena too and hold textures of their own at their address
/// (the video planes, the composed sets, the render targets made in them),
/// which no place
/// covers. So the premise is broken by a texture in a resource's physical
/// chunk: one already placed (a streamed final range,
/// `crate::streamed::placed`), or one this thread's place is making, which
/// is known only at its end ([`placed_arena_textures`]): the texture is
/// noted for this thread until then.
pub(crate) fn arena_texture(address: u64, view: bool, desc: &[u32; 14]) {
    if crate::finals::in_class(crate::finals::Class::Streamed, address as usize) {
        in_chunk(address, view, desc);
        return;
    }
    ARENA_NOTES.with(|n| {
        let mut n = n.borrow_mut();
        if n.len() == ARENA_NOTED {
            n.pop_front();
        }
        n.push_back((address, view, *desc));
    });
}

/// At the end of a place on this thread (`crate::streamed::placed`, with
/// the place's physical chunks): the arena textures noted on this thread
/// since its last place that lie in one of them break the premise; the
/// notes go, whatever they were.
pub(crate) fn placed_arena_textures(chunks: &[(usize, usize)]) {
    let notes = ARENA_NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
    for (address, view, desc) in notes {
        let at = address as usize;
        if chunks.iter().any(|&(c, n)| at >= c && at - c < n) {
            in_chunk(address, view, &desc);
        }
    }
}

/// A texture of the title's in a resource's chunk ([`arena_texture`]).
/// Beside the premise's count, each kind and description is said the first
/// time it is seen, so a run names what the title makes there (the first
/// [`ARENA_SAID`] of them).
fn in_chunk(address: u64, view: bool, desc: &[u32; 14]) {
    let kind = if view { "view" } else { "object" };
    premise(ARENA, || format!("a texture {kind} at {address:#x}, in a resource's chunk, of description {desc:x?}"));
    let mut seen = ARENA_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < ARENA_SAID && seen.insert((view, *desc)) {
        tracing::debug!(
            "mip handles: a texture {kind} in a resource's chunk of a description not seen there before \
             (number {} of at most {ARENA_SAID} said): at {address:#x}, description {desc:x?}",
            seen.len()
        );
    }
}

/// How many distinct textures in a resource's chunk [`in_chunk`] says.
const ARENA_SAID: usize = 64;
static ARENA_SEEN: Mutex<BTreeSet<(bool, [u32; 14])>> = Mutex::new(BTreeSet::new());

/// The arena textures a thread notes at most until its next place ends:
/// the oldest go first (a thread that never places, a view writer, holds
/// no more).
const ARENA_NOTED: usize = 256;

thread_local! {
    /// The arena textures not in a placed chunk made on this thread since
    /// its last place ended ([`arena_texture`]): address, view, description.
    static ARENA_NOTES: std::cell::RefCell<VecDeque<(u64, bool, [u32; 14])>> =
        const { std::cell::RefCell::new(VecDeque::new()) };
}

/// The drain sent the uploads queued ahead of `handle`'s exchange
/// (`Host::mips_send`, after its list is on the graphics queue): a loaded
/// handle's levels are read on the card from here on ([`level_image`]),
/// and its upload memory goes.
pub(crate) fn sent(handle: u64) {
    with_mips(|m| {
        if let Ok(r) = record(m, handle)
            && let Some(l) = r.loaded.as_mut()
        {
            l.unsent = None;
            l.sent = true;
        }
    });
}

/// A reader's plain image of title level `level` of loaded handle
/// `handle`'s texture: tight rows (of blocks), slices in order. From its
/// upload memory while the drain has not sent its upload (the rows are
/// copied after the handles' lock is let go, the buffer kept by a clone:
/// a 16 MiB level copied under the lock held every other handle's lookup
/// behind it, up to 327 ms in larpcity/larp #4448's measure); else copied on
/// the card into a read-back buffer by a list of the layer's own on the
/// graphics queue, behind the upload, with a fence of its own, which this
/// thread waits for (`Host::read_now`). The texture is in its resting
/// state, which a copy reads, as no list moves a texture with no object.
/// None, with the premise said: not a live loaded handle, a texture with a
/// resource object (its state is the title's lists'), a level not held.
pub fn level_image(handle: u64, level: u32) -> Option<CpuImage> {
    let _zone = larp_tracy::zone!("mips: a loaded level's image");
    enum Got {
        Upload(ID3D12Resource, *const u8, Plan),
        Card(Arc<Hosted>, Plan),
    }
    let got = with_mips(|m| {
        let r = match record(m, handle) {
            Ok(r) => r,
            Err(kind) => {
                premise(kind, || format!("level_image({handle:#x}, {level})"));
                return None;
            }
        };
        let texinfo = r.range.texinfo;
        let Some(l) = r.loaded.as_ref() else {
            premise(OTHER_KIND, || format!("level_image({handle:#x}, {level}) of a mip handle"));
            return None;
        };
        if l.objects > 0 {
            premise(READ_OBJECT, || {
                format!("level {level} of loaded texture {texinfo:#x} (handle {handle:#x}) asked for: it has a resource object")
            });
            return None;
        }
        let Some((_, shape, hosted)) = r.shown.clone() else {
            premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it has no texture"));
            return None;
        };
        let Some(mut plan) = plan(&shape, &hosted, level) else {
            premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it does not hold it"));
            return None;
        };
        match &l.unsent {
            Some(u) => {
                // Each piece where the detiling put it; the rows are read
                // below, with the lock let go.
                if let Err(sub) = upload_footprints(&mut plan.parts, &u.copies) {
                    premise(NOT_READ, || {
                        format!("level {level} of loaded handle {handle:#x} asked for: subresource {sub} was not detiled")
                    });
                    return None;
                }
                Some(Got::Upload(u.buffer.clone(), u.base, plan))
            }
            None if l.sent => Some(Got::Card(hosted, plan)),
            None => {
                premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it had no upload memory"));
                None
            }
        }
    })?;
    let (hosted, plan) = match got {
        Got::Upload(buffer, base, plan) => {
            // SAFETY: the clone of the buffer keeps its mapping whole even
            // if the drain sends the upload or the handle is released
            // meanwhile; the footprints name bytes the detiling wrote
            // before the handle was published and nothing writes again
            // ([`Unsent`]); the card's copy only reads them too.
            let bytes = unsafe { tight(base, &plan.parts, plan.rows, plan.row_bytes) };
            drop(buffer);
            add(IMAGES_UPLOAD, 1);
            return Some(plan.image(bytes));
        }
        Got::Card(hosted, plan) => (hosted, plan),
    };
    let began = std::time::Instant::now();
    let read = crate::host::host()
        .zip(hosted.made())
        .and_then(|(host, texture)| host.read_now(&texture, &plan.parts, plan.total));
    add(WAIT_US, began.elapsed().as_micros() as u64);
    let Some(bytes) = read else {
        premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} could not be read back from the card"));
        return None;
    };
    add(IMAGES_CARD, 1);
    // SAFETY: the read-back buffer's bytes hold each footprint.
    let bytes = unsafe { tight(bytes.as_ptr(), &plan.parts, plan.rows, plan.row_bytes) };
    Some(plan.image(bytes))
}

/// The first `len` bytes of loaded handle `handle`'s memory as the title
/// placed them (fewer where the texture is smaller), for title code that
/// reads a texture's memory itself, with no layout object (`apps/larp`
/// `mips.rs` `rows_from_memory`): the plain images ([`level_image`]) of the
/// levels that begin there, each put back by the layout the bytes came in
/// (`larp_formats::texture::Layout::tile`). What the layout leaves
/// between levels is zero. None, with the premise said: not a live loaded
/// handle, a level's image not to be had, a layout with no address for an
/// element.
pub fn memory_start(handle: u64, len: usize) -> Option<Vec<u8>> {
    let _zone = larp_tracy::zone!("mips: a loaded texture's memory rebuilt");
    let layout = with_mips(|m| match record(m, handle) {
        Ok(r) if r.loaded.is_some() => r.shown.as_ref().map(|(_, shape, _)| shape.layout().clone()),
        _ => None,
    });
    let Some(layout) = layout else {
        premise(NOT_READ, || format!("the memory of loaded handle {handle:#x} asked for: it has no texture"));
        return None;
    };
    let len = len.min(layout.size as usize);
    let three_d = layout.desc.dimension == larp_formats::texture::Dimension::Tex3d;
    let slices = if three_d { 1 } else { layout.slices };
    let mut tiled = vec![0u8; layout.size as usize];
    for level in 0..layout.desc.mips.min(layout.mips.len() as u32) {
        let mut image = None;
        for slice in 0..slices {
            if place(&layout, level, slice).0 >= len as u64 {
                continue;
            }
            if image.is_none() {
                image = Some(level_image(handle, level)?);
            }
            let i = image.as_ref()?;
            let slice_bytes = i.row_bytes as usize * i.rows as usize;
            let rows = if three_d { i.bytes.get(..) } else { i.bytes.get(slice as usize * slice_bytes..) };
            let put = rows.map(|rows| layout.tile(&mut tiled, level, slice, rows, i.row_bytes as usize, slice_bytes));
            if !matches!(put, Some(Ok(()))) {
                premise(NOT_READ, || {
                    format!("the memory of loaded handle {handle:#x} asked for: level {level} of slice {slice} is not put back by its layout ({put:?})")
                });
                return None;
            }
        }
    }
    tiled.truncate(len);
    Some(tiled)
}

/// A level's subresources, one per slice, and their footprints packed in a
/// read-back buffer of `total` bytes; the rows of each depth slice of a
/// subresource and the bytes of a row with no padding; the level's size.
struct Plan {
    parts: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    total: u64,
    rows: u32,
    row_bytes: u32,
    width: u32,
    height: u32,
    depth: u32,
}

impl Plan {
    fn image(&self, bytes: Vec<u8>) -> CpuImage {
        CpuImage {
            bytes: bytes.into(),
            width: self.width,
            height: self.height,
            depth: self.depth,
            row_bytes: self.row_bytes,
            rows: self.rows,
        }
    }
}

/// The [`Plan`] of title level `level` of `hosted` (of `shape`).
fn plan(shape: &Shape, hosted: &Hosted, level: u32) -> Option<Plan> {
    let host = crate::host::host()?;
    let d = hosted.desc();
    let three_d = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let slices = if three_d { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    let (base, _) = shape.levels();
    let mut parts = Vec::with_capacity(slices as usize);
    let (mut total, mut rows, mut row_bytes) = (0u64, 0u32, 0u64);
    for slice in 0..slices {
        let sub = subresource(shape, hosted, level, slice)?;
        let mut f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut bytes = 0u64;
        total = total.next_multiple_of(PLACEMENT);
        // SAFETY: outputs for one subresource.
        unsafe {
            host.device.GetCopyableFootprints(d, sub, 1, total, Some(&mut f), Some(&mut rows), Some(&mut row_bytes), Some(&mut bytes));
        }
        if bytes == u64::MAX || bytes == 0 {
            return None;
        }
        total += bytes;
        parts.push((sub, f));
    }
    let host_level = level.checked_sub(base)?;
    let depth = if three_d { (u32::from(d.DepthOrArraySize) >> host_level).max(1) } else { slices };
    Some(Plan {
        parts,
        total,
        rows,
        row_bytes: u32::try_from(row_bytes).ok()?,
        width: u32::try_from((d.Width >> host_level).max(1)).ok()?,
        height: (d.Height >> host_level).max(1),
        depth,
    })
}

/// The pieces `parts` (footprints from `base`) as one plain image: per
/// piece, per depth slice, `rows` rows of `row_bytes`.
///
/// # Safety
/// `base` holds every footprint.
unsafe fn tight(base: *const u8, parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)], rows: u32, row_bytes: u32) -> Vec<u8> {
    let (rows, row_bytes) = (rows as usize, row_bytes as usize);
    let mut out = Vec::with_capacity(parts.iter().map(|(_, f)| f.Footprint.Depth as usize * rows * row_bytes).sum());
    for (_, f) in parts {
        let pitch = f.Footprint.RowPitch as usize;
        for row in 0..f.Footprint.Depth as usize * rows {
            // SAFETY: the caller's.
            let from = unsafe { std::slice::from_raw_parts(base.add(f.Offset as usize + row * pitch), row_bytes) };
            out.extend_from_slice(from);
        }
    }
    out
}

/// The plan's pieces `parts` given the offsets and row pitches where the
/// detiling put them in upload memory (`copies`), in the plan's order
/// (larpcity/larp #4448). Err with the first subresource not detiled.
fn upload_footprints(
    parts: &mut [(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    copies: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
) -> Result<(), u32> {
    for (sub, footprint) in parts {
        *footprint = copies.iter().find(|c| c.0 == *sub).ok_or(*sub)?.1;
    }
    Ok(())
}

#[cfg(test)]
mod upload_image_tests {
    // The test of larpcity/larp #4448 (13d9b4f1), GPL-3.0.
    use super::*;

    #[test]
    fn unsent_image_uses_upload_footprints_in_level_order() {
        let footprint = |offset, pitch| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: offset,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { RowPitch: pitch, Depth: 1, ..Default::default() },
        };
        let mut level = [(2, footprint(0, 2)), (6, footprint(4, 2))];
        let copies = [(6, footprint(0, 3)), (2, footprint(8, 4))];
        upload_footprints(&mut level, &copies).unwrap();

        let mapped = [21u8, 22, 0, 23, 24, 0, 0, 0, 11, 12, 0, 0, 13, 14];
        // SAFETY: both footprints given are inside `mapped`.
        let image = unsafe { tight(mapped.as_ptr(), &level, 2, 2) };
        assert_eq!(image, [11, 12, 13, 14, 21, 22, 23, 24]);
        assert_eq!(upload_footprints(&mut level, &copies[..1]), Err(2));
    }
}

/// At the end of a place on this thread (`crate::streamed::placed`, with
/// the place's chunks, title addresses and bytes): the 4 KiB pages of the
/// streaming arena that lie wholly inside the ranges of the loaded
/// textures handed out on this thread since its last place, ranges that
/// touch taken as one, sorted and apart. A range is taken only while its
/// handle lives and when it lies inside one of the chunks and the arena;
/// the thread's notes go here whatever they were.
pub(crate) fn placed_pages(chunks: &[(usize, usize)]) -> Vec<(usize, usize)> {
    const SMALL: usize = 4096;
    let notes = NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
    if notes.is_empty() {
        return Vec::new();
    }
    let live: Vec<bool> = with_mips(|m| notes.iter().map(|&(h, ..)| record(m, h).is_ok_and(|r| r.loaded.is_some())).collect());
    let mut ranges = Vec::with_capacity(notes.len());
    for (&(_, at, len), live) in notes.iter().zip(live) {
        if !crate::pager::in_arena(at, len.max(1)) {
            add(OUTSIDE_ARENA, 1);
            add(OUTSIDE_BYTES, len as u64);
            continue;
        }
        if !live || !chunks.iter().any(|&(c, n)| at >= c && at + len <= c + n) {
            add(NOTES_UNUSED, 1);
            continue;
        }
        ranges.push((at, at + len));
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges {
        match merged.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    let noted: usize = merged.iter().map(|&(a, b)| b - a).sum();
    let pages: Vec<(usize, usize)> = merged
        .into_iter()
        .filter_map(|(a, b)| {
            let (a, b) = (a.next_multiple_of(SMALL), b / SMALL * SMALL);
            (a < b).then_some((a, b))
        })
        .collect();
    let given: usize = pages.iter().map(|&(a, b)| b - a).sum();
    add(SHARED_BYTES, (noted - given) as u64);
    pages
}

/// Bytes of loaded textures' pages given up since the start ([`given_up`]),
/// in every build.
static GIVEN_UP: AtomicU64 = AtomicU64::new(0);

/// The pages [`placed_pages`] gave were given up to the system: `discarded`
/// bytes by `DiscardVirtualMemory`, `reset` by `MEM_RESET`, `refused` by
/// neither (said once).
pub(crate) fn given_up(discarded: u64, reset: u64, refused: u64) {
    GIVEN_UP.fetch_add(discarded + reset, Relaxed);
    add(DISCARDED_BYTES, discarded);
    add(RESET_BYTES, reset);
    if refused > 0 {
        premise(NOT_GIVEN, || format!("{refused:#x} bytes of loaded textures' pages the system would not take back"));
    }
}

/// [`GIVEN_UP`].
pub(crate) fn given_up_bytes() -> u64 {
    GIVEN_UP.load(Relaxed)
}

/// The premises ([`premise`]): a handle not known (not of a handle's
/// shape, or never handed out); used after its release; a view or object
/// of another description than the handle's; bytes landing past a
/// buffer, at a handle, or twice in a buffer (requests that overlap); a
/// buffer never completed; a level's place in the layout disagreeing with a read
/// or a loaded texture's bytes; a read or issue with no change open; a
/// handle of one kind used as the other; an object at a loaded handle in a
/// layout that writes; a loaded handle's object mapped; a texture view or
/// object in the streaming arena; a CPU reader's texture with an object; a
/// level not read back; pages the system would not take back; of the kept
/// textures (module comment): a mip texture with no name; a name found
/// with another description; a read of a change answered from the store; a
/// piece detiled again that differs from what filled the found texture; no
/// budget reported for the card.
const UNKNOWN: usize = 0;
const STALE: usize = 1;
const OTHER_DESC: usize = 2;
const OUTSIDE: usize = 3;
const UNLANDED: usize = 4;
const PLACE: usize = 5;
const NO_CHANGE: usize = 6;
const OTHER_KIND: usize = 7;
const LAYOUT: usize = 8;
const MAPPED: usize = 9;
const ARENA: usize = 10;
const READ_OBJECT: usize = 11;
const NOT_READ: usize = 12;
const NOT_GIVEN: usize = 13;
const KEPT_UNNAMED: usize = 14;
const KEPT_OTHER_DESC: usize = 15;
const KEPT_READ: usize = 16;
const KEPT_DIFFERENT: usize = 17;
const KEPT_NO_BUDGET: usize = 18;
const PREMISES: usize = 19;
const PREMISE_NAMES: [&str; PREMISES] = [
    "a handle not known",
    "a handle used after its release",
    "a view or an object of another description than the handle's",
    "bytes landing past a transient buffer, at a handle, or twice in a buffer",
    "a buffer never completed (a view of levels whose reads have not landed, a release with reads to land, a failed read)",
    "a level's place in the layout disagreeing with a read's or a loaded texture's bytes or size",
    "a read or an issue with no change open",
    "a handle of one kind used as the other (a mip handle's call with a loaded handle, or the reverse)",
    "a resource object at a loaded handle asked for in a layout that writes",
    "a loaded handle's resource object mapped",
    "a texture view or object in a resource's chunk of the streaming arena (must be none: loaded textures are at their handles)",
    "a CPU reader's loaded texture with a resource object (its state is the title's lists')",
    "a loaded texture's level not read back",
    "loaded textures' pages the system would not take back",
    "a mip texture with no name (no file record for its texinfo, or the texinfo before its file's table): never kept",
    "a name found in the store with another description than the change's (the name does not name one texture)",
    "a read made for a change answered from the store",
    "a piece of a found texture detiled again differs from what filled it (LARP_KEPT_CHECK; expected 0)",
    "no budget reported for the card's memory (nothing is kept)",
];
/// Since the start, in every build.
static WRONG: [AtomicU64; PREMISES] = [const { AtomicU64::new(0) }; PREMISES];

/// A premise of the design found wrong: counted, said once per kind (with
/// `what`), in every build.
fn premise(kind: usize, what: impl FnOnce() -> String) {
    if WRONG[kind].fetch_add(1, Relaxed) == 0 {
        tracing::warn!(
            "mip handles: a premise is wrong: {}: {} (said once; counted in the line \"mip handles: premises\")",
            PREMISE_NAMES[kind],
            what()
        );
    }
}

// Per-frame counts (diagnostics builds).
const HANDED_WHOLE: usize = 0;
const HANDED_IN_PLACE: usize = 1;
const GROWN: usize = 2;
const SHRUNK: usize = 3;
const RELEASED: usize = 4;
const READS: usize = 5;
const READ_BYTES: usize = 6;
const DETILED_BYTES: usize = 7;
const CARD_COPIES: usize = 8;
const CARD_BYTES: usize = 9;
const VIEWS: usize = 10;
const VIEWS_DEVICE: usize = 11;
const EXCHANGED: usize = 12;
const SLOTS_REMADE: usize = 13;
const OBJECTS_ASKED: usize = 14;
const NO_UPLOAD: usize = 15;
const NOT_DETILED: usize = 16;
const LOADED_HANDED: usize = 17;
const LOADED_RELEASED: usize = 18;
const LOADED_BYTES: usize = 19;
const UNNAMED: usize = 20;
const OBJECTS_MADE: usize = 21;
const IMAGES_UPLOAD: usize = 22;
const IMAGES_CARD: usize = 23;
const WAIT_US: usize = 24;
const DISCARDED_BYTES: usize = 25;
const RESET_BYTES: usize = 26;
const SHARED_BYTES: usize = 27;
const OUTSIDE_ARENA: usize = 28;
const OUTSIDE_BYTES: usize = 29;
const NOTES_UNUSED: usize = 30;
const FROM_SHOWN: usize = 31;
const FROM_KEPT: usize = 32;
const NOT_FOUND: usize = 33;
const READS_SAVED: usize = 34;
const READ_BYTES_SAVED: usize = 35;
const KEPT_ENTERED: usize = 36;
const DROPPED: usize = 37;
const DROPPED_BYTES: usize = 38;
const SUPERSEDED: usize = 39;
const NOT_INDEXED: usize = 40;
const CHECK_COMPARED: usize = 41;
const CHECK_DIFFERENT: usize = 42;
const CHECK_UNCOMPARED: usize = 43;
const COUNTS: usize = 44;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[i].fetch_add(n, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n, &FRAME);
}

/// The drain made `n` slots showing a handle again (`Host::texture_send`).
pub(crate) fn remade(n: u64) {
    add(SLOTS_REMADE, n);
}

/// The periodic line, beside the allocator's (`crate::host`): in a
/// diagnostics build the handles' counts per frame; in every build the
/// premises found wrong since the start, when one of the counts moved since
/// the line last said them.
pub(crate) fn line(frames: f64) {
    #[cfg(feature = "diagnostics")]
    {
        let c: [f64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed) as f64 / frames);
        let mb = |i: usize| c[i] / 1e6;
        if c.iter().any(|&n| n > 0.0) {
            let (live, buffers) = with_mips(|m| (m.slots.iter().filter(|s| s.record.is_some()).count(), m.buffers.len()));
            tracing::debug!(
                "mip handles per frame: handed out {:.2} whole, {:.2} in place; level sets grown {:.2}, shrunk {:.2}; \
                 released {:.2}; reads into transient buffers {:.2}, {:.2} MB; detiled {:.2} MB (reads with no upload \
                 memory {:.2}, slices not detiled {:.2}); card copies {:.1} subresources, {:.2} MB; views of handles \
                 {:.1}, through device 0x230 {:.2}; textures exchanged {:.2}, slots made again {:.1}; resource \
                 objects asked for at a handle {:.2}; now {live} handles, {buffers} buffers waiting for bytes",
                c[HANDED_WHOLE],
                c[HANDED_IN_PLACE],
                c[GROWN],
                c[SHRUNK],
                c[RELEASED],
                c[READS],
                mb(READ_BYTES),
                mb(DETILED_BYTES),
                c[NO_UPLOAD],
                c[NOT_DETILED],
                c[CARD_COPIES],
                mb(CARD_BYTES),
                c[VIEWS],
                c[VIEWS_DEVICE],
                c[EXCHANGED],
                c[SLOTS_REMADE],
                c[OBJECTS_ASKED],
            );
            let images = c[IMAGES_CARD].max(f64::MIN_POSITIVE);
            tracing::debug!(
                "loaded handles per frame: handed out {:.2}, released {:.2} ({:.2} named by nothing when made); detiled at the place {:.2} MB; resource objects made at a handle {:.2}; level images from upload memory {:.2}, read back from the card {:.2} (waited {:.3} ms each); pages given up {:.3} MB (discarded {:.3}, reset {:.3}); texture bytes on shared pages {:.3} MB; textures outside the arena {:.2} ({:.3} MB); noted textures not taken (released, or outside the place's chunks) {:.2}",
                c[LOADED_HANDED],
                c[LOADED_RELEASED],
                c[UNNAMED],
                mb(LOADED_BYTES),
                c[OBJECTS_MADE],
                c[IMAGES_UPLOAD],
                c[IMAGES_CARD],
                c[WAIT_US] / 1e3 / images,
                mb(DISCARDED_BYTES) + mb(RESET_BYTES),
                mb(DISCARDED_BYTES),
                mb(RESET_BYTES),
                mb(SHARED_BYTES),
                c[OUTSIDE_ARENA],
                mb(OUTSIDE_BYTES),
                c[NOTES_UNUSED],
            );
        }
        let (kept, kept_bytes, stored) = with_mips(|m| (m.store.kept.len(), m.store.kept_bytes, m.store.by_name.len()));
        let found = [FROM_SHOWN, FROM_KEPT, NOT_FOUND, KEPT_ENTERED, DROPPED, CHECK_COMPARED, CHECK_UNCOMPARED];
        if kept > 0 || found.iter().any(|&i| c[i] > 0.0) {
            let card = crate::cardmem::figures().map_or("not reported".to_owned(), |f| {
                let heaps = crate::texheap::bytes().map_or(String::new(), |[heaps, taken]| {
                    format!(
                        "; the host textures' heaps: {} MB, {} MB of them free ({} MB asked free by the budget now)",
                        heaps >> 20,
                        heaps.saturating_sub(taken) >> 20,
                        (f.used + f.reserve()).saturating_sub(f.target()) >> 20
                    )
                });
                format!(
                    "{} MB in use against a target of {} MB (a budget of {} MB, the reserve {} MB){heaps}",
                    f.used >> 20,
                    f.target() >> 20,
                    f.budget >> 20,
                    f.reserve() >> 20
                )
            });
            tracing::debug!(
                "kept mip textures per frame: changes answered from a shown texture {:.2}, from a kept one {:.2}, not \
                 found {:.2}; reads not made {:.2}, {:.2} MB; textures kept {:.2}, dropped for the limit {:.2} ({:.2} \
                 MB), kept ones replaced by a new texture of their name {:.2}, new textures of a name shown elsewhere \
                 (not indexed) {:.2}; the check: pieces compared {:.1}, different {:.2} (expected 0), with nothing to \
                 compare {:.1}; now {kept} kept textures, {:.1} MB, {} shown; the card: {card}",
                c[FROM_SHOWN],
                c[FROM_KEPT],
                c[NOT_FOUND],
                c[READS_SAVED],
                mb(READ_BYTES_SAVED),
                c[KEPT_ENTERED],
                c[DROPPED],
                mb(DROPPED_BYTES),
                c[SUPERSEDED],
                c[NOT_INDEXED],
                c[CHECK_COMPARED],
                c[CHECK_DIFFERENT],
                c[CHECK_UNCOMPARED],
                kept_bytes as f64 / 1e6,
                stored - kept,
            );
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = frames;
    // Said when a count moved since the line last said them: the counts
    // only rise, so their sum tells.
    static SAID: AtomicU64 = AtomicU64::new(0);
    let wrong: [u64; PREMISES] = std::array::from_fn(|i| WRONG[i].load(Relaxed));
    let sum: u64 = wrong.iter().sum();
    if sum != SAID.swap(sum, Relaxed) {
        let all: Vec<String> =
            wrong.iter().zip(PREMISE_NAMES).filter(|(n, _)| **n > 0).map(|(n, name)| format!("{name} {n}")).collect();
        tracing::warn!("mip handles: premises found wrong since the start (each said once): {}", all.join("; "));
    }
}

/// For the memory report (`crate::memreport`): the lengths of the tables.
pub(crate) fn mem_lens(out: &mut Vec<(&'static str, u64)>) {
    use crate::memreport::push;
    with_mips(|m| {
        push(out, "mips_slots", m.slots.len());
        push(out, "mips_slots_used", m.slots.iter().filter(|s| s.record.is_some()).count());
        push(out, "mips_free", m.free.len());
        push(out, "mips_buffers", m.buffers.len());
        push(out, "mips_store", m.store.by_name.len());
        push(out, "mips_kept", m.store.kept.len());
        push(out, "mips_going", m.store.going.len());
    });
    push(out, "mips_ops", OPS.lock().unwrap_or_else(|e| e.into_inner()).len());
}

/// Cards with at least this much memory (16 GB parts report a little under 16 GiB) credit the holes in the host
/// textures' heaps as free when over budget; with `LARP_KEPT_HOLES=1` smaller ones do not.
const HOLES_CREDIT_VRAM: u64 = 15 << 30;

/// `LARP_KEPT_HOLES=1` (off by default).
fn kept_holes_switch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_KEPT_HOLES").is_ok_and(|v| v.trim() == "1"))
}

/// Whether the holes in the host textures' heaps count as free space when over budget. A hole in a heap that is
/// still in use lowers no usage the budget sees, so on a smaller card (8-12 GiB) crediting it left the card over
/// budget with kept textures still held (fork: 10.5-13.0 GB against a 10.3 GB budget). Without the switch, or with
/// no adapter size known, the holes are credited, as before. Port of recompdev/tequila f4227ff136 (larp-more-better
/// v0.7.0), GPL-3.0-or-later.
fn credits_holes(dedicated: u64, switch: bool) -> bool {
    !switch || dedicated == 0 || dedicated >= HOLES_CREDIT_VRAM
}

/// The free bytes of the host textures' heaps credited against the budget: their holes where [`credits_holes`],
/// else none (only bytes on their way out count).
fn free_block_bytes(holes: bool, bytes: impl FnOnce() -> Option<[u64; 2]>) -> Option<u64> {
    if holes { bytes().map(|[heaps, taken]| heaps.saturating_sub(taken)) } else { Some(0) }
}

#[cfg(test)]
mod kept_holes_tests {
    use super::*;

    #[test]
    fn holes_are_credited_on_large_or_unknown_cards_or_without_the_switch() {
        let gib = 1u64 << 30;
        assert!(credits_holes(8 * gib, false));
        assert!(credits_holes(0, true));
        assert!(credits_holes(16 * gib - (8 << 20), true));
        assert!(!credits_holes(12 * gib - (8 << 20), true));
        assert!(!credits_holes(8 * gib, true));
        let heaps = || Some([512 << 20, 448 << 20]);
        assert_eq!(free_block_bytes(true, heaps), Some(64 << 20));
        assert_eq!(free_block_bytes(false, heaps), Some(0));
        assert_eq!(free_block_bytes(true, || None), None);
    }
}

/// VODKA 0.8.1's tests of the pooled read buffers (`LARP_MIPS_READ_POOL`).
#[cfg(test)]
mod read_pool_tests {
    use super::{POOL_BYTES, POOL_CLASSES, Pool, class_of};

    #[test]
    fn a_read_takes_the_power_of_two_class_that_holds_it() {
        assert_eq!(class_of(1), Some((0, 4096)));
        assert_eq!(class_of(4096), Some((0, 4096)));
        assert_eq!(class_of(4097), Some((1, 8192)));
        assert_eq!(class_of(3 << 20), Some((10, 4 << 20)));
        assert_eq!(class_of(1 << (12 + POOL_CLASSES - 1)), Some((POOL_CLASSES - 1, 1 << (12 + POOL_CLASSES - 1))));
        assert_eq!(class_of((1 << (12 + POOL_CLASSES - 1)) + 1), None);
    }

    #[test]
    fn blocks_given_back_are_taken_again_by_their_class_up_to_the_cap() {
        let mut pool = Pool::new();
        assert_eq!(pool.take(3, 32 << 10), None);
        assert!(pool.give(3, 32 << 10, 0x1000));
        assert!(pool.give(3, 32 << 10, 0x2000));
        assert_eq!(pool.bytes, 64 << 10);
        // Another class has none.
        assert_eq!(pool.take(4, 64 << 10), None);
        assert_eq!(pool.take(3, 32 << 10), Some(0x2000));
        assert_eq!(pool.take(3, 32 << 10), Some(0x1000));
        assert_eq!(pool.take(3, 32 << 10), None);
        assert_eq!(pool.bytes, 0);
        // Past the cap, the caller frees the block.
        let big = POOL_BYTES / 2;
        assert!(pool.give(15, big, 0x10_0000));
        assert!(pool.give(15, big, 0x20_0000));
        assert!(!pool.give(0, 4096, 0x3000));
        assert_eq!(pool.bytes, POOL_BYTES);
    }

    /// A buffer's bytes outlive the map's reference while a request holds them, and go back
    /// (pooled) or are freed only with the last; without the switch they are a boxed slice.
    #[test]
    fn a_read_buffer_lives_until_its_last_reference() {
        let memory = super::Memory::for_read(10_000);
        assert_eq!(memory.len, 10_000);
        let held = memory.clone();
        drop(memory);
        // SAFETY: the held reference keeps the block; it is ours to write.
        unsafe { std::ptr::write_bytes(held.at, 0x5A, held.len) };
        drop(held);
        let next = super::Memory::for_read(9_000);
        // SAFETY: as above.
        unsafe { std::ptr::write_bytes(next.at, 0, next.len) };
        assert!(next.cap == 0 || next.cap >= next.len);
    }
}
