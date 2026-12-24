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
//! without the keeping, cut into more host lists. With `LARP_DEFER_LATE=1`
//! ([`closes_late`]) that holds not at the close but when the list is
//! submitted or reset ([`settle`]).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

mod ahead;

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

    #[test]
    fn calls_are_kept_early_on_a_large_card_that_asks() {
        assert!(super::early_allowed(Some("auto"), false) && super::early_allowed(Some(" auto "), false));
        assert!(!super::early_allowed(Some("auto"), true));
        for set in [None, Some(""), Some("1"), Some("32")] {
            assert!(!super::early_allowed(set, false), "{set:?}");
        }
    }
}

/// Draws a list records the usual way before its calls are kept
/// (`LARP_DEFER_START`, as a piece): a short list is not worth a piece.
/// `auto`: [`EARLY_START`] while closes are late ([`closes_late`]) on a card
/// of 10 GB or more (each piece takes bind tables of its own), whatever the
/// piece, else as a piece. Bench probe word for one start: `flag=ds<n>`.
fn start_draws() -> u32 {
    static N: OnceLock<(u32, bool)> = OnceLock::new();
    let (set, auto) = *N.get_or_init(|| {
        let small = crate::host::host().is_some_and(|h| crate::cardmem::small_system(h.adapter_memory()));
        let early = early_allowed(std::env::var("LARP_DEFER_START").ok().as_deref(), small);
        (env_u32("LARP_DEFER_START", seg_draws()), early)
    });
    let set = if auto && closes_late() { set.min(EARLY_START) } else { set };
    let epoch = crate::perfprobe::epoch();
    if epoch == 0 {
        return set;
    }
    // (The words are read once a probe: this is asked at every draw.)
    static WORD: AtomicU64 = AtomicU64::new(0);
    let kept = WORD.load(Relaxed);
    if kept >> 32 == u64::from(epoch) {
        return kept as u32;
    }
    let now = crate::perfprobe::word_num("ds").map_or(set, |n| n.clamp(1, 1 << 20) as u32);
    WORD.store(u64::from(epoch) << 32 | u64::from(now), Relaxed);
    now
}

/// Whether `LARP_DEFER_START` (`set`) lets calls be kept from [`EARLY_START`] on.
fn early_allowed(set: Option<&str>, small_card: bool) -> bool {
    set.is_some_and(|v| v.trim() == "auto") && !small_card
}

/// The draws a list whose close is late records itself, with `LARP_DEFER_START=auto`: 8 of the
/// lighting's indirect calls. Beside late closes from [`seg_draws`] on, with the early frame start
/// (12-23, the owner's settings, a card-bound frame): street 0.03 ms shorter, water 0.15, its
/// slowest 1 % 1.4 ms.
const EARLY_START: u32 = 32;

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
    /// The keeping its close ended without waiting for the pieces
    /// ([`closes_late`]): [`settle`] ends it.
    left: Option<Box<Capture>>,
}

impl Slot {
    /// The list is freed, maybe with pieces still out: none is recorded any
    /// more when the memory they read (the list's own among it) may go.
    pub(super) fn abandon(&mut self) {
        for segment in self.left.take().iter().flat_map(|c| &c.segments) {
            if !segment.claim() {
                segment.wait();
            }
        }
    }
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

/// The calls of one piece and what the title had set where it begins;
/// `compute`: the piece is recorded into a compute host list (a list of the
/// title's async compute, [`keeps_compute`]).
struct Batch {
    start: Prime,
    ops: Vec<Op>,
    side: Side,
    compute: bool,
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

/// Pieces made and not recorded yet ([`pieces_out`]).
static OUT: AtomicU64 = AtomicU64::new(0);

/// How many pieces of the title's lists are not recorded yet. With closes that do not wait
/// ([`closes_late`]) some may be out after the last of the title's recording threads is done.
pub fn pieces_out() -> u64 {
    OUT.load(Acquire)
}

/// The title let go of its last reference to a resource (0) or a pipeline (1). Counted while
/// pieces are out: one of them may still follow a pointer to it (the API forbids the title to let go of what a
/// list not run yet names, so none should; a count of 0 in play says that none does).
pub(crate) fn freed(kind: usize) {
    if OUT.load(Relaxed) != 0 {
        FREED[kind].fetch_add(1, Relaxed);
    }
}
static FREED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

impl Drop for Segment {
    fn drop(&mut self) {
        // (Given up unrecorded: its list was let go of.)
        if !*self.done.get_mut() {
            OUT.fetch_sub(1, Release);
        }
    }
}

impl Segment {
    fn new(batch: Box<Batch>) -> Segment {
        OUT.fetch_add(1, Relaxed);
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

    /// Records the piece on this thread (it was claimed). Whatever happens in it, it is done after it: the title's
    /// submitting thread waits for it ([`wait`](Segment::wait)) without an end.
    fn record(&self) {
        let recorded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.record_calls()));
        if recorded.is_err() {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::error!("deferred recording: opening or closing a piece's list panicked; the piece is left out"));
        }
        self.done.store(true, Release);
        OUT.fetch_sub(1, Release);
        if let Some(t) = self.waiter.lock().unwrap_or_else(|e| e.into_inner()).take() {
            t.unpark();
        }
    }

    fn record_calls(&self) {
        #[cfg(test)]
        assert!(!PANIC_FOR_TEST.get(), "asked for by a test");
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
            let host = fresh_list(batch.compute)?;
            let mut state = spare_state();
            let Batch { start, ops, mut side, .. } = *batch;
            let ops = sort_piece(ops, &side, &start);
            lap(0, &mut at, &mut spent);
            let recorded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                state.prime(&start, &host);
                let mut ahead = ahead::Ahead::new();
                if timed {
                    lap(1, &mut at, &mut spent);
                    for (i, op) in ops.iter().enumerate() {
                        let step = step_of(op);
                        ahead.before(&ops, i, &state);
                        apply(*op, &mut side, &host, &mut state);
                        lap(step, &mut at, &mut spent);
                        counted[step] += 1;
                    }
                    state.flush_multidraw(&host);
                } else {
                    for (i, op) in ops.iter().enumerate() {
                        ahead.before(&ops, i, &state);
                        apply(*op, &mut side, &host, &mut state);
                    }
                    state.flush_multidraw(&host);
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
    /// The list records into compute host lists ([`keeps_compute`]): so do
    /// its pieces.
    compute: bool,
    /// The title's occlusion queries begun among the calls kept and not
    /// ended yet, by heap and index ([`query`]): a piece ends only where
    /// none is open, so a query's Begin and End fall in one piece.
    queries: Vec<(usize, u32)>,
}

impl Capture {
    fn new(prime: Prime, compute: bool) -> Capture {
        Capture { prime, open: None, draws: 0, segments: Vec::new(), kept: 0, indirect: 0, compute, queries: Vec::new() }
    }

    fn batch(&mut self) -> &mut Batch {
        let (prime, compute) = (&self.prime, self.compute);
        self.open.get_or_insert_with(|| {
            Box::new(Batch {
                start: prime.clone(),
                ops: Vec::with_capacity(4 * seg_draws() as usize),
                side: Side::default(),
                compute,
            })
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
            && self.queries.is_empty()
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
    begin_keeping(list, true);
}

/// The calls of `list` are kept from here, if it has drawn [`start_draws`]
/// times, runs draws (not a copy list) and has no query open on its host
/// list (`draw`: asked by a draw, counted when a query stops it).
fn begin_keeping(list: &mut List, draw: bool) -> bool {
    // (A compute list that records into compute host lists
    // (`LARP_ASYNC_COMPUTE=1`) only with `LARP_DEFER_COMPUTE`: its pieces
    // are then compute host lists.)
    if list.defer.draws < start_draws() || list.defer.capture.is_some() || !matches!(list.kind, 0 | 2) {
        return false;
    }
    let compute = crate::queues::compute_list(list.kind);
    if compute && !keeps_compute() {
        return false;
    }
    let Some(host) = list.host.as_ref() else { return false };
    if host.compute() != compute {
        return false;
    }
    if host.queries().open() {
        if draw {
            COUNTS[QUERY_OPEN].fetch_add(1, Relaxed);
        }
        return false;
    }
    let prime = list.state.lock().unwrap_or_else(|e| e.into_inner()).title_set();
    list.defer.capture = Some(Box::new(Capture::new(prime, compute)));
    COUNTS[LISTS].fetch_add(1, Relaxed);
    if compute {
        COUNTS[COMPUTE_LISTS].fetch_add(1, Relaxed);
    }
    true
}

/// `LARP_DEFER_QUERIES=1` (off by default; with `LARP_DEFER` on): the
/// title's `BeginQuery` and `EndQuery` are kept in their place among the
/// calls kept, and recorded into the piece's host list
/// (`crate::query::begin` / `end`) when it is recorded, instead of ending
/// the keeping; a `BeginQuery` on a list that has drawn enough begins it.
/// A piece then ends only where no query kept is open ([`Capture::drawn`]),
/// so each query's segments and answer stay on one host list. With async
/// compute off the lighting phase (render phase 1, the longest job of the
/// frame) wraps its draws in occlusion queries, so none of its 3.7 ms of
/// recording calls was kept (phasesplit 12-18). Bench probe words for one
/// start: `flag=dq` keeps them while the switch is off, `flag=nodq` not
/// while it is on.
fn keeps_queries() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| {
        let on = std::env::var("LARP_DEFER_QUERIES").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("deferred recording: the title's occlusion queries are kept in their place, not ending the keeping (LARP_DEFER_QUERIES=1)");
        }
        on
    });
    compute_kept(on, crate::perfprobe::word("dq"), crate::perfprobe::word("nodq"))
}

/// The title's `BeginQuery` (`begin`) or `EndQuery` of query `index` in
/// `heap` on list `this`: kept in its place if the list's calls are kept
/// (or, a Begin, begin to be) and [`keeps_queries`]. Else false: the
/// caller records it the usual way (which ends the keeping).
pub(super) fn query(this: This, begin: bool, heap: This, kind: u32, index: u32) -> bool {
    if this.is_null() || !on() || !keeps_queries() {
        return false;
    }
    let list = list_of(this);
    if list.defer.capture.is_none() && !(begin && begin_keeping(list, false)) {
        return false;
    }
    let Some(c) = list.defer.capture.as_deref_mut() else { return false };
    let key = (heap as usize, index);
    note_query(&mut c.queries, key, begin);
    let heap = key.0;
    let b = c.batch();
    b.ops.push(Op::Call(b.side.calls.len() as u32));
    b.side.calls.push(Some(Box::new(move |host: &crate::host::HostList| {
        if begin {
            crate::query::begin(host, heap as This, kind, index);
        } else {
            crate::query::end(host, heap as This, kind, index);
        }
    })));
    COUNTS[QUERIES].fetch_add(1, Relaxed);
    true
}

/// The queries open among the calls kept, after a Begin (`begin`) or an
/// End of `key`: a query begun again stays once; an End of one not begun
/// among them changes nothing.
fn note_query(open: &mut Vec<(usize, u32)>, key: (usize, u32), begin: bool) {
    match (open.iter().position(|&k| k == key), begin) {
        (None, true) => open.push(key),
        (Some(at), false) => {
            open.remove(at);
        }
        _ => {}
    }
}

/// `LARP_DEFER_COMPUTE=1` (off by default; with `LARP_DEFER` on): the
/// title's async compute lists (`LARP_ASYNC_COMPUTE=1`, recorded into
/// compute host lists) are kept and recorded in pieces by the pool too,
/// each piece a compute host list of its own, submitted in order on the
/// list's compute queue. With async compute on, the lighting phase (render
/// phase 1, title +0x15b4aa0, the longest job of the frame) records most
/// of its dispatches into such a list on one recording thread (phasesplit
/// 12-18). Bench probe words for one start: `flag=dc` keeps them while the
/// switch is off, `flag=nodc` not while it is on.
fn keeps_compute() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| {
        let on = std::env::var("LARP_DEFER_COMPUTE").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("deferred recording: the title's async compute lists too, in compute host lists (LARP_DEFER_COMPUTE=1)");
        }
        on
    });
    compute_kept(on, crate::perfprobe::word("dc"), crate::perfprobe::word("nodc"))
}

