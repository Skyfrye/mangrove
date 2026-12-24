//! Compaction of the streamed textures' heaps (on for cards of 10 GB or less,
//! `LARP_TEXHEAP_COMPACT=0/1` forces it; [`on`]): a port of part 1 of larpcity/larp PR #5238 (Dilim0n,
//! "incremental texheap compaction"), written again for this layer's
//! registry and drains.
//!
//! A heap of `crate::texheap` goes back to the system only when it is
//! empty. A few textures that stay (a building's, the player's) keep a heap
//! whole while the rest of it was let go: a tester's 8 GB laptop (12-10)
//! held 300 to 450 MB free in part-filled heaps while its use stayed over
//! the budget, until the system moved memory out to the PC's and every
//! frame took 110 ms.
//!
//! Each tick (the submission thread's drain, `crate::host` `texture_send`):
//! - **finish**: a copy whose submission has finished is put in place of
//!   the texture it copies, if no drain wrote that texture since the copy
//!   was recorded, nothing is queued into it, no slot showing it lingers on
//!   released memory or is held ([`super::hold`]): the texture is swapped
//!   in [`super::Hosted`], the staged views of its addresses answer no more
//!   (`crate::descriptor::stage::changed`), and the slots showing it are
//!   made again (`crate::descriptor::remake`). The old texture is let go
//!   [`PARK_FRAMES`] frames later, through `crate::host::retire`: lists
//!   recorded before the swap may still name it.
//! - **plan**: while the pools hold free space ([`MIN_FREE_HEAPS`] heaps'
//!   worth), the sparsest heap ([`max_live`]) is emptied a few textures at a
//!   time: a texture of the same description and placement is cut from the
//!   free space of the other heaps of its pool (never a heap made for it:
//!   `crate::texheap::relocate`), and `crate::host` records the copies,
//!   ahead of the submission, while the old texture stays shown. Textures
//!   not filled yet, with copies queued, lingering, or whose first copy may
//!   not have run, wait for a later tick; a heap with a texture that is
//!   never moved (a loaded handle's, read as a copy source; one the title
//!   may write) is left alone for a while, as is one where no room was
//!   found.
//!
//! Every texture of the registry is tracked by heap ([`joined`],
//! [`left`]) with the compaction on, or with `LARP_TEXHEAP_LOG=1`, which
//! also says a line every [`LINE_EVERY`] of the heaps, their free space and
//! the compaction's counts.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;

use super::{Hosted, SHADER_READ};

/// The pool of a texture that is not tracked.
pub(crate) const NO_POOL: u8 = u8::MAX;

/// Frames an old texture stays alive after its copy is put in its place.
const PARK_FRAMES: u64 = 3;
/// How often a plan is made.
const PLAN_EVERY: Duration = Duration::from_millis(50);
/// A batch: at most these bytes, and these textures (more of the 4 KiB
/// pool's, which are small).
const BATCH_BYTES: u64 = 4 << 20;
const BATCH_COUNT: usize = 8;
const BATCH_COUNT_SMALL: usize = 64;
/// At most this much in copies not yet put in place.
const IN_FLIGHT_BYTES: u64 = 16 << 20;
const IN_FLIGHT_COUNT: usize = 128;
/// A heap where no room was found for its textures, or that holds one
/// never moved, is left alone this long.
const BACKOFF: Duration = Duration::from_secs(30);
const PINNED_BACKOFF: Duration = Duration::from_secs(120);
/// Compaction runs while the pools hold at least this many heaps' worth of
/// free space.
const MIN_FREE_HEAPS: u64 = 3;
/// How often the line is said.
const LINE_EVERY: Duration = Duration::from_secs(5);

/// In give-back mode while the card's use is over its goal
/// (`crate::cardmem::give_back_urgent`; b21-vs-later.md 4.3 step 2): a plan
/// this often, batches and copies in flight this large, from one heap's worth
/// of free space, and any heap not full may be emptied ([`select`] still asks
/// for room outside it). Each heap goes back as it empties
/// (`crate::texheap::give_back`).
const URGENT_PLAN_EVERY: Duration = Duration::from_millis(10);
const URGENT_BATCH_BYTES: u64 = 32 << 20;
const URGENT_BATCH_COUNT: usize = 64;
const URGENT_BATCH_COUNT_SMALL: usize = 256;
const URGENT_IN_FLIGHT_BYTES: u64 = 64 << 20;
const URGENT_IN_FLIGHT_COUNT: usize = 512;
const URGENT_MIN_FREE_HEAPS: u64 = 1;
/// [`BACKOFF`] in give-back mode: room comes back as the title lets
/// textures go, and with every heap backed off for 30 s the compaction ran
/// in steps 30 s apart while the heaps grew back between them (gb1, 12-11).
const URGENT_BACKOFF: Duration = Duration::from_secs(3);

