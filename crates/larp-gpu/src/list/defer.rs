//! Deferred recording (`LARP_DEFER=1`, off by default): the title's draw
//! calls on a list are kept as they come and recorded by the layer's own
//! threads, in pieces of a few hundred draws at once, each into a host list
//! of its own.
//!
//! The title records its frame on eight threads, but one list at a time per
//! thread, and the layer's work per draw (the bind of a draw's tables and
//! views, `crate::draw`) is several times the title's own: one long list (the
//! lighting pass, a few thousand indirect executions) is the tail of every
//! frame, recorded on one thread while the others wait (`fps-loop`
//! `floor-report.md`, `deferred-design.md`).
//!
//! **What is kept, and how.** Once a list has had [`start_draws`] draws
//! recorded the usual way, its calls of the draw state, its draws,
//! dispatches and indirect executions, its barrier groups and its pipeline
//! syncs are kept ([`Op`]) with what the title had set when they came
//! ([`crate::draw::Prime`]), and return. Everything a call reads that is the
//! calling thread's or that the title may change right after the call is
//! read then: the thread's note of its last table fill
//! (`crate::tablefill::noted`), a root view's size (`crate::rootsize`), the
//! render target views at the handles set, the barrier groups' bytes, the
//! indirect signature and buffers' addresses. The rest (descriptor tables,
//! constants, buffers) the console reads when the list runs, so the title
//! keeps them as they are until then: reading them later, before the list
//! is submitted, reads what the card would.
//!
//! Every [`seg_draws`] draws the calls kept so far become a piece
//! ([`Segment`]), recorded by a thread of the pool ([`pool`]): a new host
//! list, a cleared draw state given what the title had set at the piece's
//! start ([`crate::draw::State::prime`]), then the calls. Pieces are
//! independent of each other: each is what a list cut at a wait is, after
//! the cut (`super::cut`).
//!
//! Copies, clears, legacy barriers and bottom-of-pipe value writes are kept
//! too, in their place among the others ([`call`]): what they read that the
//! title may change (a target view's record, the clear colour and
//! rectangles, the barriers) is read at the call, the rest when the piece is
//! recorded.
//!
//! **Where it ends.** Any other call on the list (a write of a memory value
//! a queue waits for, a query, the layer's own work on it, its close)
//! first ends the keeping ([`drain`]): the last piece is recorded on the
//! calling thread, the others the pool has not begun too, and it waits for
//! the rest. The list's host lists are then, in order, the one recorded before
//! the keeping began, the pieces, and a new host list given what the title has
//! set (none at the close: the last piece is the list's host list, closed).
//! Each is a part of the list without waits (`super::Part`), with its draw
//! state, which goes with it to its submission. So when a list is closed,
//! and before anything else is recorded into it, it is exactly what it is
//! without the keeping, cut into more host lists.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

use super::{List, Part, This, fresh_list, spare_state};
use crate::descriptor::RtvRecord;
use crate::draw::{IndexView, Prime, VertexView};

/// `LARP_DEFER=1`.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        // On by default (12-10: 2-2.5 ms a frame where the CPU bounds it,
        // pictures clean in 9 runs) on PCs with 12 or more logical CPUs,
        // whose cores the title's recording threads leave idle;
        // `LARP_DEFER=0` off, `=1` on whatever the count.
        let cpus = crate::cpus::logical();
        let on = match std::env::var("LARP_DEFER").ok().as_deref().map(str::trim) {
            Some("0") => false,
            Some("1") => true,
            _ => cpus >= 12,
        };
        if on {
            tracing::info!(
                start = start_draws(),
                piece = seg_draws(),
                threads = threads(),
                "deferred recording on (LARP_DEFER=1): a list's draws after its first {} are recorded in pieces of {} \
                 by {} threads",
                start_draws(),
                seg_draws(),
                threads()
            );
        }
        on
    })
}

fn env_u32(name: &str, default: u32) -> u32 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).filter(|&n| n > 0).unwrap_or(default)
}

/// Draws per piece (`LARP_DEFER_PIECE`): 128, and 512 on a card under 10 GB
/// (`crate::cardmem::small_system`, `LARP_EMULATE_CARD_MB` counted): each
/// piece takes bind tables of its own, and pieces of 512 took 90 MB less of
/// them (159 against 253 MB) at the same frame time (22.2 against 22.4 ms,
/// STUTTER.md fix 4, runs gd2 and m1).
fn seg_draws() -> u32 {
    static N: OnceLock<u32> = OnceLock::new();
    *N.get_or_init(|| {
        let small = crate::host::host().is_some_and(|h| crate::cardmem::small_system(h.adapter_memory()));
        env_u32("LARP_DEFER_PIECE", piece_default(small))
    })
}

/// [`seg_draws`] when no switch names it.
fn piece_default(small_card: bool) -> u32 {
    if small_card { 512 } else { 128 }
}