/// [`keeps_compute`] of the switch and the probe's words.
fn compute_kept(switch: bool, word_on: bool, word_off: bool) -> bool {
    if switch { !word_off } else { word_on }
}

#[cfg(test)]
mod compute_tests {
    use super::compute_kept;

    #[test]
    fn the_switch_keeps_compute_lists_unless_a_word_says_not() {
        assert!(compute_kept(true, false, false));
        assert!(compute_kept(true, true, false));
        assert!(!compute_kept(true, false, true));
    }

    #[test]
    fn off_only_the_word_keeps_them() {
        assert!(!compute_kept(false, false, false));
        assert!(compute_kept(false, true, false));
        assert!(!compute_kept(false, false, true));
    }

    #[test]
    fn queries_kept_are_open_from_begin_to_end_once_each() {
        let mut open = Vec::new();
        super::note_query(&mut open, (1, 0), false);
        assert!(open.is_empty());
        super::note_query(&mut open, (1, 0), true);
        super::note_query(&mut open, (1, 0), true);
        super::note_query(&mut open, (1, 1), true);
        assert_eq!(open, vec![(1, 0), (1, 1)]);
        super::note_query(&mut open, (1, 0), false);
        assert_eq!(open, vec![(1, 1)]);
        super::note_query(&mut open, (1, 1), false);
        assert!(open.is_empty());
    }

    #[test]
    fn a_piece_ends_only_with_no_query_open() {
        let mut c = super::Capture::new(super::Prime::default(), false);
        c.queries.push((1, 0));
        c.push(super::Op::SyncWait);
        for _ in 0..super::seg_draws() + 4 {
            c.drawn(1);
        }
        assert!(c.segments.is_empty() && c.open.is_some());
    }

    #[test]
    fn a_compute_capture_makes_compute_pieces() {
        let mut c = super::Capture::new(super::Prime::default(), true);
        assert!(c.batch().compute);
        c.compute = false;
        c.open = None;
        assert!(!c.batch().compute);
    }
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

/// [`barrier_groups`] of a call copied already (the drain diet's, which
/// held it back): kept in its place among the calls kept, or given back.
pub(super) fn barrier_groups_owned(
    this: This,
    owned: crate::barriers::OwnedGroups,
) -> Result<(), crate::barriers::OwnedGroups> {
    let Some(c) = capture(this) else { return Err(owned) };
    let b = c.batch();
    b.ops.push(Op::Barriers(b.side.barriers.len() as u32));
    b.side.barriers.push(owned);
    Ok(())
}

/// For the tests of `super::dd_tests`: the calls of list `this` are kept
/// from here (false: deferred recording is off in this process).
#[cfg(test)]
pub(super) fn keep_for_test(this: This) -> bool {
    if !on() {
        return false;
    }
    list_of(this).defer.capture = Some(Box::new(Capture::new(Prime::default(), false)));
    true
}

/// For the tests of `super::dd_tests`: the keeping of list `this` ends
/// with nothing recorded; the calls kept that record, in order: a barrier
/// call (`Ok`) or the name of anything else. No piece went to the pool.
#[cfg(test)]
pub(super) fn kept_for_test(this: This) -> Vec<Result<crate::barriers::OwnedGroups, &'static str>> {
    let Some(mut capture) = list_of(this).defer.capture.take() else { return Vec::new() };
    assert!(capture.segments.is_empty(), "a piece went to the pool");
    let Some(batch) = capture.open.take() else { return Vec::new() };
    batch
        .ops
        .iter()
        .filter_map(|op| match *op {
            Op::Barriers(i) => Some(Ok(batch.side.barriers[i as usize].clone())),
            Op::Draw(..) | Op::DrawIndexed(..) | Op::Mesh(_) => Some(Err("draw")),
            Op::Dispatch(..) => Some(Err("dispatch")),
            Op::Indirect { .. } => Some(Err("indirect")),
            Op::SyncWait => Some(Err("sync")),
            Op::Call(_) => Some(Err("call")),
            _ => None,
        })
        .collect()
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
            s.flush_multidraw(list);
            crate::barriers::title_groups_owned(list, &side.barriers[i as usize]);
        }
        Op::SyncWait => {
            s.flush_multidraw(list);
            crate::barriers::sync_wait(list);
        }
        Op::Call(i) => {
            s.flush_multidraw(list);
            if let Some(call) = side.calls[i as usize].take() {
                call(list);
            }
        }
    }
}

// Depth-only draws ordered by pipeline (`LARP_DEPTH_SORT`).
//
// The title draws in its own order and often goes back to a pipeline it has
// just left. Draws that write depth alone, with one compare that keeps the
// nearest (or the farthest), leave the same depth in any order. Within one
// piece, a run of such draws is recorded pipeline by pipeline: each draw
// with exactly what the title had set for it, and after the run the state
// is the title's again.

/// `LARP_DEPTH_SORT`, read once: unset (or anything else) nothing is looked
/// at; `count` the runs and the pipeline changes are counted, nothing is
/// moved; `1` the runs are reordered (and counted).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SortMode {
    Off,
    Count,
    Reorder,
}

fn sort_mode_of(value: Option<&str>) -> SortMode {
    match value.map(str::trim) {
        Some("1") => SortMode::Reorder,
        Some("count") => SortMode::Count,
        _ => SortMode::Off,
    }
}

fn sort_mode() -> SortMode {
    static MODE: OnceLock<SortMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = sort_mode_of(std::env::var("LARP_DEPTH_SORT").ok().as_deref());
        match mode {
            SortMode::Off => {}
            SortMode::Count => tracing::info!(
                "depth-only draws of a piece of deferred recording: pipeline changes counted in the title's order and \
                 ordered by pipeline, recorded as before (LARP_DEPTH_SORT=count)"
            ),
            SortMode::Reorder => tracing::info!(
                "depth-only draws of a piece of deferred recording are recorded pipeline by pipeline (LARP_DEPTH_SORT=1)"
            ),
        }
        mode
    })
}