/// Cards with this much memory of their own or less are compacted unless
/// `LARP_TEXHEAP_COMPACT=0`: 8 and 10 GB cards, where the heaps' trapped
/// free space is card memory the streamed textures lack. A 12 or 16 GB card
/// is not compacted unless `LARP_TEXHEAP_COMPACT=1`.
const COMPACT_CARD: u64 = 10 << 30;

/// Whether the heaps are compacted (said once): `LARP_TEXHEAP_COMPACT=1`
/// forces it on, `=0` off; unset, on for a card of [`COMPACT_CARD`] or
/// less of its own memory (the adapter's dedicated memory, not the
/// system's budget, which moves with other processes: a large card under
/// pressure is no small card; `LARP_EMULATE_CARD_MB` counts as the card's).
/// Off with `LARP_ASYNC_TEX_RECORD=1`, whose recorder writes the textures
/// between the drains.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("LARP_TEXHEAP_COMPACT").ok().and_then(|v| match v.trim() {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        });
        let recorder = std::env::var("LARP_ASYNC_TEX_RECORD").is_ok_and(|v| v.trim() == "1");
        let physical = crate::host::host().map_or(0, |h| h.adapter_memory());
        let card = crate::cardmem::emulated_system(physical);
        let small = card != 0 && card <= COMPACT_CARD;
        let want = asked.unwrap_or(small);
        let why = match asked {
            Some(_) => "LARP_TEXHEAP_COMPACT",
            None if small => "a card of 10 GB or less (LARP_TEXHEAP_COMPACT=0 turns it off)",
            None => "a card of more than 10 GB (LARP_TEXHEAP_COMPACT=1 turns it on)",
        };
        if want && recorder {
            tracing::warn!("texheap compaction: off with LARP_ASYNC_TEX_RECORD=1 (its recorder writes textures between drains)");
        } else {
            tracing::info!(
                card_mb = card >> 20,
                "texheap compaction {} for {why}: the streamed textures' sparse heaps are emptied into the others' free space (port of larpcity/larp PR #5238 part 1)",
                if want { "on" } else { "off" }
            );
        }
        want && !recorder
    })
}

/// Whether the heaps are compacted while a card's idle step runs although
/// [`on`] says no (`LARP_PRESSURE_IDLE=1`, `crate::cardmem::pressure_idle_on`):
/// only in give-back mode with the use over its goal, never at other times,
/// so a card of more than 10 GB pays for no copy while it has room.
/// `LARP_TEXHEAP_COMPACT=0` and the recorder keep it off.
fn idle_step() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        crate::cardmem::pressure_idle_on()
            && !std::env::var("LARP_TEXHEAP_COMPACT").is_ok_and(|v| v.trim() == "0")
            && !std::env::var("LARP_ASYNC_TEX_RECORD").is_ok_and(|v| v.trim() == "1")
    })
}

/// `LARP_TEXHEAP_COMPACT_NEAR=1` (off by default): on a card [`on`] leaves uncompacted (more
/// than 10 GB), the heaps are compacted at the normal pace while the card's use is within
/// [`NEAR`] of the layer's target ([`near_now`]), not only in give-back mode's urgent part
/// ([`idle_step`]). A 12 GB card reaches its ceiling with 0.4 to 1.2 GB free in these heaps (a
/// tester's RTX 4070 Ti, build 53, 12-16), long before the idle step's 2 s over the budget; with
/// room to spare it pays for no copy. `LARP_TEXHEAP_COMPACT=0` and the recorder keep it off.
fn near_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = near_from(std::env::var("LARP_TEXHEAP_COMPACT_NEAR").ok().as_deref())
            && !on()
            && !std::env::var("LARP_TEXHEAP_COMPACT").is_ok_and(|v| v.trim() == "0")
            && !std::env::var("LARP_ASYNC_TEX_RECORD").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "texheap compaction near the target (LARP_TEXHEAP_COMPACT_NEAR=1): the streamed textures' sparse heaps \
                 are emptied into the others' free space while the card's use is within {} MB of the target",
                NEAR >> 20
            );
        }
        on
    })
}