#[cfg(test)]
mod piece_tests {
    #[test]
    fn pieces_are_larger_on_a_small_card() {
        assert_eq!(super::piece_default(false), 128);
        assert_eq!(super::piece_default(true), 512);
    }
}

/// Draws a list records the usual way before its calls are kept
/// (`LARP_DEFER_START`, as a piece): a short list is not worth a piece.
fn start_draws() -> u32 {
    static N: OnceLock<u32> = OnceLock::new();
    *N.get_or_init(|| env_u32("LARP_DEFER_START", seg_draws()))
}

/// What an indirect execution counts as against [`seg_draws`] and
/// [`start_draws`] (`LARP_DEFER_EI_WEIGHT`, 4): one costs the layer several
/// draws' work (its arguments' clamp, its signature), and the lighting pass
/// is mostly them.
fn ei_weight() -> u32 {
    static N: OnceLock<u32> = OnceLock::new();
    *N.get_or_init(|| env_u32("LARP_DEFER_EI_WEIGHT", 4))
}

/// `LARP_DEFER_TIMES=1`: the pieces' recording is timed by its steps and
/// kinds of call ([`TIMES`]), reported with the counts.
fn times() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_DEFER_TIMES").is_ok_and(|v| v.trim() == "1"))
}

/// The steps of a piece's recording ([`times`]): a host list and a draw
/// state taken, the state primed, the calls by kind (state, draws, indirect
/// executions, barriers and syncs, other calls), the host list closed.
const STEPS: [&str; 8] = ["open", "prime", "state", "draws", "indirect", "barriers", "calls", "close"];
static TIMES: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static STEP_OPS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

fn step_of(op: &Op) -> usize {
    match op {
        Op::Draw(..) | Op::DrawIndexed(..) | Op::Dispatch(..) | Op::Mesh(..) => 3,
        Op::Indirect { .. } => 4,
        Op::Barriers(_) | Op::SyncWait => 5,
        Op::Call(_) => 6,
        _ => 2,
    }
}

/// The pool's threads (`LARP_DEFER_THREADS`; half the logical processors
/// less two, at least 2 and at most 8).
fn threads() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        let cpus = crate::cpus::logical();
        env_u32("LARP_DEFER_THREADS", (cpus / 2).saturating_sub(2).clamp(2, 8) as u32) as usize
    })
}

/// A list's keeping, in [`List`]: while `capture` is there its calls are kept.
#[derive(Default)]
pub(super) struct Slot {
    capture: Option<Box<Capture>>,
    /// Draws recorded the usual way since the list's reset (a list that was
    /// kept once is kept again right after a drain: it is a long one).
    draws: u32,
    /// The list's host list is a piece the pool closed: the title's close
    /// closes nothing more.
    pub(super) closed: bool,
    /// For the report, since the list's reset: draws (indirect executions
    /// apart) recorded the usual way and kept, pieces, drains not at the
    /// close; and the total of its last recording.
    stats: Stats,
    last_total: u32,
}

#[derive(Default, Clone, Copy)]
struct Stats {
    immediate: u32,
    kept: u32,
    indirect: u32,
    pieces: u32,
    drains: u32,
}

impl Slot {
    pub(super) fn reset(&mut self) {
        self.capture = None;
        self.draws = 0;
        self.closed = false;
        self.stats = Stats::default();
    }
}

/// One call kept. Slices live in the piece's [`Side`], by start and count.
#[derive(Clone, Copy)]
enum Op {
    Topology(u32),
    Viewports(u32, u32),
    Scissors(u32, u32),
    Blend(Option<[f32; 4]>),
    Stencil(u32),
    DepthBounds(f32, f32),
    QuadMask(u64),
    Heaps([usize; 2]),
    Pipeline(usize),
    Table { compute: bool, slot: u32, handle: u64, noted: Option<u64> },
    Constants { compute: bool, slot: u32, offset: u32, at: u32, count: u32 },
    View { compute: bool, slot: u32, address: u64, size: u64 },
    Index(Option<IndexView>),
    Vertex { start: u32, at: u32, count: u32 },
    VertexClear { start: u32, count: u32 },
    Targets { at: u32, count: u32, depth: u64, views: u32, views_count: u32, depth_view: Option<RtvRecord> },
    Draw(u32, u32, u32, u32),
    DrawIndexed(u32, u32, u32, i32, u32),
    Dispatch(u32, u32, u32, bool),
    Mesh(u32),
    Indirect { signature: usize, kind: u32, stride: u32, max: u32, address: u64, counter: Option<u64> },
    Barriers(u32),
    SyncWait,
    /// A call of another kind ([`call`]), by its place in [`Side::calls`].
    Call(u32),
}