/// A part of the title's state one kept call sets whole.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Key {
    Pipeline,
    QuadMask,
    Topology,
    Viewports,
    Scissors,
    Blend,
    Stencil,
    DepthBounds,
    Heaps,
    Index,
    /// Root parameter (compute, slot).
    Root(bool, u32),
    /// The vertex buffers from this slot on.
    Vertex(u32),
}

/// What the calls at a [`Key`] must share to stand for one another: a root
/// parameter's kind (and a constants call's words), a vertex call's count.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Plain,
    Table,
    View,
    Constants(u32, u32),
    Vertex(u32),
    /// Calls of several shapes came: none stands for another.
    Mixed,
}

/// A key's value in a snapshot: the kept call that set it last (its index),
/// or one of these two.
/// Nothing in the piece that can be recorded again set it: it is as the
/// title had it before, or as a call left it that depends on what was there.
const UNSET: u32 = u32::MAX;
/// The quad mask as a pipeline set leaves it.
const RESET: u32 = u32::MAX - 1;

/// What [`sort_plan`] counted in one piece.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
struct SortCounts {
    /// Runs of two qualifying draws or more, and their draws.
    runs: u64,
    draws: u64,
    /// Host pipelines set for those draws in the title's order, and ordered
    /// by pipeline.
    title_sets: u64,
    sorted_sets: u64,
    /// Runs ended early at a call whose key has no call to record again.
    cuts: u64,
    /// Runs recorded in another order.
    moved: u64,
}

/// A run of qualifying draws being gathered.
struct Run {
    /// The first kept call that may be part of it.
    start: usize,
    /// The state where it starts, by key.
    entry: Vec<u32>,
    /// Its draws: the call, its host pipeline.
    draws: Vec<(u32, u64)>,
    /// The state at each draw, `keys` values a draw.
    snaps: Vec<u32>,
    /// The depth compare its draws share.
    func: u8,
}

/// Looks for runs of depth-only draws in a piece's kept calls and counts the
/// host pipelines set for them in the title's order and ordered by pipeline.
/// With `reorder`, gives the calls with those runs recorded pipeline by
/// pipeline (none if no run gains by it).
///
/// `pipeline` and `mask` are what the title had set where the piece begins.
/// `info` says of a title pipeline and quad mask whether a draw with them
/// qualifies, with the host pipeline's identity and its depth compare
/// (`crate::pipeline::host::HostPipeline::depth_sort`).
///
/// A run is made of draws, indexed draws, mesh dispatches and indirect
/// executions of those, each qualifying with the same compare, and the
/// state calls between them. It ends at anything else: a compute dispatch,
/// barriers, a pipeline sync, another kept call (copies, clears, value
/// writes), new targets, a viewport or scissor that differs, a draw that
/// does not qualify. It also ends before a state call whose key no call of
/// the piece can set again as it was ([`UNSET`]).
///
/// In the new order each draw is preceded by the calls that set what
/// differs between the draw recorded before it and itself, so it runs with
/// the state it had; after the last, the calls that set what the title's
/// last draw of the run had.
fn sort_plan(
    ops: &[Op],
    side: &Side,
    (mut pipeline, mut mask): (usize, Option<u64>),
    reorder: bool,
    info: &mut dyn FnMut(usize, Option<u64>) -> Option<(u64, u8)>,
) -> (Option<Vec<Op>>, SortCounts) {
    let mut counts = SortCounts::default();
    let mut keys: Vec<(Key, Shape)> = vec![(Key::Pipeline, Shape::Plain), (Key::QuadMask, Shape::Plain)];
    let mut now: Vec<u32> = vec![UNSET; 2];
    // The vertex slots by the start of the call that set them (+1), and
    // whether calls overlapped: then none stands for another.
    let mut vertex_owner = [0u8; 32];
    let mut vertex_mixed = false;
    let (mut viewports, mut scissors): (Option<(u32, u32)>, Option<(u32, u32)>) = (None, None);
    let mut out: Option<Vec<Op>> = None;
    let mut copied = 0;
    let mut run = Run { start: 0, entry: now.clone(), draws: Vec::new(), snaps: Vec::new(), func: 0 };
    let range = |at: u32, n: u32| at as usize..(at + n) as usize;

    for (i, &op) in ops.iter().enumerate() {
        // The key of a state call, with its shape; none for a call that ends a run.
        let mut keyed = match op {
            Op::Pipeline(_) => Some((Key::Pipeline, Shape::Plain)),
            Op::QuadMask(_) => Some((Key::QuadMask, Shape::Plain)),
            Op::Topology(_) => Some((Key::Topology, Shape::Plain)),
            Op::Viewports(..) => Some((Key::Viewports, Shape::Plain)),
            Op::Scissors(..) => Some((Key::Scissors, Shape::Plain)),
            Op::Blend(_) => Some((Key::Blend, Shape::Plain)),
            Op::Stencil(_) => Some((Key::Stencil, Shape::Plain)),
            Op::DepthBounds(..) => Some((Key::DepthBounds, Shape::Plain)),
            Op::Heaps(_) => Some((Key::Heaps, Shape::Plain)),
            Op::Index(_) => Some((Key::Index, Shape::Plain)),
            Op::Table { compute, slot, .. } => Some((Key::Root(compute, slot), Shape::Table)),
            Op::View { compute, slot, .. } => Some((Key::Root(compute, slot), Shape::View)),
            Op::Constants { compute, slot, offset, count, .. } => {
                Some((Key::Root(compute, slot), Shape::Constants(offset, count)))
            }
            Op::Vertex { start, count, .. } => Some((Key::Vertex(start), Shape::Vertex(count))),
            _ => None,
        };
        // Whether the call can be recorded again later with the same effect, and whether a run
        // may go on over it.
        let mut again = true;
        let mut same = true;
        match op {
            // A table bound with no fill noted keeps or asks anew by what the slot had.
            Op::Table { noted: None, .. } => again = false,
            Op::Vertex { start, count, .. } => {
                for slot in vertex_owner.iter_mut().skip(start as usize).take(count as usize) {
                    vertex_mixed |= *slot != 0 && u32::from(*slot) != start + 1;
                    *slot = (start + 1).min(255) as u8;
                }
                vertex_mixed |= start >= 255;
                again = !vertex_mixed;
            }
            Op::Viewports(at, n) => {
                same = viewports.is_some_and(|(a, m)| side.viewports[range(a, m)] == side.viewports[range(at, n)]);
                viewports = Some((at, n));
            }
            Op::Scissors(at, n) => {
                same = scissors.is_some_and(|(a, m)| side.rects[range(a, m)] == side.rects[range(at, n)]);
                scissors = Some((at, n));
            }
            _ => {}
        }
        let k = keyed.map(|(key, shape)| {
            let k = keys.iter().position(|&(have, _)| have == key).unwrap_or_else(|| {
                keys.push((key, shape));
                now.push(UNSET);
                keys.len() - 1
            });
            if keys[k].1 != shape {
                keys[k].1 = Shape::Mixed;
            }
            again &= keys[k].1 != Shape::Mixed;
            k
        });
        if !(again && same) {
            keyed = None;
        }

        let draw = match op {
            Op::Draw(..) | Op::DrawIndexed(..) | Op::Mesh(..) => true,
            Op::Indirect { kind, .. } => matches!(kind, 0 | 1 | 10),
            _ => false,
        };
        let qualified = if draw { info(pipeline, mask) } else { None };

        // Where the run gathered so far ends, if here: before this call's draw group (the state
        // calls since the last draw stay where they are, in front of the next run), or for good.
        let cut = match (keyed, k, qualified) {
            (Some(_), Some(k), _) => !run.draws.is_empty() && now[k] == UNSET,
            (None, _, Some((_, func))) => !run.draws.is_empty() && func != run.func,
            _ => false,
        };
        let ends = keyed.is_none() && qualified.is_none();
        if cut || ends {
            counts.cuts += u64::from(cut && run.draws.len() >= 2);
            let last = sort_close(ops, &run, reorder, &mut out, &mut copied, &mut counts);
            // What the next run starts from: after a cut, the state at the last draw.
            run.entry = match last {
                Some(at) if cut => run.snaps[at * run_width(&run)..].to_vec(),
                // (its room kept for the state copied into it below)
                _ if crate::smallcpu::reuse_room() => {
                    let mut entry = std::mem::take(&mut run.entry);
                    entry.clear();
                    entry
                }
                _ => Vec::new(),
            };
            run.start = if cut { run.draws.last().map_or(run.start, |d| d.0 as usize + 1) } else { i + 1 };
            run.draws.clear();
            run.snaps.clear();
        }

        // The call's effect on the state followed.
        match (keyed, k) {
            (Some((key, _)), Some(k)) => {
                now[k] = i as u32;
                match (key, op) {
                    (Key::Pipeline, Op::Pipeline(p)) => {
                        now[1] = RESET;
                        (pipeline, mask) = (p, None);
                    }
                    (Key::QuadMask, Op::QuadMask(m)) => mask = Some(m),
                    _ => {}
                }
            }
            // A state call that ends a run: a viewport or scissor that differs can be recorded
            // again, the others leave their key with no call for it.
            (None, Some(k)) => {
                now[k] = if again { i as u32 } else { UNSET };
                if vertex_mixed && matches!(op, Op::Vertex { .. }) {
                    for (at, (key, _)) in keys.iter().enumerate() {
                        if matches!(key, Key::Vertex(_)) {
                            now[at] = UNSET;
                        }
                    }
                }
            }
            _ => {}
        }
        if let Op::VertexClear { .. } = op {
            vertex_mixed = true;
            for (at, (key, _)) in keys.iter().enumerate() {
                if matches!(key, Key::Vertex(_)) {
                    now[at] = UNSET;
                }
            }
        }
        if ends {
            run.entry.clone_from(&now);
        }
        if let Some((host, func)) = qualified {
            if run.draws.is_empty() {
                run.func = func;
                // (keys met since the run began: as the title had them)
                run.entry.resize(keys.len(), UNSET);
            }
            run.draws.push((i as u32, host));
            run.snaps.extend_from_slice(&now);
        }
    }
    sort_close(ops, &run, reorder, &mut out, &mut copied, &mut counts);
    if let Some(out) = &mut out {
        out.extend_from_slice(&ops[copied..]);
    }
    (out, counts)
}