/// [`near_on`] for a value of `LARP_TEXHEAP_COMPACT_NEAR`.
fn near_from(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// How near the layer's target the card's use is for [`near_on`]'s compaction to run.
const NEAR: u64 = 1 << 30;

/// Whether the card's use is within [`NEAR`] of the layer's target now.
fn near_now() -> bool {
    crate::cardmem::figures().is_some_and(|f| f.used.saturating_add(NEAR) > f.target())
}

/// Whether textures are tracked by heap: [`on`], or `LARP_TEXHEAP_LOG=1`.
fn tracking() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        on() || idle_step() || near_on() || std::env::var("LARP_TEXHEAP_LOG").is_ok_and(|v| v.trim() == "1")
    })
}

/// A heap's tracked textures.
struct HeapRec {
    pool: u8,
    /// Their bytes.
    live: u64,
    /// By the address of each [`Hosted`].
    members: HashMap<usize, Weak<Hosted>>,
    /// Textures were moved out of it: its end is counted ([`EMPTIED`]).
    evacuated: bool,
}

static HEAPS: Mutex<Option<HashMap<u64, HeapRec>>> = Mutex::new(None);
/// Heaps compaction took textures from whose last tracked texture left.
static EMPTIED: AtomicU64 = AtomicU64::new(0);

fn with_heaps<R>(f: impl FnOnce(&mut HashMap<u64, HeapRec>) -> R) -> R {
    let mut g = HEAPS.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(HashMap::new))
}

/// The heap and pool a texture just made for the registry was cut from
/// (`desc` its description, `bytes` what it takes): ([`NO_POOL`]) not
/// tracked, or a texture with a heap of its own.
pub(super) fn placed(texture: &ID3D12Resource, desc: &D3D12_RESOURCE_DESC, bytes: u64) -> (u64, u8) {
    if !tracking() || bytes > crate::texheap::block() {
        return (0, NO_POOL);
    }
    let heap = crate::texheap::heap_of(texture);
    if heap == 0 {
        return (0, NO_POOL);
    }
    let target = (desc.Flags.0 & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0)) != 0;
    let pool = if target {
        1
    } else if desc.Alignment == u64::from(D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT) {
        2
    } else {
        0
    };
    (heap, pool)
}

/// `hosted`'s texture of `bytes` in `heap` of `pool` was made.
pub(super) fn joined(hosted: &Arc<Hosted>, heap: u64, pool: u8, bytes: u64) {
    if pool == NO_POOL {
        return;
    }
    with_heaps(|heaps| {
        let rec = heaps.entry(heap).or_insert_with(|| HeapRec { pool, live: 0, members: HashMap::new(), evacuated: false });
        if rec.members.insert(Arc::as_ptr(hosted) as usize, Arc::downgrade(hosted)).is_none() {
            rec.live += bytes;
        }
    });
}

/// The [`Hosted`] at `ptr`, whose texture of `bytes` is in `heap` of
/// `pool`, let it go (or it moved).
pub(super) fn left(ptr: usize, heap: u64, pool: u8, bytes: u64) {
    if pool == NO_POOL {
        return;
    }
    with_heaps(|heaps| remove_member(heaps, ptr, heap, bytes, false));
}

fn remove_member(heaps: &mut HashMap<u64, HeapRec>, ptr: usize, heap: u64, bytes: u64, evacuated: bool) {
    let Some(rec) = heaps.get_mut(&heap) else { return };
    if rec.members.remove(&ptr).is_some() {
        rec.live = rec.live.saturating_sub(bytes);
    }
    rec.evacuated |= evacuated;
    if rec.members.is_empty() {
        if rec.evacuated {
            EMPTIED.fetch_add(1, Relaxed);
        }
        heaps.remove(&heap);
    }
}

/// A copy recorded by `crate::host` ([`tick`]'s): `old` into `new`, both
/// in the shader-read state before and after (`new` is made in the copy
/// destination state).
pub(crate) struct Planned {
    pub(crate) old: ID3D12Resource,
    pub(crate) new: ID3D12Resource,
    hosted: Arc<Hosted>,
    new_bytes: u64,
    new_heap: u64,
    old_heap: u64,
    writes: u64,
}

struct Pending {
    planned: Planned,
    /// The submission the copy went ahead of.
    sub: u64,
}

/// Why a copy was not put in place.
#[derive(Clone, Copy)]
enum Abort {
    Written = 0,
    Queued,
    Replaced,
    Lingering,
    Held,
}
const ABORTS: usize = 5;
const ABORT_NAMES: [&str; ABORTS] = ["written", "queued", "replaced", "lingering", "held"];