/// A call kept that records into the piece's host list ([`call`]).
type Call = Box<dyn FnOnce(&crate::host::HostList) + Send>;

/// The slices the calls of a piece name.
#[derive(Default)]
struct Side {
    words: Vec<u32>,
    viewports: Vec<D3D12_VIEWPORT>,
    rects: Vec<RECT>,
    vertex: Vec<VertexView>,
    handles: Vec<u64>,
    records: Vec<RtvRecord>,
    barriers: Vec<crate::barriers::OwnedGroups>,
    calls: Vec<Option<Call>>,
}

/// The calls of one piece and what the title had set where it begins.
struct Batch {
    start: Prime,
    ops: Vec<Op>,
    side: Side,
}

/// What a piece was recorded into: closed, and the draw state that named
/// its slots, which goes with it.
struct Out {
    host: crate::host::HostList,
    state: crate::draw::State,
}
// SAFETY: D3D12 lists are free-threaded and the state's resources too; a
// piece is touched by one thread at a time (its recorder, then the list's).
unsafe impl Send for Out {}
// SAFETY: as above; `Batch` holds title addresses and copied views.
unsafe impl Send for Batch {}

struct Segment {
    batch: Mutex<Option<Box<Batch>>>,
    /// Taken by the thread that records it (the pool's, or the list's at a
    /// drain).
    claimed: AtomicBool,
    done: AtomicBool,
    out: Mutex<Option<Out>>,
    waiter: Mutex<Option<std::thread::Thread>>,
}

impl Segment {
    fn new(batch: Box<Batch>) -> Segment {
        Segment {
            batch: Mutex::new(Some(batch)),
            claimed: AtomicBool::new(false),
            done: AtomicBool::new(false),
            out: Mutex::new(None),
            waiter: Mutex::new(None),
        }
    }

    fn claim(&self) -> bool {
        !self.claimed.swap(true, Acquire)
    }

    /// Records the piece on this thread (it was claimed).
    fn record(&self) {
        let started = std::time::Instant::now();
        let batch = self.batch.lock().unwrap_or_else(|e| e.into_inner()).take();
        let timed = times();
        let mut spent = [0u64; 8];
        let mut counted = [0u64; 8];
        let out = batch.and_then(|batch| {
            let mut at = std::time::Instant::now();
            let lap = |step: usize, at: &mut std::time::Instant, spent: &mut [u64; 8]| {
                let now = std::time::Instant::now();
                spent[step] += now.duration_since(*at).as_nanos() as u64;
                *at = now;
            };
            let host = fresh_list()?;
            let mut state = spare_state();
            let Batch { start, ops, mut side } = *batch;
            lap(0, &mut at, &mut spent);
            let recorded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                state.prime(&start, &host);
                if timed {
                    lap(1, &mut at, &mut spent);
                    for op in &ops {
                        let step = step_of(op);
                        apply(*op, &mut side, &host, &mut state);
                        lap(step, &mut at, &mut spent);
                        counted[step] += 1;
                    }
                } else {
                    for op in &ops {
                        apply(*op, &mut side, &host, &mut state);
                    }
                }
            }));
            if timed {
                at = std::time::Instant::now();
            }
            if recorded.is_err() {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::error!("deferred recording: a piece's recording panicked; the piece is cut short"));
            }
            host.close();
            if timed {
                lap(7, &mut at, &mut spent);
            }
            Some(Out { host, state })
        });
        if timed {
            for i in 0..8 {
                TIMES[i].fetch_add(spent[i], Relaxed);
                STEP_OPS[i].fetch_add(counted[i], Relaxed);
            }
        }
        *self.out.lock().unwrap_or_else(|e| e.into_inner()) = out;
        COUNTS[RECORD_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
        self.done.store(true, Release);
        if let Some(t) = self.waiter.lock().unwrap_or_else(|e| e.into_inner()).take() {
            t.unpark();
        }
    }

    fn wait(&self) {
        while !self.done.load(Acquire) {
            *self.waiter.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::thread::current());
            if self.done.load(Acquire) {
                break;
            }
            std::thread::park_timeout(std::time::Duration::from_micros(500));
        }
    }
}

/// A list's calls being kept.
struct Capture {
    /// What the title has set so far.
    prime: Prime,
    /// The calls of the piece being filled, and its draws.
    open: Option<Box<Batch>>,
    draws: u32,
    /// The pieces handed to the pool, in order.
    segments: Vec<Arc<Segment>>,
    /// Draws and indirect executions kept (for the report).
    kept: u32,
    indirect: u32,
}

impl Capture {
    fn batch(&mut self) -> &mut Batch {
        let prime = &self.prime;
        self.open.get_or_insert_with(|| {
            Box::new(Batch { start: prime.clone(), ops: Vec::with_capacity(4 * seg_draws() as usize), side: Side::default() })
        })
    }