/// The keys in each of a run's snapshots.
fn run_width(run: &Run) -> usize {
    run.snaps.len() / run.draws.len().max(1)
}

/// Ends `run`: counts it and, with `reorder`, writes its calls to `out` in
/// the new order if that sets fewer pipelines (with the calls before it not
/// yet copied). The place of its last draw among its draws, if it has one.
fn sort_close(
    ops: &[Op],
    run: &Run,
    reorder: bool,
    out: &mut Option<Vec<Op>>,
    copied: &mut usize,
    counts: &mut SortCounts,
) -> Option<usize> {
    let n = run.draws.len();
    let last = n.checked_sub(1)?;
    if n < 2 {
        return Some(last);
    }
    let width = run_width(run);
    // The host pipelines in the order they first come, and each draw's place among them.
    let mut hosts: Vec<u64> = Vec::new();
    let rank: Vec<usize> = run
        .draws
        .iter()
        .map(|&(_, host)| {
            hosts.iter().position(|&h| h == host).unwrap_or_else(|| {
                hosts.push(host);
                hosts.len() - 1
            })
        })
        .collect();
    let title_sets = 1 + run.draws.windows(2).filter(|w| w[0].1 != w[1].1).count() as u64;
    let sorted_sets = hosts.len() as u64;
    counts.runs += 1;
    counts.draws += n as u64;
    counts.title_sets += title_sets;
    counts.sorted_sets += sorted_sets;
    if !reorder || sorted_sets >= title_sets {
        return Some(last);
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&d| rank[d]);
    let end = run.draws[last].0 as usize + 1;
    let to = out.get_or_insert_with(|| Vec::with_capacity(ops.len() + ops.len() / 2));
    let mark = to.len();
    to.extend_from_slice(&ops[*copied..run.start]);
    let snap = |d: usize| &run.snaps[d * width..(d + 1) * width];
    let mut entry = run.entry.clone();
    entry.resize(width, UNSET);
    let mut before: &[u32] = &entry;
    let mut whole = true;
    for &d in &order {
        whole &= sort_step(ops, before, snap(d), to);
        to.push(ops[run.draws[d].0 as usize]);
        before = snap(d);
    }
    whole &= sort_step(ops, before, snap(last), to);
    if !whole {
        // (not met: a key with no call to record again differs within a run)
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("depth sort: a run's state could not be set again; it is recorded in the title's order (said once)"));
        to.truncate(mark);
        to.extend_from_slice(&ops[*copied..end]);
    } else {
        counts.moved += 1;
    }
    *copied = end;
    Some(last)
}

/// Writes to `to` the calls that take the state from `before` to `after`
/// (snapshots by key). False if a key that differs has no call for it.
fn sort_step(ops: &[Op], before: &[u32], after: &[u32], to: &mut Vec<Op>) -> bool {
    let mut whole = true;
    let mut call = |at: u32, to: &mut Vec<Op>| match ops.get(at as usize) {
        Some(&op) => to.push(op),
        None => whole = false,
    };
    // The pipeline first: its set puts the quad mask back.
    let mut mask = before[1];
    if after[0] != before[0] || (after[1] == RESET && mask != RESET) {
        call(after[0], to);
        mask = RESET;
    }
    if after[1] != mask {
        call(after[1], to);
    }
    for k in 2..after.len() {
        if after[k] != before[k] {
            call(after[k], to);
        }
    }
    whole
}

/// [`sort_plan`]'s `info` in the game: the host pipeline of title pipeline
/// `pipeline` if it is made, its draws are not left out, it is one whose
/// draws may be recorded in another order, and `mask` leaves it whole.
fn sort_info(pipeline: usize, mask: Option<u64>) -> Option<(u64, u8)> {
    let this = pipeline as This;
    if this.is_null()
        || crate::perfprobe::active()
        || crate::pipeline::is_skipped(this)
        || crate::pipeline::is_builder(this)
    {
        return None;
    }
    let p = crate::pipeline::host_pipeline(this)?;
    if p.depth_sort == 0 || mask.is_some_and(|m| !crate::draw::State::quad_whole(m, p)) {
        return None;
    }
    Some((windows::core::Interface::as_raw(&p.pso) as u64, p.depth_sort))
}

/// Since the report's last line: pieces looked at, then [`SortCounts`]'s six.
static SORT: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
/// The frame the counts in [`SORT`] began at.
static SORT_FRAME: AtomicU64 = AtomicU64::new(0);

/// A piece's calls before they are recorded: counted, and with
/// `LARP_DEPTH_SORT=1` given back in the new order.
fn sort_piece(ops: Vec<Op>, side: &Side, start: &Prime) -> Vec<Op> {
    let mode = sort_mode();
    if mode == SortMode::Off {
        return ops;
    }
    let _ = SORT_FRAME.compare_exchange(0, crate::frame::current(), Relaxed, Relaxed);
    let (new, c) = sort_plan(&ops, side, start.pipeline_and_quad_mask(), mode == SortMode::Reorder, &mut sort_info);
    for (i, n) in [1, c.runs, c.draws, c.title_sets, c.sorted_sets, c.cuts, c.moved].into_iter().enumerate() {
        SORT[i].fetch_add(n, Relaxed);
    }
    new.unwrap_or(ops)
}

/// [`report`]'s line of the depth sort, per frame.
fn sort_report() {
    let mode = sort_mode();
    if mode == SortMode::Off {
        return;
    }
    let frame = crate::frame::current();
    let frames = frame.saturating_sub(SORT_FRAME.swap(frame, Relaxed)).max(1) as f64;
    let [pieces, runs, draws, title, sorted, cuts, moved] = std::array::from_fn(|i| SORT[i].swap(0, Relaxed) as f64 / frames);
    tracing::info!(
        "depth sort (LARP_DEPTH_SORT={}), per frame: {:.1} pieces looked at, {:.1} runs of depth-only draws with {:.0} \
         draws; host pipelines set for them {:.0} in the title's order, {:.0} ordered by pipeline, {:.0} saved; {:.1} \
         runs ended early at state from before the piece; {:.1} runs recorded in the new order",
        if mode == SortMode::Reorder { "1" } else { "count" },
        pieces,
        runs,
        draws,
        title,
        sorted,
        title - sorted,
        cuts,
        moved
    );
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
    if list_of(this).defer.left.is_some() {
        settle(this);
        return;
    }
    let list = list_of(this);
    let Some(mut capture) = list.defer.capture.take() else {
        return;
    };
    if why == Why::Close && closes_late() && (capture.open.is_some() || !capture.segments.is_empty()) {
        let out = OUT.load(Relaxed);
        COUNTS[OUT_AT].fetch_add(out, Relaxed);
        if out <= late_most() {
            leave(list, capture);
            return;
        }
        COUNTS[HELPED].fetch_add(1, Relaxed);
    }
    if why == Why::Other {
        note_drain(std::panic::Location::caller());
    }
    finish(list, &mut capture, why);
}

/// `LARP_DEFER_LATE=1` (off by default; with `LARP_DEFER` on): the title's
/// close of a list whose calls are kept hands the last piece to the pool as
/// well and returns; its pieces are collected, and what the pool has not
/// begun recorded, ahead of the list's submission ([`settle`]), on the
/// thread that submits. The recording threads spent 8.3 ms a frame together
/// at those closes, 1.8 to 2.0 of it waiting (street, 12-22), and about 1.1
/// on the one that ends last (render phase 1), which every frame waits for.
/// The title keeps what its list reads as it is until the list has run, so
/// a piece may be recorded at any time before the submission (the module
/// header). `auto`: with 12 logical processors or more. Never while DLSS Ray
/// Reconstruction answers: what it notes of the G-buffer, the reflections
/// and the glass goes by the order of recording (`crate::rr`), and a piece
/// recorded after the upscaler's list would leave it the last frame's. Bench
/// probe words for one start: `flag=dl` closes late while the switch is off,
/// `flag=nodl` not while it is on.
fn closes_late() -> bool {
    #[cfg(test)]
    if LATE_FOR_TEST.get() {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| {
        let on = crate::cpus::on_or_wide(std::env::var("LARP_DEFER_LATE").ok().as_deref());
        if on {
            tracing::info!("deferred recording: a list's close does not wait for its pieces, its submission does (LARP_DEFER_LATE)");
        }
        on
    });
    compute_kept(on, crate::perfprobe::word("dl"), crate::perfprobe::word("nodl")) && crate::dlss::upscaler() != crate::dlss::DLSS_RR
}