#[derive(Default)]
struct State {
    victim: Option<u64>,
    backoff: HashMap<u64, Instant>,
    pending: VecDeque<Pending>,
    parked: VecDeque<(u64, ID3D12Resource)>,
    last_plan: Option<Instant>,
    last_line: Option<Instant>,
    moved: u64,
    moved_bytes: u64,
    aborted: [u64; ABORTS],
    backoffs: u64,
    /// Heaps left alone for a texture never moved: a loaded handle's, one
    /// the title may write.
    pinned: [u64; 2],
    slots: u64,
    /// The submission thread's time in [`tick`] (finish and plan), in
    /// microseconds, since the start.
    busy_us: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

/// The submission thread's tick, at its drain ahead of submission
/// `number`: copies finished are put in place, old textures let go, the
/// line said, and (with [`on`]) the next copies planned, for the caller to
/// record ahead of the submission ([`commit`], or [`abort`]).
pub(crate) fn tick(number: u64) -> Vec<Planned> {
    if !tracking() {
        return Vec::new();
    }
    let began = Instant::now();
    let frame = crate::frame::current();
    finish(crate::host::finished(), frame);
    let parked: Vec<ID3D12Resource> = with_state(|s| {
        let mut out = Vec::new();
        while s.parked.front().is_some_and(|(at, _)| frame >= at + PARK_FRAMES) {
            if let Some((_, t)) = s.parked.pop_front() {
                out.push(t);
            }
        }
        out
    });
    for t in parked {
        crate::host::retire(t);
    }
    line();
    let planned = if on() || (idle_step() && crate::cardmem::give_back_urgent()) || (near_on() && near_now()) {
        plan(number)
    } else {
        Vec::new()
    };
    let us = began.elapsed().as_micros() as u64;
    with_state(|s| s.busy_us += us);
    planned
}

/// The copies `planned` went ahead of submission `number`.
pub(crate) fn commit(number: u64, planned: Vec<Planned>) {
    with_state(|s| s.pending.extend(planned.into_iter().map(|planned| Pending { planned, sub: number })));
}

/// The copies `planned` were not sent: let go.
pub(crate) fn abort(planned: Vec<Planned>) {
    for p in planned {
        p.hosted.relocating.store(false, Relaxed);
        crate::host::retire(p.new);
    }
}

/// Puts in place the copies whose submission finished by `finished`.
fn finish(finished: u64, frame: u64) {
    let ready: Vec<Planned> = with_state(|s| {
        let mut out = Vec::new();
        let mut keep = VecDeque::with_capacity(s.pending.len());
        for p in s.pending.drain(..) {
            if p.sub <= finished { out.push(p.planned) } else { keep.push_back(p) }
        }
        s.pending = keep;
        out
    });
    if ready.is_empty() {
        return;
    }
    let mut aborted = [0u64; ABORTS];
    let mut gone = Vec::new();
    let mut checked = Vec::new();
    for p in ready {
        p.hosted.relocating.store(false, Relaxed);
        // (Held by this copy alone: let go with it.)
        let why = if Arc::strong_count(&p.hosted) == 1 {
            Some(Abort::Replaced)
        } else if p.hosted.writes.load(Relaxed) != p.writes {
            Some(Abort::Written)
        } else if p.hosted.queued.load(Relaxed) != 0 {
            Some(Abort::Queued)
        } else if !p.hosted.made().is_some_and(|t| t == p.old) {
            Some(Abort::Replaced)
        } else {
            None
        };
        match why {
            Some(why) => {
                aborted[why as usize] += 1;
                gone.push(p.new);
            }
            None => checked.push(p),
        }
    }
    // The slots showing each and the addresses of its views, in one pass
    // over the registry; none made while its lock is held.
    let ptrs: HashSet<usize> = checked.iter().map(|p| Arc::as_ptr(&p.hosted) as usize).collect();
    let mut slots: HashMap<usize, Vec<u64>> = HashMap::new();
    let mut addresses: HashMap<usize, HashSet<u64>> = HashMap::new();
    let lingering: HashSet<usize> = super::with_registry(|r| {
        for (&address, shown) in &r.by_address {
            for (handle, hosted) in shown {
                let ptr = Arc::as_ptr(hosted) as usize;
                if ptrs.contains(&ptr) {
                    slots.entry(ptr).or_default().push(*handle);
                    addresses.entry(ptr).or_default().insert(address);
                }
            }
        }
        for (&address, e) in &r.entries {
            let ptr = Arc::as_ptr(&e.hosted) as usize;
            if ptrs.contains(&ptr) {
                addresses.entry(ptr).or_default().insert(address);
            }
        }
        r.lingering.values().map(|(_, h)| Arc::as_ptr(h) as usize).filter(|p| ptrs.contains(p)).collect()
    });
    let held: HashSet<u64> = if super::HOLDING.load(Relaxed) == 0 {
        HashSet::new()
    } else {
        let held = super::held();
        slots.values().flatten().copied().filter(|h| held.contains_key(h)).collect()
    };
    let mut remakes = Vec::new();
    let mut changed = Vec::new();
    let mut parked = Vec::new();
    let (mut moved, mut moved_bytes) = (0u64, 0u64);
    for p in checked {
        let ptr = Arc::as_ptr(&p.hosted) as usize;
        let its = slots.remove(&ptr).unwrap_or_default();
        let why = if lingering.contains(&ptr) {
            Some(Abort::Lingering)
        } else if its.iter().any(|h| held.contains(h)) {
            Some(Abort::Held)
        } else {
            None
        };
        if let Some(why) = why {
            aborted[why as usize] += 1;
            gone.push(p.new);
            continue;
        }
        // The swap, with the checks again under the lock.
        let swapped = {
            let mut made = p.hosted.made.write().unwrap_or_else(|e| e.into_inner());
            match made.as_mut().and_then(Option::as_mut) {
                Some(m) if m.texture == p.old && p.hosted.writes.load(Relaxed) == p.writes && p.hosted.queued.load(Relaxed) == 0 => {
                    let old_bytes = m.bytes;
                    m.texture = p.new.clone();
                    m.bytes = p.new_bytes;
                    m.heap = p.new_heap;
                    Some((old_bytes, m.pool))
                }
                _ => None,
            }
        };
        let Some((old_bytes, pool)) = swapped else {
            aborted[Abort::Replaced as usize] += 1;
            gone.push(p.new);
            continue;
        };
        with_heaps(|heaps| {
            remove_member(heaps, ptr, p.old_heap, old_bytes, true);
            let rec = heaps.entry(p.new_heap).or_insert_with(|| HeapRec { pool, live: 0, members: HashMap::new(), evacuated: false });
            if rec.members.insert(ptr, Arc::downgrade(&p.hosted)).is_none() {
                rec.live += p.new_bytes;
            }
        });
        if old_bytes != p.new_bytes {
            super::ALIVE[1].fetch_add(p.new_bytes, Relaxed);
            super::ALIVE[1].fetch_sub(old_bytes, Relaxed);
        }
        changed.extend(addresses.remove(&ptr).unwrap_or_default());
        remakes.extend(its);
        parked.push(p.old);
        moved += 1;
        moved_bytes += p.new_bytes;
    }
    for address in changed {
        crate::descriptor::stage::changed(address, address + 1);
    }
    let remade = remakes.len() as u64;
    for slot in remakes {
        crate::descriptor::remake(slot, crate::descriptor::host::By::Drain);
    }
    for t in gone {
        crate::host::retire(t);
    }
    with_state(|s| {
        s.parked.extend(parked.into_iter().map(|t| (frame, t)));
        s.moved += moved;
        s.moved_bytes += moved_bytes;
        s.slots += remade;
        for (a, n) in s.aborted.iter_mut().zip(aborted) {
            *a += n;
        }
    });
}

/// The most live bytes a heap of a pool with `free` bytes free may hold to
/// be emptied (`block` the heaps' size): three eighths of a heap with a
/// heap and a half free in the pool, half with two and a half (PR #5238's
/// 24 and 32 MB of 64 MB heaps at 96 and 160 MB free), three quarters with
/// four: free space spread thin over many heaps (the 4 KiB pool's in a run
/// as an 8 GB card, 12-10: 167 MB free in 16 heaps, none half empty) is
/// taken back too.
fn max_live(free: u64, block: u64) -> u64 {
    if free >= block * 4 {
        block * 3 / 4
    } else if free >= block * 5 / 2 {
        block / 2
    } else if free >= block * 3 / 2 {
        block * 3 / 8
    } else {
        0
    }
}

/// With `LARP_TEXHEAP_TRIM=1` (off by default, read once) the compaction
/// keeps the heaps closer to what they hold: without it only heaps at most
/// three quarters live are ever emptied, and only with three heaps' worth
/// free, so a use spread evenly over heaps stays spread. A tester's RTX 5050
/// laptop (build 54) held 100 to 440 MB free in the streamed textures'
/// heaps with compaction on. The pace of the copies is as before.
fn trim_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_TEXHEAP_TRIM").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("texheap compaction: heaps up to seven eighths live are emptied too (LARP_TEXHEAP_TRIM=1)");
        }
        on
    })
}