    fn push(&mut self, op: Op) {
        self.batch().ops.push(op);
    }

    /// A draw of any kind was kept (`weight`: what it counts as): a full
    /// piece goes to the pool.
    fn drawn(&mut self, weight: u32) {
        self.kept += 1;
        self.draws += weight;
        if self.draws >= seg_draws()
            && let Some(batch) = self.open.take()
        {
            self.draws = 0;
            let segment = Arc::new(Segment::new(batch));
            self.segments.push(segment.clone());
            COUNTS[PIECES].fetch_add(1, Relaxed);
            pool().push(segment);
        }
    }
}

fn list_of<'a>(this: This) -> &'a mut List {
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time, and only that thread keeps or drains its calls.
    unsafe { &mut *this.cast_mut().cast::<List>() }
}

/// The keeping of list `this`, if its calls are kept.
fn capture<'a>(this: This) -> Option<&'a mut Capture> {
    if this.is_null() || !on() {
        return None;
    }
    list_of(this).defer.capture.as_deref_mut()
}

/// A draw of any kind was recorded the usual way into list `this`: after
/// [`start_draws`] of them the list's calls are kept from here on, if it is
/// a list that runs draws (not a copy list) with no query open.
pub(super) fn drawn(this: This) {
    drawn_as(this, false);
}

/// [`drawn`] of an indirect execution.
pub(super) fn drawn_indirect(this: This) {
    drawn_as(this, true);
}

fn drawn_as(this: This, indirect: bool) {
    if this.is_null() || !on() {
        return;
    }
    let list = list_of(this);
    list.defer.stats.immediate += 1;
    list.defer.stats.indirect += u32::from(indirect);
    list.defer.draws += if indirect { ei_weight() } else { 1 };
    if list.defer.draws < start_draws() || list.defer.capture.is_some() || !matches!(list.kind, 0 | 2) {
        return;
    }
    let Some(host) = list.host.as_ref() else { return };
    if host.queries().open() {
        return;
    }
    let prime = list.state.lock().unwrap_or_else(|e| e.into_inner()).title_set();
    list.defer.capture = Some(Box::new(Capture { prime, open: None, draws: 0, segments: Vec::new(), kept: 0, indirect: 0 }));
    COUNTS[LISTS].fetch_add(1, Relaxed);
}

// The calls kept: each returns whether it kept the call (else the caller
// records it the usual way).

pub(super) fn topology(this: This, topology: u32) -> bool {
    let Some(c) = capture(this) else { return false };
    c.prime.set_topology(topology);
    c.push(Op::Topology(topology));
    true
}

pub(super) fn viewports(this: This, viewports: &[D3D12_VIEWPORT]) -> bool {
    let Some(c) = capture(this) else { return false };
    c.prime.set_viewports(viewports);
    let b = c.batch();
    let at = b.side.viewports.len() as u32;
    b.side.viewports.extend_from_slice(viewports);
    b.ops.push(Op::Viewports(at, viewports.len() as u32));
    true
}

pub(super) fn scissors(this: This, rects: &[RECT]) -> bool {
    let Some(c) = capture(this) else { return false };
    c.prime.set_scissors(rects);
    let b = c.batch();
    let at = b.side.rects.len() as u32;
    b.side.rects.extend_from_slice(rects);
    b.ops.push(Op::Scissors(at, rects.len() as u32));
    true
}

pub(super) fn blend_factor(this: This, factor: Option<&[f32; 4]>) -> bool {
    let Some(c) = capture(this) else { return false };
    c.prime.set_blend_factor(factor);
    c.push(Op::Blend(factor.copied()));
    true
}

pub(super) fn stencil_ref(this: This, reference: u32) -> bool {
    let Some(c) = capture(this) else { return false };
    c.prime.set_stencil_ref(reference);
    c.push(Op::Stencil(reference));
    true
}

pub(super) fn depth_bounds(this: This, min: f32, max: f32) -> bool {
    let Some(c) = capture(this) else { return false };
    c.prime.set_depth_bounds(min, max);
    c.push(Op::DepthBounds(min, max));
    true
}

pub(super) fn quad_mask(this: This, mask: u64) -> bool {
    let Some(c) = capture(this) else { return false };
    c.prime.set_quad_mask(mask);
    c.push(Op::QuadMask(mask));
    true
}

pub(super) fn heaps(this: This, heaps: &[This]) -> bool {
    let Some(c) = capture(this) else { return false };
    let sorted = crate::draw::heaps_of(heaps);
    c.prime.set_heaps(sorted);
    c.push(Op::Heaps(sorted));
    true
}

pub(super) fn pipeline(this: This, pipeline: This) -> bool {
    let Some(c) = capture(this) else { return false };
    c.prime.set_pipeline(pipeline as usize);
    c.push(Op::Pipeline(pipeline as usize));
    true
}