/// `LARP_DEFER_LATE_MOST=<n>` (unset: no limit; study word `lm<n>`): with
/// [`closes_late`], a close leaves its pieces only while no more than `n`
/// pieces of any list are out (handed over and not recorded yet). With more
/// the pool is behind, and the title's thread helps it as it does without
/// late closes: it records its last piece and those of the list the pool has
/// not begun. On the drive of 12-23 (10,000 draws a frame, 14 of 16
/// processors busy) late closes made no frame shorter on average and let
/// their length swing: 58 to 80 sudden long frames in 40 s against 7.
fn late_most() -> u64 {
    static MOST: OnceLock<u64> = OnceLock::new();
    let most = *MOST.get_or_init(|| {
        let most = late_most_of(std::env::var("LARP_DEFER_LATE_MOST").ok().as_deref());
        if most != u64::MAX {
            tracing::info!(most, "deferred recording: a close leaves its pieces only while no more are out (LARP_DEFER_LATE_MOST)");
        }
        most
    });
    crate::perfprobe::word_num("lm").unwrap_or(most)
}

fn late_most_of(value: Option<&str>) -> u64 {
    value.and_then(|v| v.trim().parse().ok()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod late_tests {
    use super::*;

    #[test]
    fn late_closes_have_no_limit_unless_one_is_named() {
        assert_eq!(late_most_of(None), u64::MAX);
        assert_eq!(late_most_of(Some("")), u64::MAX);
        assert_eq!(late_most_of(Some(" 6 ")), 6);
        assert_eq!(late_most_of(Some("0")), 0);
    }

    /// A piece whose recording panics is done, and counted down once; so is
    /// one given up unrecorded.
    #[test]
    fn a_piece_is_done_whatever_happens_in_it() {
        let piece = || {
            Segment::new(Box::new(Batch { start: Prime::default(), ops: Vec::new(), side: Side::default(), compute: false }))
        };
        // (Other tests may have pieces out at the same time: only this one's own are looked at.)
        let failed = Arc::new(piece());
        assert!(failed.claim() && !failed.claim());
        let recorder = failed.clone();
        std::thread::spawn(move || {
            PANIC_FOR_TEST.set(true);
            recorder.record();
        })
        .join()
        .unwrap();
        failed.wait();
        assert!(failed.done.load(Relaxed) && failed.out.lock().unwrap().is_none());
        assert!(pieces_out() < 1 << 32, "counted down once each: never below none");
        drop(failed);
        drop(piece());
        assert!(pieces_out() < 1 << 32);
    }
}

#[cfg(test)]
thread_local! {
    /// A piece recorded on this thread panics.
    static PANIC_FOR_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// This thread's closes are late, whatever the switch says.
    pub(super) static LATE_FOR_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// For the tests: whether the close of list `this` left it pieces to end.
#[cfg(test)]
pub(super) fn left_for_test(this: This) -> bool {
    list_of(this).defer.left.is_some()
}

/// For the tests: the calls of list `this` kept so far go to the pool as a
/// piece.
#[cfg(test)]
pub(super) fn piece_for_test(this: This) {
    if let Some(c) = list_of(this).defer.capture.as_deref_mut() {
        c.drawn(seg_draws());
    }
}

/// The title's close of `list` without waiting for its pieces
/// ([`closes_late`]).
fn leave(list: &mut List, mut capture: Box<Capture>) {
    if let Some(batch) = capture.open.take() {
        let segment = Arc::new(Segment::new(batch));
        capture.segments.push(segment.clone());
        COUNTS[PIECES].fetch_add(1, Relaxed);
        pool().push(segment);
    }
    COUNTS[LEFT].fetch_add(1, Relaxed);
    let stats = &mut list.defer.stats;
    (stats.kept, stats.indirect, stats.pieces) =
        (stats.kept + capture.kept, stats.indirect + capture.indirect, stats.pieces + capture.segments.len() as u32);
    // (The title's close closes nothing more.)
    list.defer.closed = true;
    list.defer.left = Some(capture);
}

/// The pieces of list `this` that its close left to the pool
/// ([`closes_late`]) are waited for and become its parts, closed. Before
/// anything reads the host side of a closed list: its submission, its
/// reset. Nothing for any other list.
pub(super) fn settle(this: This) {
    if this.is_null() || !on() {
        return;
    }
    let list = list_of(this);
    let Some(mut capture) = list.defer.left.take() else {
        return;
    };
    let started = std::time::Instant::now();
    let parts = finish(list, &mut capture, Why::Close);
    for (sum, ns) in SETTLE_PARTS.iter().zip(parts) {
        sum.fetch_add(ns, Relaxed);
    }
    // (No last piece to be the list's host list: an open one is.)
    if !std::mem::take(&mut list.defer.closed)
        && let Some(host) = list.host.as_ref()
    {
        host.close();
    }
    COUNTS[SETTLE_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
}

/// Every piece of `capture`, the calls kept of `list`, is recorded, and the
/// list's host lists become the parts they make ([`drain`]). The ns taken by
/// the pieces recorded here, waiting for those begun, and waiting for the
/// heap pass ([`SETTLE_PARTS`]).
fn finish(list: &mut List, capture: &mut Capture, why: Why) -> [u64; 3] {
    let started = std::time::Instant::now();
    COUNTS[DRAINS].fetch_add(1, Relaxed);
    // (Queries kept and still open: their pieces' closes give them the old
    // answer, a million samples, so nothing is culled by them.)
    COUNTS[QUERY_LOST].fetch_add(capture.queries.len() as u64, Relaxed);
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
    let here_ns = started.elapsed().as_nanos() as u64;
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
        None => fresh_list(crate::queues::compute_list(list.kind)).map(|host| {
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
        return [here_ns, wait_ns, 0];
    };
    let passed = std::time::Instant::now();
    // (`LARP_HEAP_PASS_HELPER`: the open host list moves below; a heap pass
    // handed over for it has ended first. Off, one load.)
    if let Some(open) = list.host.as_ref() {
        crate::heappasshelp::wait_list(std::ptr::from_ref(open) as usize);
    }
    let pass_ns = passed.elapsed().as_nanos() as u64;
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
    [here_ns, wait_ns, pass_ns]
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
            follow_priority();
            if segment.claim() {
                segment.record();
            }
        }
    }
}

/// Study word `dp<n>` (0 to 2, or 15: time critical): the calling thread of
/// the pool runs at that priority while a probe has the word, else at the one
/// it began with (`LARP_DEFER_PRIORITY`). Looked at once a probe.
fn follow_priority() {
    use std::cell::Cell;
    use windows::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY};
    let epoch = crate::perfprobe::epoch();
    if epoch == 0 {
        return;
    }
    thread_local! {
        /// The probe last looked at, the priority at the first look.
        static SEEN: Cell<(u32, i32)> = const { Cell::new((0, 0)) };
    }
    let (at, first) = SEEN.get();
    if at == epoch {
        return;
    }
    // SAFETY: the calling thread's own handle.
    unsafe {
        let thread = GetCurrentThread();
        let first = if at == 0 { GetThreadPriority(thread) } else { first };
        SEEN.set((epoch, first));
        let n = crate::perfprobe::word_num("dp").and_then(|n| i32::try_from(n).ok()).filter(|n| (0..=2).contains(n) || *n == 15);
        let _ = SetThreadPriority(thread, THREAD_PRIORITY(n.unwrap_or(first)));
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
                // `LARP_DEFER_PRIORITY=<n>` (-2 to 2, or 15: time critical; unset: ABOVE_NORMAL as above).
                crate::host::thread_priority_from("LARP_DEFER_PRIORITY", "deferred recording");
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
/// Of [`LISTS`], async compute lists ([`keeps_compute`]).
const COMPUTE_LISTS: usize = 12;
/// Queries kept ([`query`]), draws not kept because a query was open on
/// the host list, kept queries still open at a drain (the old answer).
const QUERIES: usize = 13;
const QUERY_OPEN: usize = 14;
const QUERY_LOST: usize = 15;
/// Closes that waited for no piece ([`closes_late`]), and the time their
/// submissions then took to have them all.
const LEFT: usize = 16;
const SETTLE_NS: usize = 17;
/// Of the closes that could have left their pieces, those that did not
/// ([`late_most`]), and the pieces out at all of them together.
const HELPED: usize = 18;
const OUT_AT: usize = 19;
static COUNTS: [AtomicU64; 20] = [const { AtomicU64::new(0) }; 20];
/// Of [`SETTLE_NS`]: recording pieces the pool had not begun, waiting for those
/// begun, waiting for the heap pass ([`finish`]).
static SETTLE_PARTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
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
    let [lists, pieces, here, drains, wait, drain, record, one, few, more, most, calls, compute_lists, queries, query_open, query_lost, left, settling, helped, out_at] =
        std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed) as f64);
    let settled: [f64; 3] = std::array::from_fn(|i| SETTLE_PARTS[i].swap(0, Relaxed) as f64 / secs / 1e6);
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
        "deferred recording, per second: {:.0} lists kept ({:.0} async compute), {:.0} pieces ({:.0} recorded by the list's thread), {:.0} \
         drains ({:?} not at a close: file, line, count), {:.0} other calls kept, list threads waiting {:.1} ms and draining {:.1} ms, \
         pieces recorded in {:.1} ms; drains of 1, 2-3, 4-7, 8+ pieces {:.0} {:.0} {:.1} {:.1}; the longest single wait \
         of a drain for its pieces {:.2} ms, the longest drain {:.2} ms; {:.0} queries kept, {:.0} draws not kept with a query open, \
         {:.1} kept queries open at a drain; {:.0} closes left their pieces to the submission, which took {:.1} ms to have them, \
         {:.0} did not (more than LARP_DEFER_LATE_MOST were out), {:.1} pieces out at each of the two on average; \
         while pieces were out the title freed {} resources and {} pipelines; of the submissions' time {:.1} ms went to pieces \
         the pool had not begun, {:.1} ms to waiting for those begun, {:.1} ms to waiting for the heap pass",
        lists / secs,
        compute_lists / secs,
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
        longest_drain,
        queries / secs,
        query_open / secs,
        query_lost / secs,
        left / secs,
        settling / secs / 1e6,
        helped / secs,
        out_at / (left + helped).max(1.0),
        FREED[0].swap(0, Relaxed),
        FREED[1].swap(0, Relaxed),
        settled[0],
        settled[1],
        settled[2]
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
    crate::draw::constants_report(secs);
    tracing::info!(
        "deferred recording: {:.1} lists a second closed with 256 draws or more; the largest: {}",
        long as f64 / secs,
        top.join(" | ")
    );
    sort_report();
}

#[cfg(test)]
mod ahead_tests {
    /// Before and after of reading tables of a dozen records that another core has just written, as
    /// a bind reads them ([`crate::descriptor::raw_record`], the count of writes first), in an order
    /// the processor cannot foresee, with some work between two (`--ignored --nocapture`). Read
    /// apart, a table's records are asked for by the processor itself all at once; read one after
    /// the other, each waits for the one before, as it does where the work on an entry is longer
    /// than what the processor looks ahead over. A bind lies between the two. The walk without a
    /// read is taken off: a look at the clock costs as much as what is measured.
    #[test]
    #[ignore = "a timing, not a check"]
    fn timing_of_records_asked_for_ahead() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        const TABLES: usize = 7_000;
        const RECORDS: usize = 12;
        const BYTES: usize = 512;
        // (As many tables as a piece binds: what the writer leaves is still in its own cache.)
        const PIECE: usize = 100;
        let room = vec![0u64; (TABLES * BYTES + 64) / 8];
        let first = (room.as_ptr() as u64).next_multiple_of(64);
        // (Each table once, in jumps of a number that shares no factor with 7,000.)
        let table = |n: usize| first + ((n * 2_741 % TABLES) * BYTES) as u64;
        // Nanoseconds a table: `reads` none, apart or one after the other.
        let walk = |reads: Option<bool>, ahead: usize| {
            // Whose turn it is: the writer's at 2 n for piece n, the reader's at 2 n + 1.
            let turn = AtomicUsize::new(0);
            let wait = |at: usize| {
                while turn.load(Ordering::Acquire) != at {
                    std::hint::spin_loop();
                }
            };
            std::thread::scope(|s| {
                s.spawn(|| {
                    for piece in 0..TABLES / PIECE {
                        wait(2 * piece);
                        for n in piece * PIECE..(piece + 1) * PIECE {
                            for k in 0..RECORDS as u64 {
                                let at = table(n) + k * 32;
                                let _writing = crate::descriptor::writing(at);
                                // SAFETY: inside `room`; the reader waits for its turn.
                                unsafe { std::ptr::write_volatile(at as *mut [u32; 8], [k as u32; 8]) };
                            }
                        }
                        turn.store(2 * piece + 1, Ordering::Release);
                    }
                });
                let none = std::hint::black_box(0u64);
                let mut spent = 0;
                for piece in 0..TABLES / PIECE {
                    wait(2 * piece + 1);
                    let from = std::time::Instant::now();
                    let end = (piece + 1) * PIECE;
                    for n in piece * PIECE..end {
                        if ahead != 0 && n + ahead < end {
                            crate::draw::prefetch_records(table(n + ahead), Some(RECORDS));
                        }
                        for k in 0..2_000u64 {
                            std::hint::black_box(k);
                        }
                        let mut last = 0u64;
                        for k in 0..RECORDS as u64 {
                            let Some(in_turn) = reads else { break };
                            let after = if in_turn { last & none } else { 0 };
                            let read = crate::descriptor::raw_record(table(n) + k * 32 + after).quads();
                            last = read[3];
                            std::hint::black_box(read);
                        }
                    }
                    spent += from.elapsed().as_nanos() as u64;
                    turn.store(2 * piece + 2, Ordering::Release);
                }
                spent as f64 / TABLES as f64
            })
        };
        const AHEAD: [usize; 4] = [0, 1, 2, 4];
        const ROUNDS: usize = 21;
        let middle = |mut all: Vec<f64>| {
            all.sort_by(f64::total_cmp);
            (all[ROUNDS / 2], all[ROUNDS / 4], all[ROUNDS * 3 / 4])
        };
        for in_turn in [false, true] {
            let mut took = [const { Vec::new() }; 4];
            // (Each round begins with another distance.)
            for round in 0..ROUNDS {
                for i in 0..4 {
                    let i = (i + round) % 4;
                    took[i].push(walk(Some(in_turn), AHEAD[i]) - walk(None, 0));
                }
            }
            for (ahead, took) in AHEAD.into_iter().zip(took) {
                let (half, low, high) = middle(took);
                let how = if in_turn { "one after the other" } else { "apart" };
                println!("read {how}, asked for {ahead} tables ahead: {half:6.1} ns a table ({low:.1} to {high:.1})");
            }
        }
        drop(room);
    }
}