/// [`MIN_FREE_HEAPS`] with [`trim_on`].
const TRIM_MIN_FREE_HEAPS: u64 = 2;

/// [`max_live`] with [`trim_on`].
fn trim_max_live(free: u64, block: u64) -> u64 {
    if free >= block * 3 / 2 { block * 7 / 8 } else { 0 }
}

/// The heap to empty: of `heaps` (heap, pool, live bytes), one of a pool
/// with a limit in `limit` (by pool, [`max_live`]), not empty, under its
/// limit, whose live bytes fit the pool's free space outside it with a
/// quarter heap to spare (`free` by pool, `block` the heaps' size); the
/// one being emptied (`active`) while it is eligible, else the sparsest.
fn select(heaps: &[(u64, u8, u64)], active: Option<u64>, limit: [u64; 3], free: [u64; 3], block: u64) -> Option<u64> {
    let eligible = |&(_, pool, live): &(u64, u8, u64)| {
        let p = usize::from(pool);
        p < 3 && p != 1 && limit[p] > 0 && live > 0 && live <= limit[p] && {
            let outside = free[p].saturating_sub(block.saturating_sub(live));
            outside >= live + block / 4
        }
    };
    if let Some(a) = active
        && heaps.iter().any(|h| h.0 == a && eligible(h))
    {
        return Some(a);
    }
    heaps.iter().filter(|h| eligible(h)).min_by_key(|h| h.2).map(|h| h.0)
}