pub(super) fn table(this: This, compute: bool, slot: u32, handle: u64) -> bool {
    let Some(c) = capture(this) else { return false };
    // The calling thread's note, read now (it is the thread's own).
    let noted = crate::tablefill::noted(handle);
    c.prime.set_table(compute, slot, handle, noted);
    c.push(Op::Table { compute, slot, handle, noted });
    true
}

pub(super) fn constants(this: This, compute: bool, slot: u32, values: &[u32], offset: u32) -> bool {
    let Some(c) = capture(this) else { return false };
    c.prime.set_constants(compute, slot, values, offset);
    let b = c.batch();
    let at = b.side.words.len() as u32;
    b.side.words.extend_from_slice(values);
    b.ops.push(Op::Constants { compute, slot, offset, at, count: values.len() as u32 });
    true
}

pub(super) fn view(this: This, compute: bool, slot: u32, address: u64, size: u64) -> bool {
    let Some(c) = capture(this) else { return false };
    c.prime.set_view(compute, slot, address, size);
    c.push(Op::View { compute, slot, address, size });
    true
}

pub(super) fn index_buffer(this: This, view: Option<&IndexView>) -> bool {
    let Some(c) = capture(this) else { return false };
    c.prime.set_index_buffer(view);
    c.push(Op::Index(view.copied()));
    true
}

pub(super) fn vertex_buffers(this: This, start: u32, views: &[VertexView]) -> bool {
    let Some(c) = capture(this) else { return false };
    c.prime.set_vertex_buffers(start, views);
    let b = c.batch();
    let at = b.side.vertex.len() as u32;
    b.side.vertex.extend_from_slice(views);
    b.ops.push(Op::Vertex { start, at, count: views.len() as u32 });
    true
}

pub(super) fn clear_vertex_buffers(this: This, start: u32, count: u32) -> bool {
    let Some(c) = capture(this) else { return false };
    c.prime.clear_vertex_buffers(start, count);
    c.push(Op::VertexClear { start, count });
    true
}

pub(super) fn targets(this: This, handles: &[u64], depth: u64) -> bool {
    let Some(c) = capture(this) else { return false };
    // The views at the handles now: the title may write others there next.
    let mut views = Vec::with_capacity(handles.len());
    crate::draw::target_records(handles, &mut views);
    let depth_view = crate::descriptor::dsv_record(depth);
    c.prime.set_targets(handles, depth, &views, depth_view);
    let b = c.batch();
    let (at, views_at) = (b.side.handles.len() as u32, b.side.records.len() as u32);
    b.side.handles.extend_from_slice(handles);
    b.side.records.extend_from_slice(&views);
    b.ops.push(Op::Targets {
        at,
        count: handles.len() as u32,
        depth,
        views: views_at,
        views_count: views.len() as u32,
        depth_view,
    });
    true
}

pub(super) fn draw(this: This, vertices: u32, instances: u32, first: u32, first_instance: u32) -> bool {
    let Some(c) = capture(this) else { return false };
    c.push(Op::Draw(vertices, instances, first, first_instance));
    c.drawn(1);
    true
}

pub(super) fn draw_indexed(this: This, indices: u32, instances: u32, first: u32, base: i32, first_instance: u32) -> bool {
    let Some(c) = capture(this) else { return false };
    c.push(Op::DrawIndexed(indices, instances, first, base, first_instance));
    c.drawn(1);
    true
}

pub(super) fn dispatch(this: This, x: u32, y: u32, z: u32, threads: bool) -> bool {
    let Some(c) = capture(this) else { return false };
    c.push(Op::Dispatch(x, y, z, threads));
    c.drawn(1);
    true
}

pub(super) fn dispatch_mesh(this: This, x: u32) -> bool {
    let Some(c) = capture(this) else { return false };
    c.push(Op::Mesh(x));
    c.drawn(1);
    true
}

pub(super) fn indirect(
    this: This,
    signature: This,
    (kind, stride, max): (u32, u32, u32),
    address: u64,
    counter: Option<u64>,
) -> bool {
    let Some(c) = capture(this) else { return false };
    c.push(Op::Indirect { signature: signature as usize, kind, stride, max, address, counter });
    c.indirect += 1;
    c.drawn(ei_weight());
    true
}

pub(super) fn barrier_groups(this: This, count: u32, groups: *const u8) -> bool {
    let Some(c) = capture(this) else { return false };
    let owned = crate::barriers::own_groups(count, groups);
    let b = c.batch();
    b.ops.push(Op::Barriers(b.side.barriers.len() as u32));
    b.side.barriers.push(owned);
    true
}

pub(super) fn sync_wait(this: This) -> bool {
    let Some(c) = capture(this) else { return false };
    c.push(Op::SyncWait);
    true
}