#[cfg(test)]
mod sort_tests {
    use super::*;
    use std::collections::BTreeMap;

    /// The title's state as `crate::draw::State` and `Prime` keep it, in
    /// plain values: what a draw runs with.
    #[derive(Clone, PartialEq, Debug, Default)]
    struct Model {
        pipeline: usize,
        mask: Option<u64>,
        topology: Option<u32>,
        viewports: Vec<String>,
        scissors: Vec<String>,
        blend: Option<String>,
        stencil: Option<u32>,
        bounds: Option<(u32, u32)>,
        heaps: [usize; 2],
        index: String,
        /// Root arguments (compute, slot): a table, constants, a view.
        roots: BTreeMap<(bool, u32), String>,
        constants: BTreeMap<(bool, u32), Vec<u32>>,
        /// What describes the table at (compute, slot): its handle, and a
        /// fill's layout (1 and up) or 0 for "asked by the handle".
        tables: BTreeMap<(bool, u32), (u64, u64)>,
        vertex: BTreeMap<u32, String>,
        targets: String,
    }

    impl Model {
        fn apply(&mut self, op: Op, side: &Side) {
            let slice = |at: u32, n: u32| at as usize..(at + n) as usize;
            match op {
                Op::Topology(t) => self.topology = Some(t),
                Op::Viewports(at, n) => self.viewports = side.viewports[slice(at, n)].iter().map(|v| format!("{v:?}")).collect(),
                Op::Scissors(at, n) => self.scissors = side.rects[slice(at, n)].iter().map(|v| format!("{v:?}")).collect(),
                Op::Blend(f) => self.blend = Some(format!("{f:?}")),
                Op::Stencil(r) => self.stencil = Some(r),
                Op::DepthBounds(a, b) => self.bounds = Some((a.to_bits(), b.to_bits())),
                Op::QuadMask(m) => self.mask = Some(m),
                Op::Heaps(h) => self.heaps = h,
                Op::Pipeline(p) => (self.pipeline, self.mask) = (p, None),
                Op::Table { compute, slot, handle, noted } => {
                    let at = self.tables.entry((compute, slot)).or_insert((0, u64::MAX));
                    if let Some(layout) = noted {
                        *at = (handle, layout);
                    } else if at.0 != handle || at.1 == u64::MAX {
                        *at = (handle, 0);
                    }
                    self.constants.remove(&(compute, slot));
                    self.roots.insert((compute, slot), format!("table {handle}"));
                }
                Op::Constants { compute, slot, offset, at, count } => {
                    let c = self.constants.entry((compute, slot)).or_default();
                    let end = (offset + count) as usize;
                    if c.len() < end {
                        c.resize(end, 0);
                    }
                    c[offset as usize..end].copy_from_slice(&side.words[slice(at, count)]);
                    self.roots.insert((compute, slot), "constants".to_owned());
                }
                Op::View { compute, slot, address, size } => {
                    self.constants.remove(&(compute, slot));
                    self.roots.insert((compute, slot), format!("view {address} {size}"));
                }
                Op::Index(v) => self.index = format!("{v:?}"),
                Op::Vertex { start, at, count } => {
                    for (i, v) in side.vertex[slice(at, count)].iter().enumerate() {
                        if start as usize + i < 32 {
                            self.vertex.insert(start + i as u32, format!("{v:?}"));
                        }
                    }
                }
                Op::VertexClear { start, count } => {
                    for s in start..(start + count).min(32) {
                        self.vertex.insert(s, format!("{:?}", VertexView::default()));
                    }
                }
                Op::Targets { at, count, depth, .. } => self.targets = format!("{:?} {depth}", &side.handles[slice(at, count)]),
                _ => {}
            }
        }
    }