/// The next copies out of the heap being emptied ([`tick`]).
fn plan(_number: u64) -> Vec<Planned> {
    let now = Instant::now();
    let urgent = crate::cardmem::give_back_urgent();
    let trim = !urgent && trim_on();
    let (every, in_flight_bytes, in_flight_count, min_free) = if urgent {
        (URGENT_PLAN_EVERY, URGENT_IN_FLIGHT_BYTES, URGENT_IN_FLIGHT_COUNT, URGENT_MIN_FREE_HEAPS)
    } else if trim {
        (PLAN_EVERY, IN_FLIGHT_BYTES, IN_FLIGHT_COUNT, TRIM_MIN_FREE_HEAPS)
    } else {
        (PLAN_EVERY, IN_FLIGHT_BYTES, IN_FLIGHT_COUNT, MIN_FREE_HEAPS)
    };
    let go = with_state(|s| {
        if s.last_plan.is_some_and(|t| now.duration_since(t) < every) {
            return false;
        }
        s.last_plan = Some(now);
        let bytes: u64 = s.pending.iter().map(|p| p.planned.new_bytes).sum();
        s.pending.len() < in_flight_count && bytes < in_flight_bytes
    });
    if !go {
        return Vec::new();
    }
    let Some(host) = crate::host::host() else { return Vec::new() };
    let Some(stats) = crate::texheap::pool_stats() else { return Vec::new() };
    let block = crate::texheap::block();
    let free: [u64; 3] = std::array::from_fn(|p| stats[p][1].saturating_sub(stats[p][2]));
    if free[0] + free[2] < min_free * block {
        with_state(|s| s.victim = None);
        return Vec::new();
    }
    let limit: [u64; 3] = std::array::from_fn(|p| {
        if p == 1 || stats[p][0] < 2 {
            0
        } else if urgent {
            block - 1
        } else if trim {
            trim_max_live(free[p], block)
        } else {
            max_live(free[p], block)
        }
    });
    let (active, backoff) = with_state(|s| {
        s.backoff.retain(|_, until| *until > now);
        (s.victim, s.backoff.keys().copied().collect::<HashSet<u64>>())
    });
    let (victim, members) = with_heaps(|heaps| {
        let summary: Vec<(u64, u8, u64)> =
            heaps.iter().filter(|(h, _)| !backoff.contains(h)).map(|(&h, r)| (h, r.pool, r.live)).collect();
        let victim = select(&summary, active, limit, free, block)?;
        let members: Vec<Weak<Hosted>> = heaps.get(&victim)?.members.values().cloned().collect();
        Some((victim, members))
    })
    .unzip();
    with_state(|s| s.victim = victim);
    let (Some(victim), Some(members)) = (victim, members) else { return Vec::new() };
    let lingering: HashSet<usize> =
        super::with_registry(|r| r.lingering.values().map(|(_, h)| Arc::as_ptr(h) as usize).collect());
    let small = with_heaps(|heaps| heaps.get(&victim).is_some_and(|r| r.pool == 2));
    let most = match (urgent, small) {
        (false, false) => BATCH_COUNT,
        (false, true) => BATCH_COUNT_SMALL,
        (true, false) => URGENT_BATCH_COUNT,
        (true, true) => URGENT_BATCH_COUNT_SMALL,
    };
    let batch_most = if urgent { URGENT_BATCH_BYTES } else { BATCH_BYTES };
    let mut batch = Vec::new();
    let mut batch_bytes = 0u64;
    let mut stop: Option<Duration> = None;
    let mut sorted = false;
    for weak in members {
        let Some(hosted) = weak.upgrade() else { continue };
        // Never moved: a loaded handle's (a copy source too), one the title
        // may write.
        let loaded = hosted.rest != SHADER_READ;
        if loaded || (hosted.desc.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0) != 0 {
            stop = Some(PINNED_BACKOFF);
            with_state(|s| s.pinned[usize::from(!loaded)] += 1);
            break;
        }
        if !hosted.ready()
            || hosted.queued.load(Relaxed) != 0
            || hosted.relocating.load(Relaxed)
            || !hosted.copied_before_any_reader()
            || lingering.contains(&(Arc::as_ptr(&hosted) as usize))
        {
            continue;
        }
        let Some((old, bytes, heap)) = hosted
            .made
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(Option::as_ref)
            .map(|m| (m.texture.clone(), m.bytes, m.heap))
        else {
            continue;
        };
        if heap != victim {
            continue;
        }
        if batch.len() >= most || (!batch.is_empty() && batch_bytes + bytes > batch_most) {
            break;
        }
        if !sorted {
            crate::texheap::sort_for_relocation();
            sorted = true;
        }
        // SAFETY: a plain query of a live texture.
        let desc = unsafe { old.GetDesc() };
        let Some((new, new_bytes, new_heap)) = crate::texheap::relocate(host, &desc, victim) else {
            stop = Some(if urgent { URGENT_BACKOFF } else { BACKOFF });
            break;
        };
        let writes = hosted.writes.load(Relaxed);
        hosted.relocating.store(true, Relaxed);
        batch_bytes += bytes;
        batch.push(Planned { old, new, hosted, new_bytes, new_heap, old_heap: victim, writes });
    }
    if let Some(wait) = stop {
        with_state(|s| {
            s.backoff.insert(victim, now + wait);
            s.backoffs += 1;
            if s.victim == Some(victim) {
                s.victim = None;
            }
        });
    }
    batch
}