/// Keeps call `f` of list `this` in its place among the calls kept, if its
/// calls are kept: `f` records into the host list of the piece when the
/// piece is recorded. Else gives `f` back.
pub(super) fn call<F: FnOnce(&crate::host::HostList) + Send + 'static>(this: This, f: F) -> Result<(), F> {
    let Some(c) = capture(this) else { return Err(f) };
    let b = c.batch();
    b.ops.push(Op::Call(b.side.calls.len() as u32));
    b.side.calls.push(Some(Box::new(f)));
    COUNTS[CALLS].fetch_add(1, Relaxed);
    Ok(())
}

/// Records kept call `op` into `list` with draw state `s`, as the call's
/// entry point records it the usual way (`super::state`).
fn apply(op: Op, side: &mut Side, list: &crate::host::HostList, s: &mut crate::draw::State) {
    let slice = |at: u32, n: u32| at as usize..(at + n) as usize;
    match op {
        Op::Topology(t) => s.set_topology(list, t),
        Op::Viewports(at, n) => s.set_viewports(list, &side.viewports[slice(at, n)]),
        Op::Scissors(at, n) => s.set_scissors(list, &side.rects[slice(at, n)]),
        Op::Blend(factor) => s.set_blend_factor(list, factor.as_ref()),
        Op::Stencil(r) => s.set_stencil_ref(list, r),
        Op::DepthBounds(min, max) => s.set_depth_bounds(list, min, max),
        Op::QuadMask(mask) => s.set_quad_mask(mask),
        Op::Heaps(heaps) => s.set_heaps_sorted(heaps),
        Op::Pipeline(p) => s.set_pipeline(p as This),
        Op::Table { compute, slot, handle, noted } => s.set_table_noted(compute, slot, handle, noted),
        Op::Constants { compute, slot, offset, at, count } => {
            s.set_constants(compute, slot, &side.words[slice(at, count)], offset)
        }
        Op::View { compute, slot, address, size } => s.set_view(compute, slot, address, size),
        Op::Index(view) => s.set_index_buffer(view.as_ref()),
        Op::Vertex { start, at, count } => s.set_vertex_buffers(start, &side.vertex[slice(at, count)]),
        Op::VertexClear { start, count } => s.clear_vertex_buffers(start, count),
        Op::Targets { at, count, depth, views, views_count, depth_view } => s.set_targets_records(
            list,
            &side.handles[slice(at, count)],
            depth,
            &side.records[slice(views, views_count)],
            depth_view,
        ),
        Op::Draw(v, i, f, fi) => s.draw(list, v, i, f, fi),
        Op::DrawIndexed(n, i, f, b, fi) => s.draw_indexed(list, n, i, f, b, fi),
        Op::Dispatch(x, y, z, threads) => s.dispatch(list, x, y, z, threads),
        Op::Mesh(x) => s.dispatch_mesh(list, x),
        Op::Indirect { signature, kind, stride, max, address, counter } => {
            let outcome = s.execute_indirect(list, (kind, stride, max), address, counter);
            if kind != super::DISPATCH {
                s.queried(list, matches!(outcome, crate::draw::IndirectOutcome::Ran));
            }
            super::indirect_outcome(outcome, signature as This, stride, max, Some(address), counter.is_some());
        }
        Op::Barriers(i) => {
            crate::barriers::title_groups_owned(list, &side.barriers[i as usize]);
        }
        Op::SyncWait => crate::barriers::sync_wait(list),
        Op::Call(i) => {
            if let Some(call) = side.calls[i as usize].take() {
                call(list);
            }
        }
    }
}

/// Why a list's keeping ended, for the counts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Why {
    Close,
    Other,
}