    /// A name for a call that is not a state call (draws by their numbers).
    fn name(op: Op) -> Option<String> {
        Some(match op {
            Op::Draw(a, ..) => format!("draw {a}"),
            Op::DrawIndexed(a, ..) => format!("indexed {a}"),
            Op::Mesh(a) => format!("mesh {a}"),
            Op::Indirect { kind, address, .. } => format!("indirect {kind} {address}"),
            Op::Dispatch(a, ..) => format!("dispatch {a}"),
            Op::Barriers(a) => format!("barriers {a}"),
            Op::SyncWait => "sync".to_owned(),
            Op::Call(a) => format!("call {a}"),
            Op::Targets { at, .. } => format!("targets {at}"),
            _ => return None,
        })
    }

    /// The test pipelines: 1 to 4 write depth alone with one compare, 5 with
    /// another, the others do not qualify; nor does any with a quad mask
    /// that is not all ones.
    fn info(pipeline: usize, mask: Option<u64>) -> Option<(u64, u8)> {
        if mask.is_some_and(|m| m != u64::MAX) {
            return None;
        }
        match pipeline {
            1..=4 => Some((100 + pipeline as u64, 2)),
            5 => Some((105, 5)),
            _ => None,
        }
    }

    fn qualifies(op: Op, m: &Model) -> bool {
        let draw = match op {
            Op::Draw(..) | Op::DrawIndexed(..) | Op::Mesh(..) => true,
            Op::Indirect { kind, .. } => kind != 2,
            _ => false,
        };
        draw && info(m.pipeline, m.mask).is_some()
    }

    /// What recording `ops` does, as far as order may matter: each
    /// qualifying draw with the state it ran with (by name), every other
    /// named call in order with its state and the qualifying draws before
    /// it, the state at the end, and the host pipelines set for qualifying
    /// draws.
    #[derive(PartialEq, Debug)]
    struct Trace {
        draws: BTreeMap<String, Model>,
        others: Vec<(String, Model, Vec<String>)>,
        end: Model,
    }

    fn trace(ops: &[Op], side: &Side, start: &Model) -> (Trace, Vec<String>, u64) {
        let mut m = start.clone();
        let mut t = Trace { draws: BTreeMap::new(), others: Vec::new(), end: Model::default() };
        let mut order = Vec::new();
        let (mut sets, mut host) = (0, None);
        for &op in ops {
            m.apply(op, side);
            let Some(name) = name(op) else { continue };
            if qualifies(op, &m) {
                assert!(t.draws.insert(name.clone(), m.clone()).is_none(), "{name} twice");
                order.push(name);
                let h = info(m.pipeline, m.mask).map(|i| i.0);
                sets += u64::from(host != h);
                host = h;
            } else {
                let mut before: Vec<String> = t.draws.keys().cloned().collect();
                before.sort();
                t.others.push((name, m.clone(), before));
                host = None;
            }
        }
        t.end = m;
        (t, order, sets)
    }

    fn start_of(pipeline: usize) -> Model {
        Model { pipeline, ..Model::default() }
    }

    fn plan(ops: &[Op], side: &Side, pipeline: usize, reorder: bool) -> (Option<Vec<Op>>, SortCounts) {
        sort_plan(ops, side, (pipeline, None), reorder, &mut info)
    }

    /// `ops` reordered: checked to do what `ops` does, and its draw order.
    fn checked(ops: &[Op], side: &Side, pipeline: usize) -> (Vec<String>, SortCounts) {
        let (new, counts) = plan(ops, side, pipeline, true);
        let (was, order, sets) = trace(ops, side, &start_of(pipeline));
        let Some(new) = new else {
            assert_eq!(counts.moved, 0);
            return (order, counts);
        };
        let (is, new_order, new_sets) = trace(&new, side, &start_of(pipeline));
        assert_eq!(was, is);
        assert!(counts.moved > 0);
        // (a run's new last draw may differ from the next run's first where the old one did not)
        assert!(new_sets <= sets, "{new_sets} sets against {sets}");
        (new_order, counts)
    }

    fn table(slot: u32, handle: u64) -> Op {
        Op::Table { compute: false, slot, handle, noted: Some(handle) }
    }

    fn names(n: &[u32]) -> Vec<String> {
        n.iter().map(|a| format!("draw {a}")).collect()
    }

    /// Pipelines 1 and 2 in turn, `between` in the middle.
    fn in_turn(between: &[Op]) -> Vec<Op> {
        let mut ops = vec![
            Op::Pipeline(1),
            table(0, 10),
            Op::Draw(1, 1, 0, 0),
            Op::Pipeline(2),
            table(0, 20),
            Op::Draw(2, 1, 0, 0),
        ];
        ops.extend_from_slice(between);
        ops.extend_from_slice(&[
            Op::Pipeline(1),
            table(0, 30),
            Op::Draw(3, 1, 0, 0),
            Op::Pipeline(2),
            table(0, 40),
            Op::Draw(4, 1, 0, 0),
        ]);
        ops
    }

    #[test]
    fn the_switch_is_off_unless_it_says_count_or_one() {
        assert_eq!(sort_mode_of(None), SortMode::Off);
        assert_eq!(sort_mode_of(Some("")), SortMode::Off);
        assert_eq!(sort_mode_of(Some("0")), SortMode::Off);
        assert_eq!(sort_mode_of(Some("true")), SortMode::Off);
        assert_eq!(sort_mode_of(Some("count")), SortMode::Count);
        assert_eq!(sort_mode_of(Some("1")), SortMode::Reorder);
    }

    #[test]
    fn with_the_switch_unset_a_piece_s_calls_are_the_title_s_untouched() {
        if std::env::var("LARP_DEPTH_SORT").is_ok() {
            return;
        }
        let ops = in_turn(&[]);
        let (at, was): (*const Op, Vec<String>) = (ops.as_ptr(), ops.iter().filter_map(|&op| name(op)).collect());
        let out = sort_piece(ops, &Side::default(), &Prime::default());
        // The same calls in the same memory, nothing counted.
        assert_eq!(out.as_ptr(), at);
        assert_eq!(out.iter().filter_map(|&op| name(op)).collect::<Vec<_>>(), was);
        assert_eq!(out.len(), 12);
        assert!(SORT.iter().all(|n| n.load(Relaxed) == 0));
    }

    #[test]
    fn depth_only_draws_are_recorded_pipeline_by_pipeline_each_with_its_state() {
        let side = Side::default();
        let ops = in_turn(&[]);
        let (order, counts) = checked(&ops, &side, 0);
        assert_eq!(order, names(&[1, 3, 2, 4]));
        assert_eq!(counts, SortCounts { runs: 1, draws: 4, title_sets: 4, sorted_sets: 2, cuts: 0, moved: 1 });
    }

    #[test]
    fn count_mode_counts_the_same_and_moves_nothing() {
        let side = Side::default();
        let ops = in_turn(&[]);
        let (new, counts) = plan(&ops, &side, 0, false);
        assert!(new.is_none());
        assert_eq!(counts, SortCounts { runs: 1, draws: 4, title_sets: 4, sorted_sets: 2, cuts: 0, moved: 0 });
    }

    #[test]
    fn a_run_already_in_pipeline_order_is_left_as_it_is() {
        let side = Side::default();
        let ops = [Op::Pipeline(1), Op::Draw(1, 1, 0, 0), Op::Draw(2, 1, 0, 0), Op::Pipeline(2), Op::Draw(3, 1, 0, 0)];
        let (new, counts) = plan(&ops, &side, 0, true);
        assert!(new.is_none());
        assert_eq!((counts.title_sets, counts.sorted_sets, counts.moved), (2, 2, 0));
    }