/// The compaction's counts since the start, for give-back mode's lines
/// (`crate::cardmem`): moved, heaps emptied, back-offs.
pub(crate) fn summary() -> String {
    let (moved, bytes, backoffs, pinned) = with_state(|s| (s.moved, s.moved_bytes, s.backoffs, s.pinned));
    format!(
        "texture compaction since the start: moved {moved} ({} MB), heaps emptied {}, back-offs {backoffs} (pinned {} + {})",
        bytes >> 20,
        EMPTIED.load(Relaxed),
        pinned[0],
        pinned[1]
    )
}

/// The line, every [`LINE_EVERY`].
fn line() {
    let now = Instant::now();
    let due = with_state(|s| {
        if s.last_line.is_some_and(|t| now.duration_since(t) < LINE_EVERY) {
            return false;
        }
        s.last_line = Some(now);
        true
    });
    if !due {
        return;
    }
    let Some(stats) = crate::texheap::pool_stats() else { return };
    let block = crate::texheap::block();
    let mb = |b: u64| b >> 20;
    // Of the tracked heaps: those at most half full, and their free bytes.
    let (tracked, sparse, sparse_free, live) = with_heaps(|heaps| {
        let mut sparse = 0u64;
        let mut sparse_free = 0u64;
        let mut live = 0u64;
        for r in heaps.values() {
            live += r.live;
            if r.live * 2 <= block {
                sparse += 1;
                sparse_free += block.saturating_sub(r.live);
            }
        }
        (heaps.len(), sparse, sparse_free, live)
    });
    let blocks: u64 = stats.iter().map(|p| p[0]).sum();
    let bytes: u64 = stats.iter().map(|p| p[1]).sum();
    let taken: u64 = stats.iter().map(|p| p[2]).sum();
    let compaction = with_state(|s| {
        let aborted: u64 = s.aborted.iter().sum();
        let why = ABORT_NAMES
            .iter()
            .zip(s.aborted)
            .filter(|(_, n)| *n > 0)
            .map(|(name, n)| format!("{name} {n}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "compaction {}: moved {} ({} MB), slots made again {}, aborted {aborted}{}{}, heaps emptied {}, back-offs {} \
             (pinned: {} by a loaded handle's texture, {} by one the title may write), in flight {}, parked {}, submission thread {} ms in all",
            if on() { "on" } else { "off" },
            s.moved,
            mb(s.moved_bytes),
            s.slots,
            if why.is_empty() { "" } else { " (" },
            if why.is_empty() { String::new() } else { format!("{why})") },
            EMPTIED.load(Relaxed),
            s.backoffs,
            s.pinned[0],
            s.pinned[1],
            s.pending.len(),
            s.parked.len(),
            s.busy_us / 1000,
        )
    });
    tracing::info!(
        "texheap: {blocks} heaps of {} MB ({} textures, {} targets, {} on 4 KiB), {} MB; taken {} MB, free {} MB \
         (textures {}, targets {}, 4 KiB {}); tracked {tracked} heaps, live {} MB, {sparse} at most half full with {} MB \
         free; {compaction}",
        mb(block),
        stats[0][0],
        stats[1][0],
        stats[2][0],
        mb(bytes),
        mb(taken),
        mb(bytes.saturating_sub(taken)),
        mb(stats[0][1].saturating_sub(stats[0][2])),
        mb(stats[1][1].saturating_sub(stats[1][2])),
        mb(stats[2][1].saturating_sub(stats[2][2])),
        mb(live),
        mb(sparse_free),
    );
}

#[cfg(test)]
mod tests {
    use super::{max_live, near_from, select, trim_max_live};

    const MB: u64 = 1 << 20;

    #[test]
    fn near_mode_is_off_unless_asked_for() {
        assert!(!near_from(None));
        assert!(!near_from(Some("0")));
        assert!(!near_from(Some("near")));
        assert!(near_from(Some(" 1 ")));
    }

    #[test]
    fn trim_takes_fuller_heaps() {
        const B: u64 = 32 << 20;
        assert_eq!(trim_max_live(B, B), 0);
        assert_eq!(trim_max_live(B * 2, B), B * 7 / 8);
        assert!(trim_max_live(B * 3, B) > max_live(B * 3, B));
    }

    #[test]
    fn max_live_scales_with_free_space() {
        let block = 64 * MB;
        assert_eq!(max_live(0, block), 0);
        assert_eq!(max_live(95 * MB, block), 0);
        assert_eq!(max_live(96 * MB, block), 24 * MB);
        assert_eq!(max_live(159 * MB, block), 24 * MB);
        assert_eq!(max_live(160 * MB, block), 32 * MB);
        assert_eq!(max_live(48 * MB, 32 * MB), 12 * MB);
        assert_eq!(max_live(256 * MB, block), 48 * MB);
    }

    #[test]
    fn select_picks_the_sparsest_that_fits_and_keeps_the_active_one() {
        let block = 64 * MB;
        let heaps = [
            (0x100, 1u8, 4 * MB),  // targets: never
            (0x200, 0, 30 * MB),   // over 24
            (0x300, 0, 12 * MB),   // eligible
            (0x400, 0, 6 * MB),    // eligible, sparsest
            (0x500, 2, 20 * MB),   // 4 KiB pool, eligible
            (0x600, 0, 0),         // empty: never
        ];
        let limit = [24 * MB, 0, 24 * MB];
        let free = [200 * MB, 0, 120 * MB];
        assert_eq!(select(&heaps, None, limit, free, block), Some(0x400));
        assert_eq!(select(&heaps, Some(0x300), limit, free, block), Some(0x300));
        // The active one over its limit now: the sparsest.
        assert_eq!(select(&heaps, Some(0x200), limit, free, block), Some(0x400));
        // No room outside the heap for its textures: none of that pool.
        assert_eq!(select(&heaps, None, limit, [60 * MB, 0, 0], block), None);
        assert_eq!(select(&heaps, None, [0; 3], free, block), None);
    }

    /// Give-back mode's limit (any heap not full): a heap over the calm
    /// limit is taken where the room outside it holds its textures, and not
    /// where it does not.
    #[test]
    fn urgent_limit_takes_fuller_heaps_where_they_fit() {
        let block = 32 * MB;
        let heaps = [(0x10, 0u8, 20 * MB), (0x20, 0, 28 * MB)];
        let calm = [max_live(40 * MB, block), 0, 0];
        let urgent = [block - 1, 0, 0];
        assert_eq!(select(&heaps, None, calm, [40 * MB, 0, 0], block), None);
        // 39 MB free in all, 12 of it in 0x10: 27 outside < 20 + 8; 0x20: 35 < 28 + 8.
        assert_eq!(select(&heaps, None, urgent, [39 * MB, 0, 0], block), None);
        // 60 MB free: 48 outside 0x10 >= 28.
        assert_eq!(select(&heaps, None, urgent, [60 * MB, 0, 0], block), Some(0x10));
    }
}