/// Ends the keeping of list `this`, if its calls are kept: every piece is
/// recorded (the last here, and any the pool has not begun), and the list's
/// host lists become the parts they make, in order (the module header).
/// Called first by everything that records into the list other than the
/// calls kept, and by its close.
#[track_caller]
pub(super) fn drain(this: This, why: Why) {
    if this.is_null() || !on() {
        return;
    }
    let list = list_of(this);
    let Some(mut capture) = list.defer.capture.take() else {
        return;
    };
    let started = std::time::Instant::now();
    if why == Why::Other {
        note_drain(std::panic::Location::caller());
    }
    COUNTS[DRAINS].fetch_add(1, Relaxed);
    // The last piece here, and every one the pool has not begun.
    if let Some(batch) = capture.open.take() {
        let segment = Arc::new(Segment::new(batch));
        segment.claimed.store(true, Relaxed);
        capture.segments.push(segment.clone());
        COUNTS[PIECES].fetch_add(1, Relaxed);
        COUNTS[HERE].fetch_add(1, Relaxed);
        segment.record();
    }
    for segment in capture.segments.iter().rev() {
        if segment.claim() {
            COUNTS[HERE].fetch_add(1, Relaxed);
            segment.record();
        }
    }
    let waited = std::time::Instant::now();
    for segment in &capture.segments {
        segment.wait();
    }
    let n = capture.segments.len();
    let stats = &mut list.defer.stats;
    (stats.kept, stats.indirect, stats.pieces) = (stats.kept + capture.kept, stats.indirect + capture.indirect, stats.pieces + n as u32);
    stats.drains += u32::from(why == Why::Other);
    COUNTS[SPLIT + usize::from(n > 1) + usize::from(n > 3) + usize::from(n > 7)].fetch_add(1, Relaxed);
    let wait_ns = waited.elapsed().as_nanos() as u64;
    COUNTS[WAIT_NS].fetch_add(wait_ns, Relaxed);
    LONGEST_NS[0].fetch_max(wait_ns, Relaxed);
    let mut outs: Vec<Out> = capture
        .segments
        .iter()
        .filter_map(|s| s.out.lock().unwrap_or_else(|e| e.into_inner()).take())
        .collect();
    // The host list recorded before the keeping began: a part before them.
    let mut state = list.state.lock().unwrap_or_else(|e| e.into_inner());
    let last = if why == Why::Close { outs.pop() } else { None };
    let tail = match last {
        Some(last) => {
            list.defer.closed = true;
            Some(last)
        }
        None => fresh_list().map(|host| {
            let mut fresh = spare_state();
            fresh.prime(&capture.prime, &host);
            Out { host, state: fresh }
        }),
    };
    let Some(tail) = tail else {
        // shortcut: no host list for what follows; the pieces stand
        // before the list's host list (said once).
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("deferred recording: no host list after the pieces; they are dropped (said once)"));
        return;
    };
    if let Some(before) = list.host.replace(tail.host) {
        before.close();
        let waits = std::mem::take(&mut list.gate);
        let old = std::mem::replace(&mut *state, tail.state);
        list.earlier.push(Part { waits, host: before, state: Some(old) });
    } else {
        *state = tail.state;
    }
    // (The pieces go between: `earlier` ends with the part before them.)
    for out in outs {
        list.earlier.push(Part { waits: Vec::new(), host: out.host, state: Some(out.state) });
    }
    drop(state);
    let drain_ns = started.elapsed().as_nanos() as u64;
    COUNTS[DRAIN_NS].fetch_add(drain_ns, Relaxed);
    LONGEST_NS[1].fetch_max(drain_ns, Relaxed);
    report();
}

/// List `this` is closed (after [`drain`]): its counts go to the report's
/// largest lists.
pub(super) fn closed(this: This) {
    if this.is_null() || !on() {
        return;
    }
    let list = list_of(this);
    let s = std::mem::take(&mut list.defer.stats);
    let total = s.immediate + s.kept;
    let last = std::mem::replace(&mut list.defer.last_total, total);
    if total < 256 {
        return;
    }
    let mut top = TOP.lock().unwrap_or_else(|e| e.into_inner());
    top.0 += 1;
    top.1.push((total, s, last));
    if top.1.len() > 64 {
        top.1.sort_by_key(|t| std::cmp::Reverse(t.0));
        top.1.truncate(8);
    }
}

/// Lists closed with 256 draws or more since the last report, and the
/// largest of them: total, counts, the total of the list's recording before.
static TOP: Mutex<(u64, Vec<(u32, Stats, u32)>)> = Mutex::new((0, Vec::new()));

/// The pool's threads and the pieces waiting for one.
struct Pool {
    queue: Mutex<VecDeque<Arc<Segment>>>,
    ready: Condvar,
}

impl Pool {
    fn push(&self, segment: Arc<Segment>) {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).push_back(segment);
        self.ready.notify_one();
    }

    fn work(&self) {
        loop {
            let segment = {
                let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(s) = queue.pop_front() {
                        break s;
                    }
                    queue = self.ready.wait(queue).unwrap_or_else(|e| e.into_inner());
                }
            };
            if segment.claim() {
                segment.record();
            }
        }
    }
}

/// Called first by each thread of the pool, if set
/// ([`on_recording_thread`]).
static ON_THREAD: OnceLock<fn()> = OnceLock::new();

/// `start` is called first by each thread of the pool of deferred recording
/// (`LARP_DEFER`): the sampler of `LARP_PROFILE` takes them with the title's
/// recording threads.
pub fn on_recording_thread(start: fn()) {
    let _ = ON_THREAD.set(start);
}