    #[test]
    fn nothing_is_moved_across_a_call_that_is_not_a_depth_only_draw() {
        let mut side = Side::default();
        side.viewports.push(D3D12_VIEWPORT { Width: 1.0, ..Default::default() });
        side.viewports.push(D3D12_VIEWPORT { Width: 2.0, ..Default::default() });
        side.rects.push(RECT { right: 1, ..Default::default() });
        side.rects.push(RECT { right: 2, ..Default::default() });
        let indirect = |kind| Op::Indirect { signature: 0, kind, stride: 16, max: 1, address: 64, counter: None };
        let cases: Vec<(&str, Vec<Op>)> = vec![
            ("barriers", vec![Op::Barriers(0)]),
            ("a pipeline sync", vec![Op::SyncWait]),
            ("a copy, clear or value write", vec![Op::Call(0)]),
            ("a compute dispatch", vec![Op::Dispatch(1, 1, 1, false)]),
            ("an indirect dispatch", vec![indirect(2)]),
            ("new targets", vec![Op::Targets { at: 0, count: 0, depth: 1, views: 0, views_count: 0, depth_view: None }]),
            ("another viewport", vec![Op::Viewports(1, 1)]),
            ("another scissor", vec![Op::Scissors(1, 1)]),
            ("a draw that writes colour", vec![Op::Pipeline(6), Op::Draw(9, 1, 0, 0)]),
            ("a draw with a quad mask that leaves pixels out", vec![Op::QuadMask(1), Op::Draw(9, 1, 0, 0)]),
        ];
        for (what, between) in cases {
            let mut ops = vec![Op::Viewports(0, 1), Op::Scissors(0, 1)];
            ops.extend(in_turn(&between));
            let (order, counts) = checked(&ops, &side, 0);
            assert_eq!(order.iter().filter(|n| n.as_str() != "draw 9").cloned().collect::<Vec<_>>(), names(&[1, 2, 3, 4]), "{what}");
            assert_eq!(counts.moved, 0, "{what}");
        }
        // The same viewport and scissor set again, a mesh dispatch and an indirect draw do not end a run.
        for between in [vec![Op::Viewports(0, 1), Op::Scissors(0, 1)], vec![Op::Mesh(7)], vec![indirect(1)]] {
            let mut ops = vec![Op::Viewports(0, 1), Op::Scissors(0, 1)];
            ops.extend(in_turn(&between));
            let (_, counts) = checked(&ops, &side, 0);
            assert_eq!((counts.runs, counts.moved), (1, 1));
        }
    }

    #[test]
    fn draws_with_another_depth_compare_are_a_run_of_their_own() {
        let side = Side::default();
        let ops = in_turn(&[Op::Pipeline(5), Op::Draw(9, 1, 0, 0), Op::Draw(8, 1, 0, 0)]);
        let (order, counts) = checked(&ops, &side, 0);
        assert_eq!(order, names(&[1, 2, 9, 8, 3, 4]));
        assert_eq!(counts.moved, 0);
    }

    #[test]
    fn state_from_before_the_piece_is_never_needed_again() {
        // Draw 1 runs with the table the title bound before the piece; no call of the piece
        // can bind it again, so the run begins after the draw that replaced it.
        let side = Side::default();
        let ops = [
            Op::Draw(1, 1, 0, 0),
            Op::Pipeline(2),
            table(0, 20),
            Op::Draw(2, 1, 0, 0),
            Op::Pipeline(1),
            table(0, 30),
            Op::Draw(3, 1, 0, 0),
            Op::Pipeline(2),
            table(0, 40),
            Op::Draw(4, 1, 0, 0),
            Op::Pipeline(1),
            Op::Draw(5, 1, 0, 0),
        ];
        let (order, counts) = checked(&ops, &side, 1);
        assert_eq!(order, names(&[1, 2, 4, 3, 5]));
        assert_eq!((counts.runs, counts.moved), (1, 1));
    }

    #[test]
    fn a_table_bound_with_no_fill_noted_stays_where_the_title_bound_it() {
        let side = Side::default();
        let unnoted = Op::Table { compute: false, slot: 0, handle: 10, noted: None };
        let ops = in_turn(&[unnoted]);
        let (order, counts) = checked(&ops, &side, 0);
        assert_eq!(order, names(&[1, 2, 3, 4]));
        assert_eq!(counts.moved, 0);
    }

    #[test]
    fn a_quad_mask_follows_its_pipeline_set() {
        let side = Side::default();
        let ops = [
            Op::Pipeline(1),
            Op::QuadMask(u64::MAX),
            Op::Draw(1, 1, 0, 0),
            Op::Pipeline(2),
            Op::Draw(2, 1, 0, 0),
            Op::Pipeline(1),
            Op::Draw(3, 1, 0, 0),
            Op::QuadMask(u64::MAX),
            Op::Draw(4, 1, 0, 0),
            Op::Pipeline(2),
            Op::QuadMask(u64::MAX),
            Op::Draw(5, 1, 0, 0),
        ];
        let (order, counts) = checked(&ops, &side, 0);
        assert_eq!(order, names(&[1, 3, 4, 2, 5]));
        assert_eq!(counts.moved, 1);
    }

    /// Made-up streams of every kept call: what the reordered stream does is what the title's does.
    #[test]
    fn made_up_streams_do_the_same_in_the_new_order() {
        let mut side = Side::default();
        for i in 0..3 {
            side.viewports.push(D3D12_VIEWPORT { Width: (1 + i / 2) as f32, ..Default::default() });
            side.rects.push(RECT { right: 1 + i / 2, ..Default::default() });
        }
        side.words.extend(0..64);
        for i in 0..8u32 {
            // SAFETY: a vertex view is sixteen bytes of plain numbers.
            side.vertex.push(unsafe { std::mem::transmute::<[u64; 2], VertexView>([u64::from(i) * 256 + 256, 16]) });
        }
        side.handles.extend(0..4);
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let (mut moved, mut cuts, mut saved) = (0, 0, 0);
        for round in 0..3000 {
            // Some rounds keep to calls that never end a run, so that long runs are met too.
            let calm = round % 3 != 0;
            let mut ops = Vec::new();
            let mut id = 0;
            for _ in 0..(8 + next(120)) {
                id += 1;
                let slot = next(3) as u32;
                let compute = next(12) == 0;
                let op = match next(if calm { 70 } else { 100 }) {
                    0..=17 => Op::Pipeline(1 + next(if calm { 4 } else { 6 }) as usize),
                    18..=35 => Op::Draw(id, 1, 0, 0),
                    36..=39 => Op::DrawIndexed(id, 1, 0, 0, 0),
                    40..=41 => Op::Mesh(id),
                    42..=43 => Op::Indirect { signature: 0, kind: next(2) as u32, stride: 16, max: 1, address: u64::from(id), counter: None },
                    44..=51 => Op::Table { compute, slot, handle: 8 * (1 + next(4)), noted: Some(1 + next(3)) },
                    52..=55 => Op::View { compute, slot: 3 + slot, address: 4096 * (1 + next(4)), size: 256 },
                    56..=59 => Op::Constants { compute, slot: 6 + slot, offset: 2, at: next(32) as u32, count: 4 },
                    60..=62 => Op::Vertex { start: 2 * next(3) as u32, at: next(6) as u32, count: 2 },
                    // SAFETY: an index view is plain numbers.
                    63..=64 => Op::Index(Some(unsafe { std::mem::transmute::<[u64; 2], IndexView>([4096 * (1 + next(4)), 16]) })),
                    65 => Op::Topology(next(3) as u32),
                    66 => Op::Stencil(next(3) as u32),
                    67 => Op::QuadMask(u64::MAX),
                    68 => Op::Heaps([next(3) as usize, 7]),
                    69 => Op::Viewports(0, 1),
                    70..=71 => Op::Table { compute, slot, handle: 8 * (1 + next(4)), noted: None },
                    72 => Op::View { compute, slot, address: 4096, size: 256 },
                    73 => Op::Constants { compute, slot: 6 + slot, offset: next(3) as u32, at: next(32) as u32, count: 1 + next(5) as u32 },
                    74 => Op::Constants { compute, slot, offset: 0, at: 0, count: 2 },
                    75 => Op::Vertex { start: next(5) as u32, at: next(4) as u32, count: 1 + next(3) as u32 },
                    76 => Op::VertexClear { start: next(4) as u32, count: 1 + next(3) as u32 },
                    77 => Op::QuadMask(if next(2) == 0 { 1 } else { u64::MAX }),
                    78..=79 => Op::Viewports(next(3) as u32, 1),
                    80..=81 => Op::Scissors(next(3) as u32, 1),
                    82 => Op::Blend(Some([next(2) as f32; 4])),
                    83 => Op::DepthBounds(0.0, next(2) as f32),
                    84 => Op::Index(None),
                    85 => Op::Barriers(id),
                    86 => Op::SyncWait,
                    87 => Op::Call(id),
                    88 => Op::Dispatch(id, 1, 1, false),
                    89 => Op::Indirect { signature: 0, kind: 2, stride: 12, max: 1, address: u64::from(id), counter: None },
                    90 => Op::Targets { at: next(3) as u32, count: 1, depth: next(2), views: 0, views_count: 0, depth_view: None },
                    91 => Op::Indirect { signature: 0, kind: 10, stride: 12, max: 1, address: u64::from(id), counter: None },
                    _ => Op::Draw(id, 1, 0, 0),
                };
                ops.push(op);
            }
            let start = 1 + next(6) as usize;
            let (_, counts) = checked(&ops, &side, start);
            let (none, counted) = plan(&ops, &side, start, false);
            assert!(none.is_none());
            assert_eq!(SortCounts { moved: 0, ..counts }, counted);
            moved += counts.moved;
            cuts += counts.cuts;
            saved += counts.title_sets - counts.sorted_sets;
        }
        // (the streams do meet what they are made for)
        assert!(moved > 500 && cuts > 100 && saved > 1000, "{moved} runs moved, {cuts} ended early, {saved} sets saved");
    }
}