fn pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let made = POOL.get_or_init(|| Pool { queue: Mutex::new(VecDeque::new()), ready: Condvar::new() });
    STARTED.call_once(|| {
        for i in 0..threads() {
            // (8 MiB stacks: a recording may translate and make pipelines, `pipeline::worker_builder`)
            let _ = crate::pipeline::worker_builder().name(format!("larp deferred recording {i}")).spawn(|| {
                // Above the title's ordinary threads: a recording thread of the
                // title's waits for the pieces at its list's close.
                // SAFETY: the calling thread's own handle.
                unsafe {
                    let _ = windows::Win32::System::Threading::SetThreadPriority(
                        windows::Win32::System::Threading::GetCurrentThread(),
                        windows::Win32::System::Threading::THREAD_PRIORITY_ABOVE_NORMAL,
                    );
                }
                if let Some(start) = ON_THREAD.get() {
                    start();
                }
                pool().work();
            });
        }
    });
    made
}

const LISTS: usize = 0;
const PIECES: usize = 1;
const HERE: usize = 2;
const DRAINS: usize = 3;
const WAIT_NS: usize = 4;
const DRAIN_NS: usize = 5;
const RECORD_NS: usize = 6;
/// Drains by the pieces they ended: 1, 2-3, 4-7, 8 and more.
const SPLIT: usize = 7;
/// Calls kept in their place ([`call`]).
const CALLS: usize = 11;
static COUNTS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
/// Since the report's last line, ns: the longest single wait of a drain for
/// the pool's pieces, and the longest drain (STUTTER.md log line 7).
static LONGEST_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Drains for other than a close, by the file and line that asked.
static DRAIN_LINES: Mutex<Vec<((&'static str, u32), u64)>> = Mutex::new(Vec::new());

fn note_drain(at: &'static std::panic::Location<'static>) {
    let file = at.file();
    let file = file.rsplit(['/', '\\']).next().unwrap_or(file);
    let key = (file, at.line());
    let mut lines = DRAIN_LINES.lock().unwrap_or_else(|e| e.into_inner());
    match lines.iter_mut().find(|(l, _)| *l == key) {
        Some(at) => at.1 += 1,
        None => lines.push((key, 1)),
    }
}

/// Every 20 s: the counts since the last line, per second.
fn report() {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let Some(then) = *last else {
        *last = Some(now);
        return;
    };
    let secs = now.duration_since(then).as_secs_f64();
    if secs < 20.0 {
        return;
    }
    *last = Some(now);
    drop(last);
    let [lists, pieces, here, drains, wait, drain, record, one, few, more, most, calls] =
        std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed) as f64);
    let [longest_wait, longest_drain] = std::array::from_fn(|i| LONGEST_NS[i].swap(0, Relaxed) as f64 / 1e6);
    let mut lines = std::mem::take(&mut *DRAIN_LINES.lock().unwrap_or_else(|e| e.into_inner()));
    lines.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
    lines.truncate(6);
    let (long, mut top) = std::mem::take(&mut *TOP.lock().unwrap_or_else(|e| e.into_inner()));
    top.sort_by_key(|t| std::cmp::Reverse(t.0));
    top.truncate(4);
    let top: Vec<String> = top
        .iter()
        .map(|(total, s, last)| {
            format!(
                "{total} draws ({} indirect; {} the usual way, {} kept in {} pieces, {} drains; {last} before)",
                s.indirect, s.immediate, s.kept, s.pieces, s.drains
            )
        })
        .collect();
    tracing::info!(
        "deferred recording, per second: {:.0} lists kept, {:.0} pieces ({:.0} recorded by the list's thread), {:.0} \
         drains ({:?} not at a close: file, line, count), {:.0} other calls kept, list threads waiting {:.1} ms and draining {:.1} ms, \
         pieces recorded in {:.1} ms; drains of 1, 2-3, 4-7, 8+ pieces {:.0} {:.0} {:.1} {:.1}; the longest single wait \
         of a drain for its pieces {:.2} ms, the longest drain {:.2} ms",
        lists / secs,
        pieces / secs,
        here / secs,
        drains / secs,
        lines,
        calls / secs,
        wait / secs / 1e6,
        drain / secs / 1e6,
        record / secs / 1e6,
        one / secs,
        few / secs,
        more / secs,
        most / secs,
        longest_wait,
        longest_drain
    );
    if times() {
        let steps: Vec<String> = (0..8)
            .map(|i| {
                let (ns, n) = (TIMES[i].swap(0, Relaxed) as f64, STEP_OPS[i].swap(0, Relaxed) as f64);
                if n > 0.0 {
                    format!("{} {:.1} ({:.0} calls, {:.2} us each)", STEPS[i], ns / secs / 1e6, n / secs, ns / n / 1e3)
                } else {
                    format!("{} {:.1}", STEPS[i], ns / secs / 1e6)
                }
            })
            .collect();
        tracing::info!("deferred recording, the pieces' recording by step, ms per second: {}", steps.join(", "));
    }
    tracing::info!(
        "deferred recording: {:.1} lists a second closed with 256 draws or more; the largest: {}",
        long as f64 / secs,
        top.join(" | ")
    );
}
