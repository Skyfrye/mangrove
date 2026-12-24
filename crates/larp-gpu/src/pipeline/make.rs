//! Host pipelines are made by workers, from the start on: every pipeline
//! the list of an earlier run names ([`listed`], `super::created`) and
//! every one the title creates is queued at once. The title's menus run
//! meanwhile, the workers below its threads; when the title builds its
//! render phases on its loading screen, after the start is pressed, it
//! waits there until the queue is empty, the workers at normal priority
//! ([`wait_until_all_made`]), so its world starts with every pipeline made
//! and nothing of ours is shown (a long wait, after a change of the
//! translation, shows black there: the loading screen's pictures are made
//! by the thread that waits). (Held at its menu until then, with a count
//! across the top, the title could not be played for the 9 s of a warm
//! start and the 3.5 minutes of the first start after a change of the
//! translation.) Translating a shader and
//! the host driver's compile take from milliseconds to seconds each, and
//! the title draws with any of its 84,000 pipelines with no word before:
//! made at the first draw, each held the title's thread for its making
//! (one run: 1,050 first uses in 19 minutes of driving, 809 made by
//! title threads).
//!
//! A draw or dispatch whose pipeline is still not made (a first run has no
//! list, and the title creates its second batch 23 s before its world)
//! asks for it ahead of the queue and waits ([`ready`]).
//!
//! A graphics pipeline made before any draw asked for it is released as
//! soon as it is made ([`Pending::make`]): what its making leaves is its
//! cached blob on disk (`super::blobs`), compiled if the host had none or
//! refused the one it had, and the first draw with it makes it again from
//! that blob, in milliseconds, on the thread that asks ([`claim`]). Kept
//! alive, each of the 95,000 held its own cache of the driver's code and
//! its SPIR-V in the host's memory for the whole run (11.7 GB resident in
//! one run, the size of the blobs on disk), for the few thousand a
//! session draws with.
//!
//! A compute pipeline is kept from its making on, as the title holds its
//! own: it creates each of its few thousand before its world. They are the
//! slowest to make again from a blob, a thread that dispatches with one not
//! made makes it itself, and a dispatch dropped meanwhile loses what later
//! passes and frames read ([`Pending::lasting`]).
//!
//! Made at the first draw, the pipelines a new area draws with are made
//! there by the hundred, each from its blob while every draw waits: the
//! game froze for 1 to 4 s as it entered places (one run: 860 made in the
//! world's first frame, 10.4 s, and ten frames over 500 ms in the two
//! minutes of walking after it). So the pipelines draws of earlier runs
//! asked for (`super::drawn`) are kept with nothing asking for them
//! ([`admit`], `LARP_KEEP_DRAWN`): made before the others, the
//! most drawn first, from their blobs, up to hard caps on their number
//! (`LARP_KEEP_DRAWN_MAX`) and their blobs' bytes (`LARP_KEEP_DRAWN_MB`),
//! and while the PC has more memory available than a floor
//! (`LARP_KEEP_DRAWN_FREE_MB`). Every other one goes larp's way above:
//! keeping all of them (75,999 in one run) held the menu for 148 s and
//! broke the sun's ray-traced shadow in the world. After our VIctory
//! engine's `warm --used`, which made at its start the pipelines earlier
//! runs had used.
//!
//! A host pipeline kept is kept for the run, unless `LARP_PIPELINE_HEAP_CAP`
//! is set ([`heapcap`], off by default): then, once the world is up, the
//! least recently used are released while the blobs of those alive are
//! over a share of NVIDIA's driver shader heap (testers' cards were removed
//! with the heap full), each standing as one made for its blob and released
//! until its next draw or dispatch makes it again.

use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

/// `LARP_PIPELINE_STAGE_ONCE=1`: no background pipeline is begun while one
/// of its stages is being compiled (off by default).
mod stage_once;
/// What a wait for a worker's pipeline waits for.
mod makerlook;
/// `LARP_CHUNKS=1` (off by default): the maker's side of the pipeline chunks
/// (`super::chunks`), pipelines made ahead by where the player stands.
pub(crate) mod chunked;
/// `LARP_PIPELINE_HEAP_CAP` (off by default): a cap on the host pipelines kept
/// alive, below NVIDIA's driver shader heap; the least recently used are
/// released and made again from their blobs at their next use.
mod heapcap;

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    /// The host pipeline once made (`Some(None)`: it cannot be made). As a
    /// `OnceLock`, except that the cap on live host pipelines can take it out
    /// again (`heapcap`, `LARP_PIPELINE_HEAP_CAP`; never with it off).
    made: heapcap::Slot<Option<HostPipeline>>,
    /// What identifies it across runs (shader containers and state).
    key: String,
    /// The frame a draw or dispatch first asked for it in ([`first_ask`]).
    asked: AtomicU64,
    /// It was made with nothing asking for it and released
    /// ([`Pending::make`]): the title's creation of it queues it no more
    /// ([`queue`]), the first draw or dispatch with it does.
    warmed: AtomicBool,
    /// Draws and dispatches dropped while it was being made: how many, the
    /// first and the last frame ([`note_dropped`]).
    #[cfg(feature = "diagnostics")]
    dropped: Mutex<Option<(u64, u64, u64)>>,
    /// The quad mask variant of this one's pipeline ([`Pending::quad_of`]),
    /// made with its graphics state.
    base: Option<Arc<Pending>>,
    /// Its place among the pipelines earlier runs drew with, the most
    /// drawn first (`super::drawn::rank_of`): made before the others at the
    /// menu ([`Queue`]) and kept ([`admit`]).
    rank: Option<u32>,
    /// Drawn with in this run, and counted for the drawn list
    /// ([`note_drawn`]): the last frame it was drawn in, the frames since
    /// the last save, and whether the save has counted this run.
    recorded: AtomicBool,
    last_frame: AtomicU64,
    frames: AtomicU32,
    counted_run: AtomicBool,
    /// [`SLOW`], [`LEFT_BEHIND`] and what was said of them ([`TOLD_ASK`],
    /// [`TOLD_WAIT`]).
    flags: AtomicU8,
    /// When a worker first took it ([`workers`]).
    taken: OnceLock<Instant>,
    /// Where it came from ([`FROM_LIST`] and the others), for the lines of
    /// slow draw-path makes ([`note_slow_ask`]).
    origin: AtomicU8,
    /// What its last make did (`super::blobs::outcome`), and how long its
    /// translations (with waits for those made elsewhere) and its host
    /// creation took, in ms.
    how: AtomicU8,
    ms: [AtomicU32; 2],
    /// The queue's class it was last queued in ([`class_of`]).
    class: AtomicU8,
    /// When a draw or dispatch first asked for it (`crate::host::now_ms`).
    first_ask_ms: AtomicU64,
    /// Created from its blob and released by [`prewarm`] in this run.
    prewarmed: AtomicBool,
    /// Counted in [`NEEDED`] while queued or being made.
    needed: AtomicBool,
    /// In the drawn list at any place, past [`keep_max`] too ([`drawn_any`]:
    /// looked up only with `LARP_PIPELINE_LIKELY` set).
    drawn_any: bool,
    /// The rules of `LARP_PIPELINE_LIKELY` it meets ([`judge`]; 0: none, or
    /// no rule is set): queued in [`C_LIKELY`] then.
    likely: AtomicU8,
    /// The rules of `LARP_PIPELINE_FILL_FIRST` it meets (0: none, or no rule
    /// is set): queued in [`C_FIRST`] then, unless it is likely.
    fill: AtomicU8,
    /// For a compute pipeline: whether it is in the known-dispatched set
    /// (built-in seed, local `drawn-pipelines.bin`, or all compute when
    /// `LARP_PIPELINE_COMPUTE_DISPATCHED=0`). Dispatched compute pipelines go
    /// to [`C_COMPUTE`] (needed before the world); others go to
    /// [`C_COMPUTE_BG`] (first of the background work).
    dispatched_compute: bool,
    /// With `LARP_PIPELINE_HEAP_CAP` on (`heapcap`; never touched with it
    /// off): the frame a draw or dispatch was last lent its host pipeline in
    /// (`u64::MAX`: none yet); released by the cap and not asked for since;
    /// the frame of the first ask after a release (`u64::MAX`: none), which
    /// waits as a first ask's frame does ([`ready`]); and when that ask came
    /// (`crate::host::now_ms`, 0: none outstanding).
    used: AtomicU64,
    released: AtomicBool,
    back: AtomicU64,
    back_ms: AtomicU64,
    /// With `LARP_COMPUTE_NEIGHBORS` ([`compute_neighbors`]; never set with it off): a
    /// compute pipeline's place in the list's order and in the title's order of creation
    /// (`u32::MAX`: not placed), and whether a neighbour's first dispatch asked for it ahead.
    order_at: [AtomicU32; 2],
    neighbor: AtomicBool,
    /// Kept with nothing asking past the memory floor, one of the drawn list's first
    /// `LARP_KEEP_DRAWN_TOP` ([`keep_top`]; never set with it off).
    kept_top: AtomicBool,
}

/// [`Pending::origin`]: listed by an earlier run (`super::created`); created
/// by the title in this run; a quad mask variant a draw asked for; one
/// queued with the others of its target set ([`variants_of_set`]).
const FROM_LIST: u8 = 1;
const FROM_TITLE: u8 = 2;
const FROM_DRAW: u8 = 4;
const FROM_SET: u8 = 8;

fn origin_text(origin: u8) -> String {
    let parts: Vec<&str> = [
        (FROM_LIST, "listed by an earlier run"),
        (FROM_TITLE, "created by the title"),
        (FROM_DRAW, "a quad mask variant a draw asked for"),
        (FROM_SET, "a quad mask variant queued with its target set"),
    ]
    .iter()
    .filter(|(bit, _)| origin & bit != 0)
    .map(|(_, text)| *text)
    .collect();
    if parts.is_empty() { "none known".to_owned() } else { parts.join(", ") }
}

/// [`Pending::flags`]: it took [`SLOW_FROM`] or more to make; it was being
/// made when the loading screen's wait ended without it
/// ([`wait_until_all_made`]); its first ask was said; a wait for it was
/// said.
const SLOW: u8 = 1;
const LEFT_BEHIND: u8 = 2;
const TOLD_ASK: u8 = 4;
const TOLD_WAIT: u8 = 8;
/// A make of it ended ([`MakeEnds`]), and a left-behind one was counted
/// off [`LEFT`] (once, by whichever of the make's end and the marking
/// came second).
const MAKE_ENDED: u8 = 16;
const LEFT_COUNTED: u8 = 32;
/// Left out of the queue: its blob is known to be on disk (`super::names`).
const KNOWN: u8 = 64;
/// Its first ask's draws were skipped, not made within the frame's short
/// wait ([`skips`]).
const SKIPPED: u8 = 128;

/// A pipeline that takes this long or more to make is said in a line, with
/// its shaders and where the time went ([`workers`]).
const SLOW_FROM: Duration = Duration::from_secs(5);

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let key = key_of(shaders.iter().map(|s| (s.stage, s.hash.as_str())), graphics.as_deref());
        let is_compute = matches!(shaders.as_slice(), [only] if only.stage == "compute");
        let dispatched_compute = is_compute && is_dispatched_compute(&key);
        Pending {
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            made: heapcap::Slot::new(),
            rank: drawn_rank(&key),
            drawn_any: drawn_any(&key),
            likely: AtomicU8::new(0),
            fill: AtomicU8::new(0),
            dispatched_compute,
            key,
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            base: None,
            recorded: AtomicBool::new(false),
            last_frame: AtomicU64::new(u64::MAX),
            frames: AtomicU32::new(0),
            counted_run: AtomicBool::new(false),
            flags: AtomicU8::new(0),
            taken: OnceLock::new(),
            origin: AtomicU8::new(0),
            how: AtomicU8::new(super::blobs::HOW_NONE),
            ms: [const { AtomicU32::new(0) }; 2],
            class: AtomicU8::new(C_NONE),
            first_ask_ms: AtomicU64::new(0),
            prewarmed: AtomicBool::new(false),
            needed: AtomicBool::new(false),
            used: AtomicU64::new(u64::MAX),
            released: AtomicBool::new(false),
            back: AtomicU64::new(u64::MAX),
            back_ms: AtomicU64::new(0),
            order_at: [const { AtomicU32::new(u32::MAX) }; 2],
            neighbor: AtomicBool::new(false),
            kept_top: AtomicBool::new(false),
        }
    }

    /// What the quad mask variant of `base`'s host pipeline is made from
    /// (`super::quad_pipeline`): the same shaders and graphics state, and a key
    /// of its own.
    pub(crate) fn quad_of(base: &Arc<Pending>) -> Pending {
        let key = quad_key(&base.key);
        Pending {
            shaders: base.shaders.clone(),
            graphics: None,
            queue_state: AtomicU8::new(NOT_QUEUED),
            made: heapcap::Slot::new(),
            rank: drawn_rank(&key),
            drawn_any: drawn_any(&key),
            likely: AtomicU8::new(0),
            fill: AtomicU8::new(0),
            dispatched_compute: false,
            key,
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            base: Some(base.clone()),
            recorded: AtomicBool::new(false),
            last_frame: AtomicU64::new(u64::MAX),
            frames: AtomicU32::new(0),
            counted_run: AtomicBool::new(false),
            flags: AtomicU8::new(0),
            taken: OnceLock::new(),
            origin: AtomicU8::new(0),
            how: AtomicU8::new(super::blobs::HOW_NONE),
            ms: [const { AtomicU32::new(0) }; 2],
            class: AtomicU8::new(C_NONE),
            first_ask_ms: AtomicU64::new(0),
            prewarmed: AtomicBool::new(false),
            needed: AtomicBool::new(false),
            used: AtomicU64::new(u64::MAX),
            released: AtomicBool::new(false),
            back: AtomicU64::new(u64::MAX),
            back_ms: AtomicU64::new(0),
            order_at: [const { AtomicU32::new(u32::MAX) }; 2],
            neighbor: AtomicBool::new(false),
            kept_top: AtomicBool::new(false),
        }
    }

    /// What identifies it across runs ([`key_of`]).
    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    /// The shaders its host pipeline is made from (`super::vertex`: its vertex-form variant's too).
    pub(crate) fn shaders(&self) -> &[Arc<Shader>] {
        &self.shaders
    }

    /// Makes the translations its shaders lack that no other maker is
    /// making, and says whether one of them is being made elsewhere: a
    /// worker would then only wait for it (the translation is made once per
    /// shader, and the makers of every pipeline that uses it wait), so it
    /// makes other queued pipelines first ([`put_back`]). With a FIFO queue
    /// of pipelines that share their large compute and pixel programs, most
    /// workers stood waiting for one another's translations on a 24-thread
    /// laptop CPU.
    fn translations_elsewhere(&self) -> bool {
        let mut elsewhere = false;
        for s in &self.shaders {
            if s.busy_elsewhere(false) {
                elsewhere = true;
                continue;
            }
            let _ = s.translated();
            if self.base.is_some() && s.stage == "pixel" {
                if s.busy_elsewhere(true) {
                    elsewhere = true;
                } else {
                    let _ = s.quad_translated();
                }
            }
        }
        elsewhere
    }

    /// Makes the host pipeline, and keeps it if it is a compute pipeline,
    /// if a draw has asked for it or if it cannot be made (which is kept
    /// as the answer); a graphics pipeline nothing has asked for is
    /// released, its blob on disk, and stands as not queued again. That
    /// choice is made under the queue's lock, where a first ask queues it
    /// ([`start`]): an ask before the choice is seen by it, and one after
    /// finds the pipeline not queued.
    fn make(&self) {
        if self.made.get().is_some() {
            return;
        }
        let _ends = MakeEnds(self);
        // Its stages held from here to its end (`LARP_PIPELINE_STAGE_ONCE`).
        let _stages = stage_once::Creation::begin(self);
        // Its translations first, timed for the lines of slow draw-path
        // makes (`HostPipeline::new` finds them made).
        let translating = Instant::now();
        for s in &self.shaders {
            let _ = s.translated();
            if self.base.is_some() && s.stage == "pixel" {
                let _ = s.quad_translated();
            }
        }
        self.ms[0].store(ms_of(translating.elapsed()), Ordering::Relaxed);
        let creating = Instant::now();
        let host = || self.host_new();
        // A graphics pipeline nothing has asked for is made only for its
        // blob (released below), so not at all when its blob is there
        // already (`super::blobs::unless_on_disk`): at a start after the
        // first, the listed ones were all read and created from their blobs
        // and released again, 102,687 in 43 to 47 s of the menu's hold
        // (two runs: 17 GB of blobs read). A draw asking for it
        // since makes it now; one asking later finds it released.
        // One of the drawn list ([`admit`]) is made from its blob and kept
        // below.
        // A compute pipeline is made and kept: every one by default
        // ([`keep_all_computes`]), else those the title dispatched before
        // (brief E) while the others only warm their blob, as unasked graphics.
        let keep_compute = self.keeps_compute();
        let unasked = !keep_compute && self.asked.load(Ordering::Relaxed) == u64::MAX;
        let keep_quad = unasked && !self.computes() && self.base.is_some() && admit_quad();
        // (`LARP_CHUNKS`: made ahead by a thread of the chunks, kept too; never with it off.)
        let ahead = chunked::keeps_here();
        let admitted = unasked && !self.computes() && (keep_quad || ahead || self.rank.is_some_and(admit));
        if admitted && !keep_quad && !ahead && KEEP_FLOOR.load(Ordering::Relaxed) {
            self.kept_top.store(true, Ordering::Relaxed);
        }
        let warming = unasked && !admitted;
        super::blobs::set_asked(self.asked.load(Ordering::Relaxed) != u64::MAX);
        let (mut made, passed) = super::blobs::unless_on_disk(warming, host);
        self.note_outcome();
        let (blob_bytes, refused) = super::blobs::made_note();
        if admitted && made.is_none() && refused {
            // The host refused a creation made only to keep it (out of
            // room, it may be): no more are kept, and this one is left to
            // the draw that asks for it, as larp leaves it.
            if ahead { chunked::refused() } else { keep_refused() }
            let released = {
                let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                let asked = self.asked.load(Ordering::Relaxed) != u64::MAX;
                if !asked {
                    self.warmed.store(true, Ordering::Relaxed);
                    self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
                }
                !asked
            };
            if released {
                let (lock, done) = &DONE;
                let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
                done.notify_all();
                return;
            }
            super::blobs::reset_outcome();
            made = host();
            self.note_outcome();
        }
        if passed {
            let released = {
                let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                let asked = self.asked.load(Ordering::Relaxed) != u64::MAX;
                if !asked {
                    self.warmed.store(true, Ordering::Relaxed);
                    self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
                }
                !asked
            };
            if released {
                let (lock, done) = &DONE;
                let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
                done.notify_all();
                return;
            }
            super::blobs::reset_outcome();
            made = host();
            self.note_outcome();
        }
        self.ms[1].store(ms_of(creating.elapsed()), Ordering::Relaxed);
        if self.asked.load(Ordering::Relaxed) != u64::MAX && IN_WORLD.load(Ordering::Relaxed) && made.is_some() {
            let us = creating.elapsed().as_micros() as u64;
            if self.prewarmed.load(Ordering::Relaxed) {
                PREWARMED_ASKED[probe_bucket(us)].fetch_add(1, Ordering::Relaxed);
                PREWARMED_ASKED_US.fetch_add(us, Ordering::Relaxed);
            } else if matches!(self.kind_index(), 1 | 2) {
                // One [`prewarm`] would have taken, not taken (yet).
                NOT_PREWARMED_ASKED[probe_bucket(us)].fetch_add(1, Ordering::Relaxed);
                NOT_PREWARMED_ASKED_US.fetch_add(us, Ordering::Relaxed);
            }
        }
        let compute = made.is_some() && (self.keeps_compute() || (self.computes() && self.asked.load(Ordering::Relaxed) != u64::MAX));
        let keep = made.is_none() || compute || admitted || {
            let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            let asked = self.asked.load(Ordering::Relaxed) != u64::MAX;
            if !asked {
                self.warmed.store(true, Ordering::Relaxed);
                self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
            }
            asked
        };
        if keep {
            let unasked = admitted && self.asked.load(Ordering::Relaxed) == u64::MAX;
            let kept = match (compute, unasked) {
                (true, _) => &KEPT_COMPUTE,
                (false, true) if ahead => chunked::kept(if made.is_some() { blob_bytes } else { 0 }),
                (false, true) => &KEPT_DRAWN,
                (false, false) => &KEPT_FOR_DRAWS,
            };
            kept.fetch_add(u64::from(made.is_some()), Ordering::Relaxed);
            if unasked && made.is_some() && !keep_quad && !ahead {
                KEPT_BLOB_BYTES.fetch_add(blob_bytes, Ordering::Relaxed);
            }
            let _ = self.made.set(made);
            if self.flags.load(Ordering::Relaxed) & SKIPPED != 0 {
                note_ready_after_skips(self);
            }
            if heapcap::on() {
                heapcap::made_again(self);
            }
        } else {
            RELEASED.fetch_add(1, Ordering::Relaxed);
            drop(made);
        }
        {
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
        }
        #[cfg(feature = "diagnostics")]
        if let Some((count, first, last)) = self.dropped.lock().unwrap_or_else(|e| e.into_inner()).take() {
            tracing::debug!(
                count,
                first,
                last,
                shaders = %self.named(),
                "pipeline: made after draws or dispatches with it were dropped while it was being made"
            );
        }
    }

    /// Its host pipeline, made now (from its blob if there is one,
    /// `super::blobs::pipeline`): `None` if it cannot be made.
    fn host_new(&self) -> Option<HostPipeline> {
        match &self.base {
            _ if self.shaders.iter().any(|shader| left_out_on_amd(&shader.hash)) => {
                tracing::info!(pipeline = %self.key, "skipping AMD glass prepass (LARP_AMD_GLASS_PREPASS=1 forces compilation)");
                None
            }
            None => HostPipeline::new(&self.shaders, self.graphics.as_deref(), false),
            Some(base) => {
                let made = HostPipeline::new(&self.shaders, base.graphics.as_deref(), true);
                if let Some(p) = &made {
                    tracing::debug!(shaders = ?self.shaders, pixel_stage_added = p.quad_stage, "quad mask variant: made");
                    #[cfg(feature = "diagnostics")]
                    crate::draw::quad_variant_made(p.quad_stage);
                }
                made
            }
        }
    }

    /// Its making panicked (`payload`, [`guarded`]): it stands as one that cannot be made,
    /// so every wait for it ends ([`DONE`]); the claims its maker held on translations not
    /// made are given back (`Shader::release_claims`), so other makers do not stand aside
    /// for them for good ([`Pending::translations_elsewhere`]).
    fn failed(&self, payload: &(dyn std::any::Any + Send)) {
        let what = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("(not text)");
        for s in &self.shaders {
            s.release_claims();
        }
        let first = self.made.set(None).is_ok();
        FAILED.fetch_add(1, Ordering::Relaxed);
        tracing::error!(
            key = %self.key,
            kind = self.kind(),
            shaders = %self.described(),
            panic = what,
            marked_unmade = first,
            "pipeline: its making panicked; it stands as one that cannot be made"
        );
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }

    /// Whether it is a compute pipeline.
    fn computes(&self) -> bool {
        matches!(self.shaders.as_slice(), [only] if only.stage == "compute")
    }

    /// Whether it is a compute pipeline kept once made, asked for or not: every compute
    /// ([`keep_all_computes`]), or with that off those the title dispatched in an earlier run.
    /// None in the launcher's shader compile ([`prepare`]): no title dispatches there, every
    /// compute is made only for its blob, as unasked graphics.
    fn keeps_compute(&self) -> bool {
        self.computes() && !PREPARING.load(Ordering::Relaxed) && (self.dispatched_compute || keep_all_computes())
    }

    /// What kind of pipeline it is, for the slow pipelines' lines.
    fn kind(&self) -> &'static str {
        match (self.computes(), self.base.is_some(), self.shaders.iter().any(|s| s.stage == "mesh")) {
            (true, _, _) => "compute",
            (false, true, false) => "graphics, quad mask variant",
            (false, true, true) => "mesh, quad mask variant",
            (false, false, true) => "mesh",
            (false, false, false) => "graphics",
        }
    }

    /// Its kind for [`COMPILED`]: graphics, quad mask variant, mesh, compute.
    fn kind_index(&self) -> usize {
        if self.computes() {
            3
        } else if self.base.is_some() {
            1
        } else if self.shaders.iter().any(|s| s.stage == "mesh") {
            2
        } else {
            0
        }
    }

    /// Takes down what the host creation just did (`super::blobs::outcome`):
    /// kept for the lines of slow draw-path makes, the blob's name recorded
    /// for the next start (`super::names`), a compile counted by kind.
    fn note_outcome(&self) {
        use super::blobs::{HOW_DAMAGED, HOW_NO_ENTRY, HOW_REFUSED};
        let (how, name) = super::blobs::outcome();
        self.how.store(how, Ordering::Relaxed);
        if let (Some(name), Some(names)) = (name, super::names::if_ready()) {
            names.note(&self.key, &name);
        }
        if matches!(how, HOW_NO_ENTRY | HOW_DAMAGED | HOW_REFUSED) {
            COMPILED[self.kind_index()].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Its shaders as the slow pipelines' lines give them.
    fn described(&self) -> String {
        self.shaders.iter().map(|s| s.described()).collect::<Vec<_>>().join("; ")
    }

    /// The frame a draw or dispatch first asked for it in, if one has.
    fn asked_at(&self) -> Option<u64> {
        Some(self.asked.load(Ordering::Relaxed)).filter(|&f| f != u64::MAX)
    }

    /// Whether what a draw or dispatch with it would have written can be
    /// lost for good when it is dropped ([`wait_lasting`]): a dispatch's
    /// results are read by later passes and frames, and the title's
    /// decoration bake draws its characters' skin once, while it loads.
    /// The culling chain's pipelines count too (`crate::cullfirst`): one
    /// skipped leaves the mesh draws with another frame's counts; and the
    /// one-time passes' (`crate::onetime`): one skipped is not drawn again.
    /// And depth-only draws ([`depth_wait_on`]): a shadow caster skipped
    /// while its pipeline is made can stay out of a shadow map the title
    /// does not draw again every frame.
    fn lasting(&self) -> bool {
        self.lasting_besides_depth() || (self.depth_only() && depth_wait_on()) || self.lasting_shadow()
    }

    /// Lasting by name ([`shadow_wait`]): a shadow program's draws that write
    /// more than depth (those of depth alone wait already). A quad mask
    /// variant is not: its base draws meanwhile.
    fn lasting_shadow(&self) -> bool {
        self.base.is_none() && shadow_wait() && !self.depth_only() && self.shaders.iter().any(|s| s.shadow)
    }

    /// [`Self::lasting`] for a reason other than writing depth alone.
    fn lasting_besides_depth(&self) -> bool {
        self.computes()
            || self.shaders.iter().any(|s| crate::draw::BAKE_PIXEL_SHADERS.contains(&s.hash.as_str()))
            || (self.shaders.iter().any(|s| s.cull) && crate::cullfirst::on())
            || (self.shaders.iter().any(|s| s.once) && crate::onetime::on())
    }

    /// Lasting for writing depth alone ([`depth_wait_on`]), in the world: its draws take
    /// the bounded depth wait ([`wait_depth`]), not the wait for every pipeline
    /// ([`waits_for_all`]).
    fn depth_bounded(&self) -> bool {
        IN_WORLD.load(Ordering::Relaxed) && self.depth_only() && depth_wait_on() && !self.lasting_besides_depth()
    }

    /// Whether it is a graphics pipeline writing depth alone (shadow maps,
    /// depth pre-passes).
    /// Writes depth only; a quad mask variant (no state of its own) is what
    /// its base is, so a dithered shadow caster's variant waits as one.
    fn depth_only(&self) -> bool {
        match (&self.graphics, &self.base) {
            (Some(g), _) => g.depth_only(),
            (None, Some(base)) => base.depth_only(),
            (None, None) => false,
        }
    }

    /// Its shaders with the title's names for them, from their containers
    /// (diagnostics).
    #[cfg(feature = "diagnostics")]
    fn named(&self) -> String {
        let named: Vec<String> = self
            .shaders
            .iter()
            .map(|s| format!("{} {} {}", s.stage, s.hash, entry_name(&s.container).unwrap_or("?")))
            .collect();
        named.join(", ")
    }
}

/// What identifies a title pipeline across runs: its shaders, by stage and
/// container hash, and all its graphics state holds.
pub(crate) fn key_of<'a>(shaders: impl Iterator<Item = (&'a str, &'a str)>, graphics: Option<&GraphicsState>) -> String {
    let mut key = blake3::Hasher::new();
    for (stage, hash) in shaders {
        key.update(stage.as_bytes());
        key.update(hash.as_bytes());
    }
    key.update(graphics.map(|g| g.describe()).unwrap_or_default().as_bytes());
    key.finalize().to_hex()[..32].to_owned()
}

/// The title's name of a shader (`PS_<name>_<hash>_Wrapped`), as its
/// container holds it (diagnostics).
#[cfg(feature = "diagnostics")]
fn entry_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let end = container.windows(END.len()).position(|w| w == END)? + END.len();
    let start = container[..end]
        .iter()
        .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .map_or(0, |i| i + 1);
    std::str::from_utf8(&container[start..end]).ok()
}

/// A draw or dispatch with `p` was dropped while it was being made
/// (diagnostics): its first such drop is said at once, with the shaders'
/// names; how many there were, and in which frames, when it is made. (The
/// frame lines' counts of drops by reason cover one second in five.)
#[cfg(feature = "diagnostics")]
pub(crate) fn note_dropped(p: &Pending) {
    let frame = crate::frame::current();
    let mut dropped = p.dropped.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((count, _, last)) = dropped.as_mut() {
        *count += 1;
        *last = frame;
        return;
    }
    *dropped = Some((1, frame, frame));
    drop(dropped);
    tracing::debug!(
        frame,
        lasting = p.lasting(),
        shaders = %p.named(),
        "pipeline: a draw or dispatch dropped while it is being made (the first with this pipeline)"
    );
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// Pipelines compiled without a blob (none on disk, a damaged one, one the
/// host refused) since the start, by kind ([`Pending::kind_index`]).
static COMPILED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Milliseconds of `d`, for [`Pending::ms`].
fn ms_of(d: Duration) -> u32 {
    u32::try_from(d.as_millis()).unwrap_or(u32::MAX)
}

/// Graphics pipelines kept for the draws that asked for them, compute
/// pipelines (all kept), and the graphics pipelines released as soon as
/// made because nothing had asked ([`Pending::make`]).
static KEPT_FOR_DRAWS: AtomicU64 = AtomicU64::new(0);
static KEPT_COMPUTE: AtomicU64 = AtomicU64::new(0);

/// Every compute pipeline made is kept, not only those the title dispatched in an earlier run
/// (`LARP_KEEP_ALL_COMPUTE=0`: those only, the others made for their blobs and released, as
/// before). A tester's run of build 15b (RTX 4070 Ti 12 GB, 12-08): three computes made at the
/// start for their blobs and released were asked for in the world and created again from their
/// blobs on the draw path, 8.4, 2.2 and 2.6 s of a frozen picture each; 2,689 computes in all,
/// 1,183 kept. Computes are small beside graphics pipelines.
fn keep_all_computes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_KEEP_ALL_COMPUTE").map_or(true, |v| v.trim() != "0");
        tracing::info!(on, "pipelines: every compute pipeline made is kept (LARP_KEEP_ALL_COMPUTE=0: only those the title dispatched before)");
        on
    })
}
static RELEASED: AtomicU64 = AtomicU64::new(0);
/// Graphics pipelines of the drawn list kept with nothing asking for them
/// ([`admit`]), and the bytes of the blobs they were made from (what a
/// kept pipeline holds is about twice its blob: in one run 2,445 MB of
/// blobs kept added some 4.8 GB of private bytes).
static KEPT_DRAWN: AtomicU64 = AtomicU64::new(0);
static KEPT_BLOB_BYTES: AtomicU64 = AtomicU64::new(0);

/// What `LARP_KEEP_DRAWN` asks for ([`admit`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Keep {
    /// `0`: larp's way, and no drawn list recorded.
    Off,
    /// The default (`1`): the drawn list's pipelines kept.
    Drawn,
}

fn keep_mode() -> Keep {
    static MODE: OnceLock<Keep> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LARP_KEEP_DRAWN").map(|v| v.trim().to_ascii_lowercase()) {
        Ok(v) if v == "0" || v == "off" => Keep::Off,
        _ => Keep::Drawn,
    })
}

/// The most pipelines of the drawn list kept, its most drawn
/// (`LARP_KEEP_DRAWN_MAX`, 8,000 by default): those past it in the list
/// are not kept nor made first ([`drawn_rank`]). A walk of two minutes
/// drew with some 1,500.
fn keep_max() -> u32 {
    static MAX: OnceLock<u32> = OnceLock::new();
    *MAX.get_or_init(|| {
        std::env::var("LARP_KEEP_DRAWN_MAX").ok().and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(8_000)
    })
}

/// The bytes of the blobs the kept pipelines may be made from
/// ([`admit`]): `LARP_KEEP_DRAWN_MB` (MB of 10^6 bytes), 1,024 by default
/// (some 2 GB of private bytes kept, [`KEPT_BLOB_BYTES`]).
fn keep_cap() -> u64 {
    static CAP: OnceLock<u64> = OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("LARP_KEEP_DRAWN_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(1_024)
            * 1_000_000
    })
}

/// The PC's physical memory that keeping leaves available ([`admit`]):
/// `LARP_KEEP_DRAWN_FREE_MB` (MB of 10^6 bytes), 6,144 by default. At the
/// menu the world is still to load: in a run that kept nothing the PC's
/// memory in use grew by 5.2 GB from the menu's end to the walk (21.1 to
/// 26.3 GB of 31), its other programs holding some 14 GB.
fn keep_floor() -> u64 {
    static FLOOR: OnceLock<u64> = OnceLock::new();
    *FLOOR.get_or_init(|| {
        std::env::var("LARP_KEEP_DRAWN_FREE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(6_144)
            * 1_000_000
    })
}

/// `LARP_KEEP_DRAWN_TOP=<n>` (0, off, by default): once the PC's available memory is
/// under the floor ([`keep_floor`]), the drawn list's first `n` (its most drawn) are
/// still made from their blobs and kept with nothing asking, under the cap on their
/// blobs ([`keep_cap`]) and the commit floor; the others go larp's way as before. On a
/// 16 GB PC the floor ends keeping at once: a tester's build 63 start (GTX 1660 Ti,
/// 15.9 GB, 12-21) kept 52 of the 3,437 drawn ones it found (3,870 MB available), made
/// the rest for their blobs only, and its world's first seconds asked for some 1,000 of
/// them, made again from their blobs on 3 or 4 workers (throttled for memory): 617 of
/// its 2,094 first asks of the session waited 5 to 10 s, drawn with nothing meanwhile.
/// What a kept pipeline holds is about twice its blob ([`KEPT_BLOB_BYTES`]); most of
/// these are made in the world's first minutes anyway.
fn keep_top() -> u32 {
    static TOP: OnceLock<u32> = OnceLock::new();
    *TOP.get_or_init(|| {
        let top = std::env::var("LARP_KEEP_DRAWN_TOP").ok().and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0);
        if top > 0 {
            tracing::info!(
                top,
                "LARP_KEEP_DRAWN_TOP: under the memory floor the drawn list's first are still kept with nothing asking"
            );
        }
        top
    })
}

/// `LARP_KEEP_DRAWN_TOP_MB=<n>` (256 by default): with `LARP_KEEP_DRAWN_TOP`, the kept
/// pipelines' blobs ([`KEPT_BLOB_BYTES`], those kept before the floor too) past which none
/// more are kept past the floor. Lower than the cap of all ([`keep_cap`], 1 GB): what the
/// host keeps of a pipeline stands in its driver's shader heap, 512 MiB by default on
/// NVIDIA, and the same tester's session ended with 472 MB of live pipelines' blobs.
fn keep_top_cap() -> u64 {
    static CAP: OnceLock<u64> = OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("LARP_KEEP_DRAWN_TOP_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(256) << 20
    })
}

/// The memory floor stopped keeping all of the drawn list's, and the first
/// `LARP_KEEP_DRAWN_TOP` are kept still ([`admit`]; never with it off).
static KEEP_FLOOR: AtomicBool = AtomicBool::new(false);
/// First asks in the world that found one kept past the floor made ([`Pending::kept_top`]).
static KEPT_TOP_FOUND: AtomicU64 = AtomicU64::new(0);

/// The PC's commit headroom (what may still be committed, all processes: the commit limit
/// less the commit charge) that keeping leaves ([`admit`]): `LARP_KEEP_DRAWN_COMMIT_MB` (MB
/// of 10^6 bytes; upstream 0ef11a7's guard is 4 GiB), off (0) by default. The available
/// physical memory ([`keep_floor`]) is not the resource a commit failure runs out of: a run
/// died E_OUTOFMEMORY with physical memory left (and another with commit left).
fn keep_commit_floor() -> u64 {
    static FLOOR: OnceLock<u64> = OnceLock::new();
    *FLOOR.get_or_init(|| keep_commit_floor_from(std::env::var("LARP_KEEP_DRAWN_COMMIT_MB").ok().as_deref()))
}

fn keep_commit_floor_from(value: Option<&str>) -> u64 {
    value.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0).saturating_mul(1_000_000)
}

/// Whether `commit_available` bytes of commit headroom are under the floor `floor` (none
/// with a floor of 0).
fn commit_low(commit_available: u64, floor: u64) -> bool {
    floor > 0 && commit_available < floor
}

/// Whether draws are recorded for the drawn list (`super::drawn`).
fn records() -> bool {
    keep_mode() != Keep::Off && super::blobs::dir().is_some()
}

/// The place of the pipeline with `key` in the drawn list, if it is in it
/// among the most drawn kept ([`keep_max`]) and pipelines are kept.
fn drawn_rank(key: &str) -> Option<u32> {
    if records() { super::drawn::rank_of(key).filter(|&rank| rank < keep_max()) } else { None }
}

/// The rules of `LARP_PIPELINE_LIKELY` ([`likely_rules`]): what makes a
/// graphics or mesh pipeline that is not one of the drawn list's kept
/// ([`drawn_rank`]) likely to be drawn, so that it is made before the rest
/// ([`C_LIKELY`]).
///
/// - `drawn`: it is in the drawn list at any place, past [`keep_max`] too
///   (those are not kept, and stood among the title's other creations).
/// - `shaders`: each of its shaders is one of a pipeline of the drawn list
///   ([`DRAWN_SHADERS`]): the title creates its programs with every state
///   it may bind them with, and a place draws with another of them than the
///   one a recorded run drew with. Not for quad mask variants (made ahead
///   by the thousand, drawn with by the hundred).
/// - `mesh`: it has a mesh stage: what the title creates on its loading
///   screen for the world's materials (21,984 of that batch's 23,500;
///   `super::created`). Known with no list of an earlier run at all. Not
///   for quad mask variants.
/// - `lasting`: a draw with it not made waits on the title's thread however
///   the skipped draws are set ([`Pending::lasting`], the decoration bake):
///   the loading screen's needed-only wait would leave it to that thread.
/// - `few`: it has no mesh stage, and at most [`few_max`] (8) of the
///   pipelines this run has seen listed or created have its shaders
///   ([`SET_SIZES`]). The title creates most of its vertex and pixel
///   programs with a hundred states and more and draws with few of those:
///   of one cache's 56,127 such pipelines, the 50,436 whose shaders more
///   than 100 pipelines have hold 37 of the 582 ever drawn, and the 2,334
///   whose shaders at most 8 have hold 514. Known with no list of an
///   earlier run at all, but only once the title has created its
///   pipelines: judged by [`promote_likely`], not when a pipeline is first
///   seen. Not for quad mask variants.
/// - `first`: it is the first graphics or mesh pipeline this run has seen
///   listed or created with its shaders ([`SET_FIRST`]). Says nothing of what
///   is drawn: it is an order of making. The host's driver compiles a
///   pipeline's shaders at the first creation that has them and makes each
///   further state of them from that compiled code (on one card and driver,
///   over 87 sets of shaders and their 1,759 pipelines, the median first
///   took 48 ms with a vertex stage and 332 ms with a mesh stage, a further
///   one 0.5 ms and 2.3 ms), but only once that first creation has ended:
///   workers that hold states of one set at the same time each compile its
///   shaders, and the list has a set's states next to each other. With this
///   rule the firsts come before the other states. Not for quad mask
///   variants (their pixel stage is another translation), and not one of
///   `all`.
/// Parses an on-by-default boolean switch: enabled unless set to `0` or `off`
/// (case-insensitive).
fn parse_default_on(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off"))
}

/// `LARP_PIPELINE_COMPUTE_DISPATCHED` (on by default when the built-in seed has
/// a compute list; `0` or `off` disables): only compute pipelines seen
/// dispatched in earlier runs (built-in seed or local `drawn-pipelines.bin`)
/// stand in [`C_COMPUTE`] as needed before the world. The remaining ~1,398
/// never-dispatched compute pipelines stand in [`C_COMPUTE_BG`] (the first of
/// the background work once the world opens), saving ~170 s on a cold first
/// start without dropping any dispatch (an unlisted dispatch still waits and
/// compiles on demand, and [`records_compute`] records it for the next start).
fn compute_dispatched_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_default_on(std::env::var("LARP_PIPELINE_COMPUTE_DISPATCHED").ok().as_deref())
            && super::seed::has_compute_list();
        tracing::info!(
            on,
            seed_drawn = super::seed::counts().0,
            seed_compute = super::seed::counts().1,
            "LARP_PIPELINE_COMPUTE_DISPATCHED: only known-dispatched compute pipelines are needed on the loading \
             screen; others go to the front of the background work (default on when seed present; =0 to wait for all compute)"
        );
        on
    })
}

/// Whether a compute pipeline with `key` is counted as dispatched (needed on
/// the loading screen and kept resident): always true when
/// [`compute_dispatched_only`] is off, otherwise when present in the built-in
/// compute seed or recorded locally in `drawn-pipelines.bin`.
fn is_dispatched_compute(key: &str) -> bool {
    !compute_dispatched_only()
        || super::seed::is_dispatched_compute(key)
        || super::drawn::has_local_key(key)
}

const LIKELY_DRAWN: u8 = 1;
const LIKELY_SHADERS: u8 = 2;
const LIKELY_MESH: u8 = 4;
const LIKELY_LASTING: u8 = 8;
const LIKELY_FEW: u8 = 16;
const LIKELY_FIRST: u8 = 32;
/// Depth-only graphics/mesh pipelines (shadow maps, depth pre-passes): kept
/// separate from [`LIKELY_LASTING`] so `lasting` only pulls in true one-shot
/// lasting pipelines (~20: skin bake, cullfirst, onetime) rather than all ~7,979
/// depth-only pipelines. Not part of `all`.
const LIKELY_DEPTH: u8 = 64;
/// What `all` names: each of them names pipelines likely to be drawn
/// (`first` and `depth` do not).
const LIKELY_ALL: u8 = LIKELY_DRAWN | LIKELY_SHADERS | LIKELY_MESH | LIKELY_LASTING | LIKELY_FEW;

/// The rules a value of `LARP_PIPELINE_LIKELY` names (`drawn`, `shaders`,
/// `mesh`, `lasting`, `few`, `first`, `depth`, separated by commas; `all` or
/// `1`: every one but `first` and `depth`; `0`, `off` or nothing: none), and
/// the words it holds that name none.
fn parse_likely(value: &str) -> (u8, Vec<String>) {
    let mut rules = 0;
    let mut unknown = Vec::new();
    for word in value.split(',').map(|w| w.trim().to_ascii_lowercase()).filter(|w| !w.is_empty()) {
        match word.as_str() {
            "drawn" => rules |= LIKELY_DRAWN,
            "shaders" => rules |= LIKELY_SHADERS,
            "mesh" => rules |= LIKELY_MESH,
            "lasting" => rules |= LIKELY_LASTING,
            "few" => rules |= LIKELY_FEW,
            "first" => rules |= LIKELY_FIRST,
            "depth" => rules |= LIKELY_DEPTH,
            "all" | "1" => rules |= LIKELY_ALL,
            "0" | "off" => {}
            _ => unknown.push(word),
        }
    }
    (rules, unknown)
}

/// Parses a rules switch (`LARP_PIPELINE_LIKELY`, `LARP_PIPELINE_FILL_FIRST`)
/// with a `default` bitmask used only when the env var is unset; setting the
/// var to `0`, `off`, or empty explicitly disables all rules.
fn parse_rules_or_default(value: Option<&str>, default: u8) -> (u8, Vec<String>) {
    match value {
        Some(v) => parse_likely(v),
        None => (default, Vec::new()),
    }
}

/// `LARP_PIPELINE_LIKELY=<rules>` ([`parse_likely`]): the pipelines its
/// rules name ([`LIKELY_DRAWN`] and the others) are queued in a class of
/// their own, [`C_LIKELY`], made after the drawn list's and before the
/// background work, and counted as needed by the loading screen's needed-only
/// wait (`LARP_PIPELINE_WAIT_NEEDED`). Defaults to `lasting` (decoration bake,
/// culling chain, one-time passes — not all ~7,979 depth-only pipelines, which
/// are covered by the drawn seed and bounded `wait_depth`); `=0` or `=off`
/// disables it.
fn likely_rules() -> u8 {
    static RULES: OnceLock<u8> = OnceLock::new();
    *RULES.get_or_init(|| {
        let env = std::env::var("LARP_PIPELINE_LIKELY").ok();
        let (rules, unknown) = parse_rules_or_default(env.as_deref(), LIKELY_LASTING);
        if !unknown.is_empty() {
            tracing::warn!(
                ?unknown,
                "LARP_PIPELINE_LIKELY: expects drawn, shaders, mesh, lasting, few, first, depth, all; these words are ignored"
            );
        }
        if rules != 0 {
            tracing::info!(
                drawn = rules & LIKELY_DRAWN != 0,
                shaders = rules & LIKELY_SHADERS != 0,
                mesh = rules & LIKELY_MESH != 0,
                lasting = rules & LIKELY_LASTING != 0,
                few = rules & LIKELY_FEW != 0,
                first = rules & LIKELY_FIRST != 0,
                depth = rules & LIKELY_DEPTH != 0,
                few_max = few_max(),
                needed_only_wait = waits_for_needed_only(),
                "LARP_PIPELINE_LIKELY: the pipelines these rules name are made after the drawn list's and before the \
                 rest, and are needed by the loading screen's needed-only wait (default: lasting; =0 to disable)"
            );
        }
        rules
    })
}

/// `LARP_PIPELINE_FILL_FIRST=<rules>` (the rules and words of
/// `LARP_PIPELINE_LIKELY`, [`parse_likely`]): the pipelines its rules name
/// that are not likely ([`likely_rules`]) are background work still, made
/// once the world is up on the background's workers at its priority, right
/// after [`C_COMPUTE_BG`] and before the title's other creations, the listed
/// and the quad mask variants made ahead. Defaults to `few,first` (order-only:
/// small graphics shader sets and the first state of every remaining shader set
/// compile ahead of duplicate state variants); `=0` or `=off` disables it.
fn fill_rules() -> u8 {
    static RULES: OnceLock<u8> = OnceLock::new();
    *RULES.get_or_init(|| {
        let env = std::env::var("LARP_PIPELINE_FILL_FIRST").ok();
        let (rules, unknown) = parse_rules_or_default(env.as_deref(), LIKELY_FEW | LIKELY_FIRST);
        if !unknown.is_empty() {
            tracing::warn!(
                ?unknown,
                "LARP_PIPELINE_FILL_FIRST: expects drawn, shaders, mesh, lasting, few, first, depth, all; these words are ignored"
            );
        }
        if rules != 0 {
            tracing::info!(
                drawn = rules & LIKELY_DRAWN != 0,
                shaders = rules & LIKELY_SHADERS != 0,
                mesh = rules & LIKELY_MESH != 0,
                lasting = rules & LIKELY_LASTING != 0,
                few = rules & LIKELY_FEW != 0,
                first = rules & LIKELY_FIRST != 0,
                depth = rules & LIKELY_DEPTH != 0,
                few_max = few_max(),
                "LARP_PIPELINE_FILL_FIRST: the pipelines these rules name are the first of the graphics/mesh background work (default: few,first; =0 to disable)"
            );
        }
        rules
    })
}

/// The rules either switch sets ([`likely_rules`], [`fill_rules`]): what
/// pipelines are judged by ([`judge`]); 0 by default, nothing is judged.
fn rules_read() -> u8 {
    likely_rules() | fill_rules()
}

/// Where a pipeline that meets the rules `met` stands in [`C_FIRST`]: 0
/// before 1.
fn fill_tier(met: u8) -> u32 {
    u32::from(met & (LIKELY_DRAWN | LIKELY_SHADERS | LIKELY_LASTING | LIKELY_FEW | LIKELY_FIRST | LIKELY_DEPTH) == 0)
}

/// `LARP_PIPELINE_FEW_MAX=<n>` (8): the most pipelines that may have a
/// pipeline's shaders for the `few` rule to name it ([`LIKELY_FEW`]).
fn few_max() -> u32 {
    static MAX: OnceLock<u32> = OnceLock::new();
    *MAX.get_or_init(|| {
        std::env::var("LARP_PIPELINE_FEW_MAX").ok().and_then(|v| v.trim().parse::<u32>().ok()).filter(|&n| n >= 1).unwrap_or(8)
    })
}

/// What names a pipeline's shaders together ([`SET_SIZES`]): each one's
/// stage and container hash, in one order whatever theirs.
fn shader_set<'a>(shaders: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let mut parts: Vec<String> = shaders.map(|(stage, hash)| format!("{stage}:{hash}")).collect();
    parts.sort();
    parts.join(" ")
}

/// How many of the pipelines this run has seen listed or created have each
/// set of shaders ([`shader_set`]), for the `few` rule: those with no mesh
/// stage that are neither compute pipelines nor quad mask variants. Counted
/// only with that rule set ([`note_likely`]).
static SET_SIZES: Mutex<Option<HashMap<String, u32>>> = Mutex::new(None);

/// Whether `count` pipelines having the same shaders are few (at most
/// `max`, [`few_max`]); none counted are not.
fn few(count: u32, max: u32) -> bool {
    (1..=max).contains(&count)
}

/// Whether `p` is one the `few` rule counts and judges ([`SET_SIZES`]), and
/// the name of its shaders together if so.
fn counted_set(p: &Pending) -> Option<String> {
    (rules_read() & LIKELY_FEW != 0 && !p.computes() && p.base.is_none() && p.shaders.iter().all(|s| s.stage != "mesh"))
        .then(|| shader_set(p.shaders.iter().map(|s| (s.stage, s.hash.as_str()))))
}

/// The key of the first pipeline this run has seen listed or created with
/// each set of shaders ([`shader_set`]), for the `first` rule: of the
/// graphics and mesh pipelines that are not quad mask variants. Kept only
/// with that rule set ([`note_likely`]).
static SET_FIRST: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

/// Notes in `firsts` that the pipeline with `key` has the shaders `set`
/// names, and says whether it is the first noted with them (the same answer
/// each time it is asked of one pipeline).
fn first_of_set(firsts: &mut HashMap<String, String>, set: String, key: &str) -> bool {
    firsts.entry(set).or_insert_with(|| key.to_owned()).as_str() == key
}

/// Whether `p` is one the `first` rule judges ([`SET_FIRST`]), and the name
/// of its shaders together if so.
fn first_set(p: &Pending) -> Option<String> {
    (rules_read() & LIKELY_FIRST != 0 && !p.computes() && p.base.is_none() && !p.shaders.is_empty())
        .then(|| shader_set(p.shaders.iter().map(|s| (s.stage, s.hash.as_str()))))
}

/// Whether the pipeline with `key` is in the drawn list at any place, past
/// [`keep_max`] too. Looked up only with a rule set that reads it.
fn drawn_any(key: &str) -> bool {
    rules_read() & (LIKELY_DRAWN | LIKELY_SHADERS) != 0 && records() && super::drawn::rank_of(key).is_some()
}

/// What the rules are asked of a pipeline ([`likely`]).
#[derive(Clone, Copy, Default, Debug)]
struct Facts {
    /// A compute pipeline: of [`C_COMPUTE`] already.
    compute: bool,
    /// One of the drawn list's kept ([`Pending::rank`]): of [`C_DRAWN`] already.
    ranked: bool,
    /// A quad mask variant.
    variant: bool,
    /// In the drawn list at any place ([`Pending::drawn_any`]).
    drawn: bool,
    /// Each of its shaders is one of a pipeline of the drawn list.
    shaders_drawn: bool,
    /// It has a mesh stage.
    mesh: bool,
    /// [`Pending::lasting_besides_depth`] (skin bake, cullfirst, onetime —
    /// excluding general depth-only pipelines).
    lasting: bool,
    /// Few pipelines have its shaders ([`few`]).
    few: bool,
    /// The first seen with its shaders ([`first_of_set`]).
    first: bool,
    /// [`Pending::depth_only`] (shadow maps, depth pre-passes).
    depth: bool,
}

/// The rules of `rules` a pipeline of these facts meets (0: none, it is not
/// likely, or it stands in a class before [`C_LIKELY`] already).
fn likely(rules: u8, f: Facts) -> u8 {
    if f.compute || f.ranked {
        return 0;
    }
    let mut met = 0;
    if f.drawn {
        met |= LIKELY_DRAWN;
    }
    if f.shaders_drawn && !f.variant {
        met |= LIKELY_SHADERS;
    }
    if f.mesh && !f.variant {
        met |= LIKELY_MESH;
    }
    if f.lasting {
        met |= LIKELY_LASTING;
    }
    if f.few && !f.mesh && !f.variant {
        met |= LIKELY_FEW;
    }
    if f.first && !f.variant {
        met |= LIKELY_FIRST;
    }
    if f.depth && !f.variant {
        met |= LIKELY_DEPTH;
    }
    met & rules
}

/// The hashes of the shaders of the drawn list's pipelines this run has
/// seen listed or created ([`note_likely`]), for the `shaders` rule.
static DRAWN_SHADERS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// The rules `p` meets now ([`likely`]) of those either switch sets
/// ([`rules_read`]); 0 with no rule set. The `few` rule only with the
/// pipelines `counted`: while they are still being listed or created each
/// one's shaders have had few so far.
fn judge(p: &Pending, counted: bool) -> u8 {
    let rules = rules_read();
    if rules == 0 {
        return 0;
    }
    let few = counted
        && counted_set(p).is_some_and(|set| {
            let sizes = SET_SIZES.lock().unwrap_or_else(|e| e.into_inner());
            sizes.as_ref().and_then(|sizes| sizes.get(&set)).is_some_and(|&count| few(count, few_max()))
        });
    let shaders_drawn = rules & LIKELY_SHADERS != 0 && !p.shaders.is_empty() && {
        let drawn = DRAWN_SHADERS.lock().unwrap_or_else(|e| e.into_inner());
        drawn.as_ref().is_some_and(|drawn| p.shaders.iter().all(|s| drawn.contains(s.hash.as_str())))
    };
    let first = first_set(p).is_some_and(|set| {
        let firsts = SET_FIRST.lock().unwrap_or_else(|e| e.into_inner());
        firsts.as_ref().and_then(|firsts| firsts.get(&set)).is_some_and(|key| *key == p.key)
    });
    likely(
        rules,
        Facts {
            compute: p.computes(),
            ranked: p.rank.is_some(),
            variant: p.base.is_some(),
            drawn: p.drawn_any,
            shaders_drawn,
            mesh: p.shaders.iter().any(|s| s.stage == "mesh"),
            lasting: p.lasting_besides_depth(),
            few,
            first,
            depth: p.depth_only(),
        },
    )
}

/// `p` is new to this run ([`shared`]), with a rule set: its shaders are
/// drawn ones if it is of the drawn list, and it is judged.
fn note_likely(p: &Pending) {
    if p.drawn_any && rules_read() & LIKELY_SHADERS != 0 {
        let mut drawn = DRAWN_SHADERS.lock().unwrap_or_else(|e| e.into_inner());
        drawn.get_or_insert_with(HashSet::new).extend(p.shaders.iter().map(|s| s.hash.clone()));
    }
    if let Some(set) = counted_set(p) {
        *SET_SIZES.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).entry(set).or_default() += 1;
    }
    if let Some(set) = first_set(p) {
        first_of_set(SET_FIRST.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new), set, &p.key);
    }
    let met = judge(p, false);
    let (likely, fill) = (met & likely_rules(), met & fill_rules());
    if likely != 0 {
        LIKELY_FOUND[0].fetch_add(1, Ordering::Relaxed);
    } else if fill != 0 {
        FILL_FOUND[0].fetch_add(1, Ordering::Relaxed);
    }
    p.likely.store(likely, Ordering::Relaxed);
    p.fill.store(fill, Ordering::Relaxed);
}

/// Pipelines found likely since the start, when first seen ([`note_likely`])
/// and later ([`promote_likely`]); and those found to be the first of the
/// background work ([`fill_rules`]).
static LIKELY_FOUND: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static FILL_FOUND: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Judges again every pipeline not found likely yet, and moves those that
/// are now, or are now the first of the background work, and still stand
/// queued into [`C_LIKELY`] or [`C_FIRST`]: the `shaders` rule reads the
/// shaders of the drawn list's pipelines, and one listed or created before
/// the last of those was seen was judged without them, and the `few` rule
/// is judged only here, with the pipelines counted. Run once the listed
/// ones are all queued ([`listed`]) and when the loading screen's wait
/// begins ([`wait_until_all_made`]), `at` which it is said. How many it
/// found likely or first, and how many of them it moved.
fn promote_likely(at: &str) -> (u64, u64) {
    let began = Instant::now();
    let all: Vec<Arc<Pending>> =
        SHARED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|m| m.values().cloned().collect()).unwrap_or_default();
    let (mut found, mut first, mut moved) = (0u64, 0u64, 0u64);
    for p in &all {
        if p.likely.load(Ordering::Relaxed) != 0 {
            continue;
        }
        let met = judge(p, true);
        let was = p.fill.load(Ordering::Relaxed);
        // (what it was found by before stays: the `few` rule's counts grow
        // with what the title creates; the other rules only ever add)
        let (likely, fill) = (met & likely_rules(), (met & fill_rules()) | was);
        if likely == 0 && fill == was {
            continue;
        }
        p.likely.store(likely, Ordering::Relaxed);
        p.fill.store(fill, Ordering::Relaxed);
        if likely != 0 {
            found += 1;
        } else {
            first += 1;
        }
        if p.queue_state.load(Ordering::Relaxed) != QUEUED {
            continue;
        }
        if class_of(p) < p.class.load(Ordering::Relaxed) {
            start(p, QUEUED);
            moved += 1;
        } else if likely == 0 && p.class.load(Ordering::Relaxed) == C_FIRST && fill_tier(fill) < fill_tier(was) {
            // Among the first of the background work already, and now of
            // its earlier tier: queued there too, the entry further back is
            // passed over once it is taken ([`Queue::fifo`]).
            let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            if p.queue_state.load(Ordering::Relaxed) == QUEUED {
                queue.push_queued(p);
                moved += 1;
            }
        }
    }
    LIKELY_FOUND[1].fetch_add(found, Ordering::Relaxed);
    FILL_FOUND[1].fetch_add(first, Ordering::Relaxed);
    tracing::info!(
        at,
        pipelines = all.len(),
        likely_when_first_seen = LIKELY_FOUND[0].load(Ordering::Relaxed),
        found_likely_now = found,
        first_of_the_background_when_first_seen = FILL_FOUND[0].load(Ordering::Relaxed),
        found_first_of_the_background_now = first,
        of_them_moved_ahead_in_the_queue = moved,
        shaders_of_the_drawn = DRAWN_SHADERS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, HashSet::len),
        shader_sets_counted_for_few = SET_SIZES.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, HashMap::len),
        needed_left = NEEDED.load(Ordering::Relaxed),
        queued_left = WAITING.load(Ordering::Relaxed),
        ms = began.elapsed().as_millis() as u64,
        "LARP_PIPELINE_LIKELY, LARP_PIPELINE_FILL_FIRST: pipelines judged again, those likely now are made before \
         the rest, those first of the background work before the rest of it"
    );
    (found + first, moved)
}

/// The process's memory: private bytes, working set, and the PC's
/// physical memory in use (all processes) and available.
#[derive(Clone, Copy, Default)]
struct Memory {
    private: u64,
    working_set: u64,
    system_in_use: u64,
    available: u64,
    /// The PC's commit headroom (`ullAvailPageFile`).
    commit_available: u64,
}

fn memory() -> Memory {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    let (system_in_use, available, commit_available) = if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 {
        (m.ullTotalPhys - m.ullAvailPhys, m.ullAvailPhys, m.ullAvailPageFile)
    } else {
        (0, u64::MAX, u64::MAX)
    };
    Memory {
        private: c.PagefileUsage as u64,
        working_set: c.WorkingSetSize as u64,
        system_in_use,
        available,
        commit_available,
    }
}

/// When keeping began (the first creation) and the memory then.
static KEEP_BASE: OnceLock<(Instant, Memory)> = OnceLock::new();
/// Keeping stopped: the cap was reached, or the host refused a creation.
static KEEP_FULL: AtomicBool = AtomicBool::new(false);
/// Creations made only to keep a pipeline that the host refused.
static KEEP_REFUSED: AtomicU64 = AtomicU64::new(0);

fn mb(bytes: u64) -> u64 {
    bytes / 1_000_000
}

/// Whether a graphics pipeline of the drawn list ([`drawn_rank`]) nothing
/// has asked for is made, from its blob, and kept (`LARP_KEEP_DRAWN`):
/// while the blobs of those kept come to less than the cap ([`keep_cap`])
/// and the PC has more physical memory available than the floor
/// ([`keep_floor`]), and with `LARP_KEEP_DRAWN_COMMIT_MB` more commit headroom than that
/// ([`keep_commit_floor`]). Says where it stopped when not.
fn admit(rank: u32) -> bool {
    if keep_mode() == Keep::Off || KEEP_FULL.load(Ordering::Relaxed) {
        return false;
    }
    let Some((_, base)) = KEEP_BASE.get() else { return false };
    let now = memory();
    let capped = KEPT_BLOB_BYTES.load(Ordering::Relaxed) >= keep_cap();
    let commit_low = commit_low(now.commit_available, keep_commit_floor());
    let floor_hit = now.available < keep_floor() || KEEP_FLOOR.load(Ordering::Relaxed);
    let top = keep_top();
    let top_full = KEPT_BLOB_BYTES.load(Ordering::Relaxed) >= keep_top_cap();
    let decided = admit_rule(capped, floor_hit, commit_low, top, top_full, rank);
    if decided == Admit::Keep && !floor_hit {
        return true;
    }
    // The memory floor alone: with `LARP_KEEP_DRAWN_TOP` the drawn list's first are
    // still kept, under the cap and the commit floor ([`keep_top`]).
    if decided != Admit::Stop {
        if !KEEP_FLOOR.swap(true, Ordering::Relaxed) {
            tracing::info!(
                top,
                floor_mb = mb(keep_floor()),
                available_mb = mb(now.available),
                kept_from_drawn_list = KEPT_DRAWN.load(Ordering::Relaxed),
                kept_blob_mb = mb(KEPT_BLOB_BYTES.load(Ordering::Relaxed)),
                private_mb = mb(now.private),
                top_cap_mb = mb(keep_top_cap()),
                "pipelines kept with nothing asking: under the floor of the PC's available memory; the drawn \
                 list's first LARP_KEEP_DRAWN_TOP are still kept (while the kept blobs are under \
                 LARP_KEEP_DRAWN_TOP_MB), the rest made for their blobs or passed over"
            );
        }
        return decided == Admit::Keep;
    }
    if !KEEP_FULL.swap(true, Ordering::Relaxed) {
        tracing::info!(
            by = if capped {
                "the cap on their blobs"
            } else if commit_low {
                "the floor of the PC's commit headroom (LARP_KEEP_DRAWN_COMMIT_MB)"
            } else {
                "the floor of the PC's available memory"
            },
            cap_mb = mb(keep_cap()),
            floor_mb = mb(keep_floor()),
            available_mb = mb(now.available),
            commit_floor_mb = mb(keep_commit_floor()),
            commit_available_mb = mb(now.commit_available),
            private_mb_at_start = mb(base.private),
            private_mb = mb(now.private),
            working_set_mb = mb(now.working_set),
            system_in_use_mb = mb(now.system_in_use),
            kept_from_drawn_list = KEPT_DRAWN.load(Ordering::Relaxed),
            kept_blob_mb = mb(KEPT_BLOB_BYTES.load(Ordering::Relaxed)),
            s_since_the_first_creation = KEEP_BASE.get().map_or(0, |(at, _)| at.elapsed().as_secs()),
            "pipelines kept with nothing asking: stopped here, no more are kept (larp's way from here: made for the \
             blob and released, or passed over)"
        );
    }
    false
}

/// What [`admit`] decides for one of the drawn list's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Admit {
    /// Made from its blob and kept.
    Keep,
    /// Not kept, but keeping goes on for the drawn list's first (`LARP_KEEP_DRAWN_TOP`).
    Pass,
    /// Keeping stops here.
    Stop,
}

/// [`admit`]'s rule: kept under the cap, the memory floor and the commit floor; under the
/// memory floor alone, kept if `rank` is under `top` ([`keep_top`]; 0: off, it stops) until
/// the kept blobs reach their own cap (`top_full`, [`keep_top_cap`]: then it stops).
fn admit_rule(capped: bool, floor_hit: bool, commit_low: bool, top: u32, top_full: bool, rank: u32) -> Admit {
    if !capped && !floor_hit && !commit_low {
        Admit::Keep
    } else if !capped && !commit_low && top > 0 && !top_full {
        if rank < top { Admit::Keep } else { Admit::Pass }
    } else {
        Admit::Stop
    }
}

/// Default commit-headroom floor (4 GiB) below which quad mask variant
/// retention pauses (upstream #1640).
const QUAD_LOW_COMMIT_HEADROOM_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Whether a quad mask variant is kept resident once made when nothing has
/// asked for it yet (upstream #1640): yes, unless opted out
/// (`LARP_KEEP_QUAD_VARIANTS=0`) or Windows commit headroom falls below 4 GiB.
fn admit_quad() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    let on = *ENABLED.get_or_init(|| {
        std::env::var("LARP_KEEP_QUAD_VARIANTS").ok().as_deref() != Some("0")
    });
    if !on || KEEP_FULL.load(Ordering::Relaxed) {
        return false;
    }
    let now = memory();
    keeps_quad_variant(true, commit_low(now.commit_available, QUAD_LOW_COMMIT_HEADROOM_BYTES))
}

fn keeps_quad_variant(is_quad_variant: bool, commit_is_low: bool) -> bool {
    is_quad_variant && !commit_is_low
}

/// The host refused a creation made only to keep its pipeline: at the
/// eighth, keeping stops, said once (one the host refuses whatever its
/// memory is not reason enough).
fn keep_refused() {
    if KEEP_REFUSED.fetch_add(1, Ordering::Relaxed) + 1 >= 8 && !KEEP_FULL.swap(true, Ordering::Relaxed) {
        let now = memory();
        tracing::warn!(
            private_mb = mb(now.private),
            kept_from_drawn_list = KEPT_DRAWN.load(Ordering::Relaxed),
            "pipelines kept with nothing asking: the host refused 8 creations, no more are kept (larp's way from here)"
        );
    }
}

/// The end of the first wait on the loading screen ([`wait_until_all_made`]):
/// what was kept, and the memory before and after.
fn say_kept(made: u64) {
    let now = memory();
    let (began, base) = KEEP_BASE.get().copied().unwrap_or((Instant::now(), now));
    let drawn = KEPT_DRAWN.load(Ordering::Relaxed);
    let drawn_mb = mb(KEPT_BLOB_BYTES.load(Ordering::Relaxed));
    let (listed, most_runs) = if records() { super::drawn::size() } else { (0, 0) };
    tracing::info!(
        drawn_list = listed,
        drawn_list_found = DRAWN_FOUND.load(Ordering::Relaxed),
        most_runs,
        at_most = keep_max(),
        mode = ?keep_mode(),
        "pipelines kept for draws from the drawn list: {drawn} ({drawn_mb} MB of blobs)"
    );
    tracing::info!(
        kept_asked_for = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
        kept_compute = KEPT_COMPUTE.load(Ordering::Relaxed),
        released = RELEASED.load(Ordering::Relaxed),
        passed_over = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
        refused = KEEP_REFUSED.load(Ordering::Relaxed),
        stopped = KEEP_FULL.load(Ordering::Relaxed),
        cap_mb = mb(keep_cap()),
        floor_mb = mb(keep_floor()),
        available_mb_after = mb(now.available),
        made,
        private_mb_before = mb(base.private),
        private_mb_after = mb(now.private),
        working_set_mb_before = mb(base.working_set),
        working_set_mb_after = mb(now.working_set),
        system_in_use_mb_before = mb(base.system_in_use),
        system_in_use_mb_after = mb(now.system_in_use),
        s_since_the_first_creation = format_args!("{:.1}", began.elapsed().as_secs_f64()),
        "pipelines kept when the loading screen's wait ended: kept with nothing asking, the process's memory at the \
         first creation and now"
    );
}

/// Listed or created pipelines in the drawn list.
static DRAWN_FOUND: AtomicU64 = AtomicU64::new(0);

/// The graphics and mesh pipelines draws asked for in this run, for the
/// drawn list ([`drawn_deltas`]), and whether one was added since its
/// last save.
static DRAWN: Mutex<Vec<Arc<Pending>>> = Mutex::new(Vec::new());
static DRAWN_NEW: AtomicBool = AtomicBool::new(false);

/// `LARP_PIPELINE_RECORD_COMPUTE` (on by default; `=0` or `=off` disables):
/// the drawn list also records the compute pipelines dispatches ask for, so any
/// newly-encountered compute pipeline becomes needed on the next start
/// ([`is_dispatched_compute`]).
fn records_compute() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_default_on(std::env::var("LARP_PIPELINE_RECORD_COMPUTE").ok().as_deref());
        tracing::info!(
            on,
            "LARP_PIPELINE_RECORD_COMPUTE: the drawn list also records the compute pipelines dispatched (default on; =0 to disable)"
        );
        on
    })
}

/// Whether a pipeline first asked for goes to the drawn list: with the
/// list recorded at all (`records`, [`records`]), a graphics or mesh
/// pipeline, and a compute one only with `compute_too` ([`records_compute`]).
fn for_the_drawn_list(records: bool, computes: bool, compute_too: bool) -> bool {
    records && (!computes || compute_too)
}

/// A draw asked for `p` for the first time in this run: one for the drawn
/// list, if it is a graphics or mesh pipeline (or a compute one, with
/// [`records_compute`]).
fn note_drawn(p: &Arc<Pending>) {
    if !for_the_drawn_list(records(), p.computes(), p.computes() && records_compute()) {
        return;
    }
    p.recorded.store(true, Ordering::Relaxed);
    DRAWN.lock().unwrap_or_else(|e| e.into_inner()).push(p.clone());
    DRAWN_NEW.store(true, Ordering::Relaxed);
}

/// What this run adds to the drawn list since the last call: per pipeline
/// its key, 1 for this run the first time, and the frames drawn in since.
pub(crate) fn drawn_deltas() -> Vec<(String, u32, u32)> {
    DRAWN_NEW.store(false, Ordering::Relaxed);
    let drawn = DRAWN.lock().unwrap_or_else(|e| e.into_inner());
    drawn
        .iter()
        .filter_map(|p| {
            let runs = u32::from(!p.counted_run.swap(true, Ordering::Relaxed));
            let frames = p.frames.swap(0, Ordering::Relaxed);
            (runs != 0 || frames != 0).then(|| (p.key.clone(), runs, frames))
        })
        .collect()
}

/// Whether draws asked for a pipeline the drawn list was not saved with.
pub(crate) fn drawn_waiting() -> bool {
    DRAWN_NEW.load(Ordering::Relaxed)
}

/// Pipelines first asked for by a draw or dispatch before they were made,
/// graphics and compute, and the microseconds draws and dispatches waited
/// for pipelines being made: since the last frame line ([`report_draw_path`]).
static ON_DRAW_PATH: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static DRAW_PATH_US: AtomicU64 = AtomicU64::new(0);
static ON_DRAW_PATH_ALL: AtomicU64 = AtomicU64::new(0);

/// The line after the frame line: pipelines made on the draw path since
/// the last one, and the memory.
pub(crate) fn report_draw_path() {
    let graphics = ON_DRAW_PATH[0].swap(0, Ordering::Relaxed);
    let compute = ON_DRAW_PATH[1].swap(0, Ordering::Relaxed);
    let ms = DRAW_PATH_US.swap(0, Ordering::Relaxed) / 1000;
    let now = memory();
    tracing::info!(
        "pipelines made on the draw path since the last line: {graphics} graphics, {compute} compute, {ms} ms of \
         waits for them (all threads), {} since the start; kept with nothing asking: {} of the drawn list; depth-only \
         waits since the start: {} made, {} cut short, {} ms in all, the longest {} ms; private {} MB, working set {} MB, PC in use {} MB",
        ON_DRAW_PATH_ALL.load(Ordering::Relaxed),
        KEPT_DRAWN.load(Ordering::Relaxed),
        DEPTH_WAITS[0].load(Ordering::Relaxed),
        DEPTH_WAITS[1].load(Ordering::Relaxed),
        DEPTH_WAIT_MS[0].load(Ordering::Relaxed),
        DEPTH_WAIT_MS[1].load(Ordering::Relaxed),
        mb(now.private),
        mb(now.working_set),
        mb(now.system_in_use),
    );
    if IN_WORLD.load(Ordering::Relaxed) {
        static MADE_AT_LINE: AtomicU64 = AtomicU64::new(u64::MAX);
        let made = FINISHED.load(Ordering::Relaxed);
        let before = MADE_AT_LINE.swap(made, Ordering::Relaxed);
        tracing::info!(
            "pipelines in the world since the last line: {} made, {} queued or being made ({} being made now){}; {}",
            if before == u64::MAX { 0 } else { made.saturating_sub(before) },
            WAITING.load(Ordering::Relaxed),
            BUSY.load(Ordering::Relaxed),
            if list_used() {
                format!(
                    "; left out as never made unasked (LARP_PIPELINE_LIST_USED): {} listed, {} title creations, {} quad mask variants",
                    LEFT_UNUSED[0].load(Ordering::Relaxed),
                    LEFT_UNUSED[1].load(Ordering::Relaxed),
                    LEFT_UNUSED[2].load(Ordering::Relaxed)
                )
            } else {
                String::new()
            },
            background_note()
        );
    }
    say_every_minute();
}

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads.
const WAIT_BUDGET: Duration = Duration::from_millis(500);

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made: nothing is queued, noted or waited for.
pub(crate) fn made(p: &Arc<Pending>) -> Option<&HostPipeline> {
    if heapcap::on() {
        heapcap::stamp(p, crate::frame::current());
    }
    p.made.get()?.as_ref()
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    let frame = crate::frame::current();
    // (`LARP_PIPELINE_HEAP_CAP`: stamped before the slot is read, `heapcap::stamp`)
    let capped = heapcap::on();
    if capped {
        heapcap::stamp(p, frame);
    }
    let first = p.asked.load(Ordering::Relaxed) == u64::MAX
        && p.asked.compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed).is_ok();
    if first {
        if let Some(base) = &p.base {
            // The next start makes the variant with its pipeline ([`listed`]).
            super::created::note_quad(&base.key);
            p.origin.fetch_or(FROM_DRAW, Ordering::Relaxed);
            variants_of_set(base);
        }
        note_drawn(p);
        chunked::first_ask(p);
        if compute_neighbors() > 0 && p.computes() {
            neighbor_first_ask(p);
        }
        if p.kept_top.load(Ordering::Relaxed) && IN_WORLD.load(Ordering::Relaxed) && p.made.get().is_some() {
            KEPT_TOP_FOUND.fetch_add(1, Ordering::Relaxed);
        }
    }
    chunked::used(p, frame);
    // The frames it is drawn in, for the drawn list.
    if p.recorded.load(Ordering::Relaxed)
        && p.last_frame.load(Ordering::Relaxed) != frame
        && p.last_frame.swap(frame, Ordering::Relaxed) != frame
    {
        p.frames.fetch_add(1, Ordering::Relaxed);
    }
    // A slow one's first ask, and a wait for one the loading screen's wait
    // left being made, are said ([`SLOW`], [`LEFT_BEHIND`]).
    if first && p.flags.load(Ordering::Relaxed) & (SLOW | LEFT_BEHIND) != 0 {
        let flags = p.flags.fetch_or(TOLD_ASK, Ordering::Relaxed);
        if flags & TOLD_ASK == 0 {
            tracing::info!(
                key = %p.key,
                kind = p.kind(),
                frame,
                made = p.made.get().is_some(),
                left_behind = flags & LEFT_BEHIND != 0,
                "pipeline: a slow one is first asked for by a draw or dispatch"
            );
        }
    }
    if p.made.get().is_none() {
        let began = Instant::now();
        if capped {
            heapcap::asked_again(p, frame);
        }
        // The frame of its first ask, or of its first ask after the cap
        // released it (`Pending::back`, never set with the cap off): its
        // draws wait as in a first ask's frame.
        let first_frame = p.asked.load(Ordering::Relaxed) == frame || p.back.load(Ordering::Relaxed) == frame;
        if first {
            ON_DRAW_PATH[usize::from(p.computes())].fetch_add(1, Ordering::Relaxed);
            ON_DRAW_PATH_ALL.fetch_add(1, Ordering::Relaxed);
        }
        let _told = (p.flags.load(Ordering::Relaxed) & LEFT_BEHIND != 0).then(|| LeftBehindWait { p: p.as_ref(), frame, began });
        let before = first.then(|| state_before(p));
        if first {
            p.first_ask_ms.store(crate::host::now_ms(), Ordering::Relaxed);
            if p.queue_state.load(Ordering::Relaxed) == MAKING {
                boost(p);
            }
            if boost_shared_on() {
                boost_sharing(p);
            }
        }
        start(p, REQUESTED);
        if first && compute_neighbors() > 0 && p.computes() {
            ask_neighbors(p);
        }
        let mut here = false;
        if skips(p) {
            // Made by a worker (`URGENT`), waited for briefly in the frame
            // of its first ask only; its draws are skipped until it is made
            // (a non-lasting quad mask variant never waits by default and
            // draws with its base meanwhile; `LARP_QUAD_VARIANT_WAIT=1` or
            // `LARP_PIPELINE_VARIANT_NO_WAIT=0` restores the brief wait).
            if waits_briefly(first_frame, p.base.is_some(), variant_no_wait_on()) {
                wait_briefly(p, frame);
            }
            if first && p.made.get().is_none() {
                p.flags.fetch_or(SKIPPED, Ordering::Relaxed);
                SKIPS.fetch_add(1, Ordering::Relaxed);
            }
        } else if p.depth_bounded() {
            // Depth-only in the world (shadow casters, depth pre-passes): by default waited
            // for until made by a worker, in every frame it is asked for, within the
            // watchdog's bounds ([`wait_depth_until_made`]); the console never skips a draw,
            // and a caster skipped once can stay out of a shadow map the title does not draw
            // again. With `LARP_PIPELINE_DEPTH_WAIT_MS`: in the frame of its first ask within
            // that budget ([`wait_depth`]), then skipped until made. Never made on the
            // title's thread (one took a driver over 3 minutes).
            if depth_wait_budget().is_none() {
                wait_depth_until_made(p, frame);
            } else if first_frame {
                wait_depth(p, frame);
            }
            if p.made.get().is_none() && p.flags.fetch_or(SKIPPED, Ordering::Relaxed) & SKIPPED == 0 {
                SKIPS.fetch_add(1, Ordering::Relaxed);
            }
        } else if p.base.is_some() && !p.lasting() && IN_WORLD.load(Ordering::Relaxed) && variant_no_wait_on() {
            // Non-lasting quad mask variant in the world: draw with its base
            // pipeline while workers finish making the variant (upstream
            // #1640). Before the world it waits as any other: what the
            // loading screen and opening sets up once stays.
        } else if waits_for_all() {
            here = wait_for(p, frame);
        } else {
            wait(p, frame);
            if p.made.get().is_none() && p.lasting() && first_frame {
                wait_lasting(p, frame);
            }
        }
        let waited = began.elapsed();
        DRAW_PATH_US.fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
        crate::longframe::add(crate::longframe::Item::PipelineWait, waited.as_micros() as u64);
        if let Some(before) = before
            && waited >= SLOW_ASK
        {
            note_slow_ask(p, frame, waited, here, before);
        }
    }
    p.made.get()?.as_ref()
}

/// `LARP_COMPUTE_NEIGHBORS=<n>` (0, off, by default): in the world, the first dispatch
/// of a compute pipeline not made (its frame waits while the dispatching thread makes
/// it) asks also for the `n` computes before it and after it in the title's order of
/// creation (and in the list's, the same order from an earlier run) that nothing has
/// asked for and that are not made, first among what is asked for ([`ask_neighbors`]):
/// made beside it by the workers, not one after the other by the dispatching thread. The
/// title creates the computes of one pass next to each other, and dispatches them in
/// one frame: a tester's build 63 session (GTX 1660 Ti, 12-21) held 27 frames for
/// computes compiled on the draw path, 82 s in all, and 7 of those frames waited for
/// two or three computes created one after the other (list places 1595, 1596, 1597:
/// 1.2 + 7.5 + 6.7 s, one frame of 14.2 s; 1682-1684: 0.5 + 5.5 + 5.9 s). Over our runs'
/// drawn lists 74 % of a dispatched compute's next neighbours were dispatched too (54 %
/// of all computes). Most neighbours asked are made for nothing this frame; each is a
/// compile of seconds on a slow PC.
fn compute_neighbors() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        let n = parse_neighbors(std::env::var("LARP_COMPUTE_NEIGHBORS").ok().as_deref());
        if n > 0 {
            tracing::info!(
                n,
                "LARP_COMPUTE_NEIGHBORS: in the world a compute's first dispatch asks for the computes created next to \
                 it too (made beside it, not after it)"
            );
        }
        n
    })
}

fn parse_neighbors(value: Option<&str>) -> usize {
    value.and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0).min(16)
}

/// [`Pending::order_at`]'s orders: the list's (`super::created`, an earlier run's
/// creations), and the title's creations in this run.
const ORDER_LIST: usize = 0;
const ORDER_TITLE: usize = 1;

/// The compute pipelines in each order ([`ORDER_LIST`], [`ORDER_TITLE`]), with
/// `LARP_COMPUTE_NEIGHBORS` only.
static COMPUTE_ORDER: Mutex<[Vec<Arc<Pending>>; 2]> = Mutex::new([Vec::new(), Vec::new()]);

/// Places `p`, a compute pipeline, in the order `which` ([`compute_neighbors`] on).
fn note_order(p: &Arc<Pending>, which: usize) {
    if compute_neighbors() == 0 || !p.computes() || p.order_at[which].load(Ordering::Relaxed) != u32::MAX {
        return;
    }
    let mut order = COMPUTE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
    if p.order_at[which].load(Ordering::Relaxed) != u32::MAX {
        return;
    }
    let at = u32::try_from(order[which].len()).unwrap_or(u32::MAX - 1);
    order[which].push(p.clone());
    p.order_at[which].store(at, Ordering::Relaxed);
}

/// The computes within `n` places of `p` in either order that nothing has asked for
/// and that are not made.
fn neighbors_of(p: &Pending, n: usize) -> Vec<Arc<Pending>> {
    let order = COMPUTE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<Arc<Pending>> = Vec::new();
    for (which, list) in order.iter().enumerate() {
        let at = p.order_at[which].load(Ordering::Relaxed);
        if at == u32::MAX || list.is_empty() {
            continue;
        }
        let at = at as usize;
        for q in &list[at.saturating_sub(n)..(at + n + 1).min(list.len())] {
            if std::ptr::eq(q.as_ref(), p)
                || q.made.get().is_some()
                || q.asked.load(Ordering::Relaxed) != u64::MAX
                || out.iter().any(|o| Arc::ptr_eq(o, q))
            {
                continue;
            }
            out.push(q.clone());
        }
    }
    out
}

/// Neighbours' asks ([`compute_neighbors`]): the first dispatches of computes not made, the
/// neighbours asked for, of those first dispatched since, and of those the ones found
/// made at that dispatch and the ones still being made.
static NEIGHBOR_ASKS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// `p`, a compute not made, is first dispatched in the world (its frame waits for its
/// make): its neighbours not made are put first among what draws and dispatches ask for
/// ([`Queue::push_ahead`]), so that the workers make them while the dispatching thread
/// makes `p`, before the frame's next dispatches ask for them. Not for a compute found
/// made: at the world's start nearly every dispatched one is, and their neighbours would
/// be most of the computes never dispatched, ahead of what the draws ask for.
fn ask_neighbors(p: &Arc<Pending>) {
    if !IN_WORLD.load(Ordering::Relaxed) {
        return;
    }
    NEIGHBOR_ASKS[0].fetch_add(1, Ordering::Relaxed);
    let near = neighbors_of(p, compute_neighbors());
    if near.is_empty() {
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let mut queued = false;
    // (in reverse, so that the nearest after `p` is the first taken)
    for q in near.iter().rev() {
        if q.neighbor.swap(true, Ordering::Relaxed) {
            continue;
        }
        if let Some(new) = queue.push_ahead(q) {
            if new {
                PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
            }
            NEIGHBOR_ASKS[1].fetch_add(1, Ordering::Relaxed);
            queued = true;
        }
    }
    drop(queue);
    if queued {
        URGENT.notify_all();
        AVAILABLE.notify_all();
    }
}

/// `p`'s first ask: counted if a neighbour asked for it ahead.
fn neighbor_first_ask(p: &Pending) {
    if !p.neighbor.load(Ordering::Relaxed) {
        return;
    }
    NEIGHBOR_ASKS[2].fetch_add(1, Ordering::Relaxed);
    NEIGHBOR_ASKS[if p.made.get().is_some() { 3 } else { 4 }].fetch_add(1, Ordering::Relaxed);
}

/// A first ask that waits this long or more is said in a line
/// ([`note_slow_ask`]).
const SLOW_ASK: Duration = Duration::from_millis(100);

/// First asks that waited [`SLOW_ASK`] or more since the start, and their
/// milliseconds.
static SLOW_ASKS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Of those, the computes' (dispatches hold their frame): count, ms, the longest.
static COMPUTE_SLOW_ASKS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Where `p` stood when a draw or dispatch first asked for it, not made.
fn state_before(p: &Pending) -> &'static str {
    let flags = p.flags.load(Ordering::Relaxed);
    if flags & LEFT_BEHIND != 0 {
        return "left being made when the loading screen's wait ended";
    }
    if flags & KNOWN != 0 {
        return "left out of the queue at the start, its blob known to be on disk";
    }
    if p.warmed.load(Ordering::Relaxed) {
        return match p.how.load(Ordering::Relaxed) {
            super::blobs::HOW_PASSED => "passed over at the start, its blob on disk",
            super::blobs::HOW_LOADED => "created from its blob at the start and released",
            _ => "compiled at the start for its blob and released",
        };
    }
    match p.queue_state.load(Ordering::Relaxed) {
        QUEUED => "queued, not taken by a worker yet",
        MAKING => "being made by a worker",
        REQUESTED => "asked for by another draw already",
        _ => "never queued",
    }
}

/// A draw's or dispatch's first ask for `p` waited [`SLOW_ASK`] or more
/// (`waited`; with `here`, its own thread made it): said in a line, the
/// first 300, with where it stood ([`state_before`]), where it came from,
/// what its make did and how long its translations and host creation took.
fn note_slow_ask(p: &Pending, frame: u64, waited: Duration, here: bool, before: &str) {
    let n = SLOW_ASKS[0].fetch_add(1, Ordering::Relaxed);
    SLOW_ASKS[1].fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
    if p.computes() {
        COMPUTE_SLOW_ASKS[0].fetch_add(1, Ordering::Relaxed);
        COMPUTE_SLOW_ASKS[1].fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
        COMPUTE_SLOW_ASKS[2].fetch_max(waited.as_millis() as u64, Ordering::Relaxed);
    }
    if n >= 300 {
        if n == 300 {
            tracing::info!("pipeline: slow first asks are no more said one by one (the \"all made\" lines count them)");
        }
        return;
    }
    tracing::info!(
        key = %p.key,
        kind = p.kind(),
        depth_only = p.depth_only(),
        prewarmed = p.prewarmed.load(Ordering::Relaxed),
        frame,
        waited_ms = waited.as_millis() as u64,
        made_by = if here { "the asking thread" } else { "a worker" },
        before,
        origin = %origin_text(p.origin.load(Ordering::Relaxed)),
        make = super::blobs::how_text(p.how.load(Ordering::Relaxed)),
        translate_ms = p.ms[0].load(Ordering::Relaxed),
        create_ms = p.ms[1].load(Ordering::Relaxed),
        drawn_list_rank_runs_frames = ?super::drawn::entry_of(&p.key),
        shaders = %p.described(),
        "pipeline: a draw or dispatch waited 100 ms or more for it, its first ask (made on the draw path)"
    );
}

/// The end of a make of a pipeline, however it ends (made, released, not
/// made): one the loading screen's wait left being made is counted off
/// [`LEFT`] and said.
struct MakeEnds<'a>(&'a Pending);

impl Drop for MakeEnds<'_> {
    fn drop(&mut self) {
        let p = self.0;
        let flags = p.flags.fetch_or(MAKE_ENDED, Ordering::AcqRel);
        if flags & LEFT_BEHIND != 0 && p.flags.fetch_or(LEFT_COUNTED, Ordering::AcqRel) & LEFT_COUNTED == 0 {
            let left = LEFT.fetch_sub(1, Ordering::AcqRel).saturating_sub(1);
            tracing::info!(
                key = %p.key,
                kind = p.kind(),
                // Kept for draws; false: not asked for, so made only
                // for its blob and released ([`Pending::make`]), or not
                // made.
                kept = p.made.get().is_some_and(|m| m.is_some()),
                taken_s_ago = p.taken.get().map_or(0, |t| t.elapsed().as_secs()),
                asked_at_frame = ?p.asked_at(),
                frame = crate::frame::current(),
                left_behind_still_being_made = left,
                "pipeline: one the loading screen's wait left being made is done"
            );
        }
    }
}

/// A draw's or dispatch's wait for a pipeline the loading screen's wait
/// left being made ([`LEFT_BEHIND`]): said when it ends, the first time.
struct LeftBehindWait<'a> {
    p: &'a Pending,
    frame: u64,
    began: Instant,
}

impl Drop for LeftBehindWait<'_> {
    fn drop(&mut self) {
        if self.p.flags.fetch_or(TOLD_WAIT, Ordering::Relaxed) & TOLD_WAIT == 0 {
            tracing::warn!(
                key = %self.p.key,
                kind = self.p.kind(),
                frame = self.frame,
                ms = self.began.elapsed().as_millis() as u64,
                made = self.p.made.get().is_some(),
                "pipeline: a draw or dispatch waited for one the loading screen's wait left being made"
            );
        }
    }
}

/// Whether a draw or dispatch whose pipeline is being made waits for it,
/// however long that takes: nothing is dropped for a pipeline that is
/// being made. On where the title's watchdog can be fed
/// ([`feed_watchdog_at`]: this build of the title); otherwise the frame's
/// budget ([`wait`]) and the waits past it ([`wait_lasting`]).
///
/// Two cold runs dropped the first frames of work the title
/// sets up once and then carries from frame to frame (hair strands, the
/// sky's and the lights' caches), and stayed wrong minutes after every
/// pipeline was made (hair broken, the scene darker); a warm run,
/// same build, dropped almost nothing and was right. A warm run's late
/// pipeline is rare (18 first drops in all of it) and costs one load or
/// compile (a tenth of a second mostly; graphics ones are made on the
/// waiting thread), so it is waited for too.
fn waits_for_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = HEARTBEAT.load(Ordering::Relaxed) != 0;
        tracing::info!(
            on,
            "pipelines: draws and dispatches wait for every pipeline being made, however long (where the title's \
             watchdog is fed)"
        );
        on
    })
}

/// The title's watchdog heartbeat (0: not known for this build).
static HEARTBEAT: AtomicUsize = AtomicUsize::new(0);

/// The title's watchdog heartbeat is at `at` (`larp_loader::watchdog_heartbeat`).
pub(crate) fn feed_watchdog_at(at: usize) {
    HEARTBEAT.store(at, Ordering::Relaxed);
    feeder();
}

/// Whether the watchdog is fed for the whole run and not only while a title
/// thread waits for a pipeline: with GPU-based validation on
/// (`LARP_D3D12_GBV` with the debug layer; `crate::host`). Validation
/// patches every shader, a pipeline's first use then takes a third of a
/// second to a second with no title thread in [`wait_for`], and the
/// world's first frame outlasts the watchdog's 30 seconds (one run
/// was ended by the watchdog). A frame's time under validation
/// says nothing the watchdog should judge.
fn feeds_always() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("LARP_D3D12_DEBUG").is_some()
            && std::env::var_os("LARP_D3D12_GBV").is_some()
    })
}

/// Title threads waiting in [`wait_for`] now.
static IN_WAIT: AtomicU64 = AtomicU64::new(0);

/// Whether a title thread waits for a pipeline now ([`wait_for`]). `LARP_MESHVS_YIELD=1`
/// holds the vertex forms' variants back while one does (`super::vertex`). Not while
/// pipelines are merely queued ([`WAITING`]): the queue is seldom empty (my1/my2-on 12-21,
/// roommate PC: no variant was made in 900 s, every mesh call kept its mesh form, card +1.2 ms).
pub(crate) fn behind() -> bool {
    IN_WAIT.load(Ordering::Relaxed) != 0
}

/// Waits for the card ([`card_wait_feeds`]) that feed the watchdog now ([`feeder`]).
static CARD_WAITS: AtomicU64 = AtomicU64::new(0);

/// The watchdog is fed while this lives ([`card_wait_feeds`]).
pub(crate) struct CardWaitFeed(());

impl Drop for CardWaitFeed {
    fn drop(&mut self) {
        CARD_WAITS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Feeds the title's watchdog while a wait for the card lasts (`host::wait_card`); `None`
/// where its heartbeat is not known for this build.
///
/// The title's thread waits for a fence the card signals once it ends a submission; while
/// the card is held up, the title stands still with no call of ours being slow. Upstream
/// saw an 8 GB card with its memory at the budget (6,969 MB of 7,177) take 33 s for one
/// submission and then go on, and the watchdog had ended the run at 30 s. A hung card is
/// still reset by Windows at its GPU timeout (the removed device ends the run with its own
/// report), and `host::wait_card` feeds for a bounded time only.
///
/// Ported from ka1qux/clancy-larp a3179326 and 52d92aae.
pub(crate) fn card_wait_feeds() -> Option<CardWaitFeed> {
    if HEARTBEAT.load(Ordering::Relaxed) == 0 {
        return None;
    }
    CARD_WAITS.fetch_add(1, Ordering::Relaxed);
    feeder();
    Some(CardWaitFeed(()))
}

/// A stretch of time in which title threads waited for pipelines
/// ([`wait_for`]), from the first wait to the last one's end with less
/// than a second between waits.
struct Episode {
    began: Instant,
    frame: u64,
    /// Library loads and compiles so far when it began, and those made by
    /// title threads ([`MADE_HERE`]).
    made: u64,
    here: u64,
    waits: u64,
    longest: Duration,
    /// When the last wait ended (`None` while one is under way).
    ended: Option<Instant>,
    /// When it was last said while under way ([`tell_episode`]).
    told: Option<Instant>,
}

static EPISODE: Mutex<Option<Episode>> = Mutex::new(None);

/// Library loads and compiles so far.
fn made_so_far() -> u64 {
    super::blobs::MADE.load(Ordering::Relaxed) + super::blobs::LOADED.load(Ordering::Relaxed)
}

/// Episodes under a second, and their milliseconds (said in the
/// "host pipelines: all made" line).
static SHORT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` until it is made: on this thread if no worker has taken
/// it, else until the worker is done. The watchdog is fed meanwhile
/// ([`feeder`]).
///
/// A compute pipeline is made here too, not put at the front of the queue
/// for a worker: in one cold run a thread that waited hid the title's next
/// dispatch, so one pipeline was made at a time (240 compute
/// pipelines, one or two in flight, 7 of the 8 workers idle). With every
/// pipeline queued at creation ([`created`]) the workers are all busy, and
/// a pipeline put at the front waited for one of them to come free; made
/// here, the title's next need is a compiler of its own beside the
/// workers. (The budgeted waits leave compute to the workers: a compile
/// can take many seconds, and those waits can end.)
fn wait_for(p: &Arc<Pending>, frame: u64) -> bool {
    let _zone = larp_tracy::zone!("pipeline: wait until made");
    feeder();
    if IN_WAIT.fetch_add(1, Ordering::Relaxed) == 0 {
        let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
        match episode.as_mut() {
            Some(e) => e.ended = None,
            None => {
                *episode = Some(Episode {
                    began: Instant::now(),
                    frame,
                    made: made_so_far(),
                    here: MADE_HERE.load(Ordering::Relaxed),
                    waits: 0,
                    longest: Duration::ZERO,
                    ended: None,
                    told: None,
                })
            }
        }
    }
    let started = Instant::now();
    let claimed = claim(p);
    if claimed {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineMake, frame);
        make_here(p);
    } else {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineWait, frame);
        let mut look = makerlook::Look::new();
        let mut said = Duration::from_secs(60);
        while p.made.get().is_none() {
            look.find(|| maker_of(p));
            sleep_until_done(p, look.sleep(Duration::from_secs(1)));
            if started.elapsed() >= said {
                said *= 2;
                tracing::warn!(
                    s = started.elapsed().as_secs(),
                    being_made = waiting(),
                    shaders = ?p.shaders,
                    "pipeline: a draw or dispatch is still waiting for it"
                );
            }
        }
        look.end();
    }
    let waited = started.elapsed();
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = episode.as_mut() {
        e.waits += 1;
        e.longest = e.longest.max(waited);
        if IN_WAIT.fetch_sub(1, Ordering::Relaxed) == 1 {
            e.ended = Some(Instant::now());
        }
    } else {
        IN_WAIT.fetch_sub(1, Ordering::Relaxed);
    }
    claimed
}

/// Ends the episode if no wait is under way and the last ended a second
/// ago or more: said in a line if it took a second or more.
fn end_episode() {
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_ref() else { return };
    let Some(ended) = e.ended else { return };
    if IN_WAIT.load(Ordering::Relaxed) != 0 || ended.elapsed() < Duration::from_secs(1) {
        return;
    }
    let took = ended.duration_since(e.began);
    if took >= Duration::from_secs(1) {
        tracing::debug!(
            frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
            first_frame = e.frame,
            s = format_args!("{:.1}", took.as_secs_f64()),
            pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
            waits = e.waits,
            longest_s = format_args!("{:.1}", e.longest.as_secs_f64()),
            still_being_made = waiting(),
            "pipelines: title threads waited for pipelines being made"
        );
    } else {
        SHORT[0].fetch_add(1, Ordering::Relaxed);
        SHORT[1].fetch_add(took.as_millis() as u64, Ordering::Relaxed);
    }
    *episode = None;
}

/// Says an episode under way every 30 s (its end is said by
/// [`end_episode`]; in one run it never ended, and no single wait reached
/// the minute that [`wait_for`] warns at): how long so far, the pipelines
/// made meanwhile (by anyone: loaded or compiled), and who is making what.
fn tell_episode() {
    const EVERY: Duration = Duration::from_secs(30);
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_mut() else { return };
    if e.told.unwrap_or(e.began).elapsed() < EVERY {
        return;
    }
    e.told = Some(Instant::now());
    let workers = WORKERS.load(Ordering::Relaxed);
    let busy = BUSY.load(Ordering::Relaxed);
    tracing::debug!(
        s = e.began.elapsed().as_secs(),
        first_frame = e.frame,
        frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
        pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
        made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
        waits_ended = e.waits,
        title_threads_waiting = IN_WAIT.load(Ordering::Relaxed),
        title_threads_making = HERE_NOW.load(Ordering::Relaxed),
        workers_making = busy,
        workers_idle = workers.saturating_sub(busy),
        being_made = waiting(),
        "pipelines: title threads are waiting for pipelines being made (every 30 s while it lasts)"
    );
}

/// Starts, once, the thread that feeds the title's watchdog twice a second
/// while pipelines are queued or being made ([`WAITING`]) or a title thread
/// waits for one, or all the time ([`feeds_always`]) (its heartbeat changes,
/// as when the title advances: the watchdog ends the title after 30 seconds
/// without a change), and ends the wait episodes ([`end_episode`]).
///
/// While the queue is not empty, and not only while a title thread waits
/// in here: at its start the title maps its memory pool for some hundred
/// frames' worth of time without ending a frame, in no call of ours, and
/// that stretch grows with what the workers compile beside it (2.3 s with
/// every pipeline loaded from its blob in one run; with the blobs refused
/// and compiled anew, 88 s in another, and three more were ended by
/// the watchdog 30 s into it with no wait of ours under way).
fn feeder() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("larp-watchdog-feed".into()).spawn(|| {
            let mut fed = false;
            // Feeds in a row with nothing but background pipelines queued ([`WHY_BACKGROUND`]).
            let mut background_alone = 0u64;
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let at = HEARTBEAT.load(Ordering::Relaxed);
                let why = feed_reasons();
                if at == 0 || why != WHY_BACKGROUND {
                    background_alone = 0;
                }
                if at != 0 && why != 0 {
                    // SAFETY: the heartbeat of this build of the title
                    // (`larp_loader::watchdog_heartbeat`), an aligned
                    // 8-byte value in its mapped data; the title only
                    // stores times there and compares them.
                    unsafe { (*(at as *const AtomicU64)).fetch_add(1, Ordering::Relaxed) };
                    FEEDS.fetch_add(1, Ordering::Relaxed);
                    FED_WHY.store(why, Ordering::Relaxed);
                    FED_AT_MS.store(feed_clock_ms(), Ordering::Relaxed);
                    if why & (WHY_WAIT | WHY_PHASES | WHY_ALWAYS | WHY_CARD) == 0 {
                        FEEDS_QUEUE_ALONE.fetch_add(1, Ordering::Relaxed);
                    }
                    if why == WHY_BACKGROUND {
                        FEEDS_BACKGROUND_ALONE.fetch_add(1, Ordering::Relaxed);
                        background_alone += 1;
                        BACKGROUND_ALONE_MOST.fetch_max(background_alone, Ordering::Relaxed);
                        // 60 feeds: the watchdog's own 30 seconds.
                        static SAID: AtomicBool = AtomicBool::new(false);
                        if background_alone == 60 && !SAID.swap(true, Ordering::Relaxed) {
                            tracing::info!(
                                queued = WAITING.load(Ordering::Relaxed),
                                "title's watchdog: fed for 30 s with only background pipelines queued (none needed, no title thread waiting, not at a loading screen): while that lasts the watchdog cannot end a stalled run; said once, the counts are in each crash record and stall report"
                            );
                        }
                    }
                    if !fed {
                        fed = true;
                        if feeds_always() {
                            tracing::info!("title's watchdog: fed for the whole run (GPU-based validation is on)");
                        } else {
                            tracing::info!("title's watchdog: fed while pipelines are being made");
                        }
                    }
                }
                end_episode();
                tell_episode();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "title's watchdog: no thread to feed it");
        }
    });
}

/// Times the watchdog was fed ([`feeder`]).
static FEEDS: AtomicU64 = AtomicU64::new(0);

/// Why the watchdog is fed, as bits ([`feed_reasons`]): a title thread waits
/// for a pipeline; the loading screen's wait; validation; pipelines the
/// loading screen needs are queued; only background pipelines are queued.
const WHY_WAIT: u32 = 1;
const WHY_PHASES: u32 = 2;
const WHY_ALWAYS: u32 = 4;
const WHY_NEEDED: u32 = 8;
const WHY_BACKGROUND: u32 = 16;
/// A title thread has waited for the card for a while ([`card_wait_feeds`]).
const WHY_CARD: u32 = 32;

/// The reasons of the last feed, and when ([`feed_clock_ms`]).
static FED_WHY: AtomicU32 = AtomicU32::new(0);
static FED_AT_MS: AtomicU64 = AtomicU64::new(0);
/// Feeds with nothing but queued pipelines as their reason (no title thread
/// in [`wait_for`], not at the loading screen's wait, no validation); of
/// those, the ones with none needed; and the longest run of the latter.
/// A queue that stands (the background workers held back in the world: one
/// tester's runs ended with 28,672 and 76,502 queued and none being made)
/// keeps the watchdog fed for as long, so a stall of the title in that time
/// is not ended by it. Counted and said, not changed: the reason to feed on
/// the queue is the start ([`feeder`]).
static FEEDS_QUEUE_ALONE: AtomicU64 = AtomicU64::new(0);
static FEEDS_BACKGROUND_ALONE: AtomicU64 = AtomicU64::new(0);
static BACKGROUND_ALONE_MOST: AtomicU64 = AtomicU64::new(0);

/// Milliseconds since the first ask (a clock of this file's own).
fn feed_clock_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Why the feeder feeds now (0: it does not).
fn feed_reasons() -> u32 {
    let mut why = 0;
    if IN_WAIT.load(Ordering::Relaxed) != 0 {
        why |= WHY_WAIT;
    }
    if AT_PHASES.load(Ordering::Relaxed) {
        why |= WHY_PHASES;
    }
    if feeds_always() {
        why |= WHY_ALWAYS;
    }
    if CARD_WAITS.load(Ordering::Relaxed) != 0 {
        why |= WHY_CARD;
    }
    if WAITING.load(Ordering::Relaxed) != 0 {
        why |= if NEEDED.load(Ordering::Relaxed) != 0 { WHY_NEEDED } else { WHY_BACKGROUND };
    }
    why
}

/// [`feed_reasons`]' bits in words.
fn feed_reasons_text(why: u32) -> String {
    let names = [
        (WHY_WAIT, "a title thread waits for a pipeline"),
        (WHY_PHASES, "the loading screen's wait"),
        (WHY_ALWAYS, "validation"),
        (WHY_NEEDED, "needed pipelines are queued"),
        (WHY_BACKGROUND, "only background pipelines are queued"),
        (WHY_CARD, "a long wait for the card"),
    ];
    let said: Vec<&str> = names.iter().filter(|(bit, _)| why & bit != 0).map(|(_, name)| *name).collect();
    if said.is_empty() { "nothing".to_owned() } else { said.join(", ") }
}

/// One line on the title's watchdog for a crash record or a stall report:
/// how often it was fed and why, and what would feed it now. Empty when
/// this build's heartbeat is not known. It takes no lock of the layer's
/// (it runs on a faulting thread): atomic loads and the text.
pub(crate) fn watchdog_note() -> String {
    if HEARTBEAT.load(Ordering::Relaxed) == 0 {
        return String::new();
    }
    let feeds = FEEDS.load(Ordering::Relaxed);
    let last = if feeds == 0 {
        "never fed".to_owned()
    } else {
        format!(
            "last fed {} ms ago ({})",
            feed_clock_ms().saturating_sub(FED_AT_MS.load(Ordering::Relaxed)),
            feed_reasons_text(FED_WHY.load(Ordering::Relaxed))
        )
    };
    format!(
        "title's watchdog: fed {feeds} times, {} of them with nothing but queued pipelines ({} with none needed, the longest such stretch {} s), {last}; now: {} queued ({} needed), {} title threads waiting for a pipeline, would feed for: {}",
        FEEDS_QUEUE_ALONE.load(Ordering::Relaxed),
        FEEDS_BACKGROUND_ALONE.load(Ordering::Relaxed),
        BACKGROUND_ALONE_MOST.load(Ordering::Relaxed) / 2,
        WAITING.load(Ordering::Relaxed),
        NEEDED.load(Ordering::Relaxed),
        IN_WAIT.load(Ordering::Relaxed),
        feed_reasons_text(feed_reasons())
    )
}

/// The waits past the frame's budget ([`wait_lasting`]) go only to work
/// the title asks for once (as first made they did not):
///
/// - Only in the frame a pipeline is first asked for. A program the title
///   runs every frame asks again in the next one and loses one frame's
///   output; one it runs once has no next frame. At world entry in one cold run
///   753 pipelines' lasting work and 562 others
///   were dropped in one frame; "made after drops" showed most of them
///   running every frame (CS_ComputeImposterTransform: 16,294 dispatches
///   dropped over 54 frames), and 15 of the 17 waits were lost, at
///   4 s a frame, until the 60 s the run had were gone.
/// - The pipeline waited for goes to the front of the queue: it waited
///   behind the 1,145 asked for before it, which a 4 s wait cannot outlast.
/// - In place of 60 s per run: waits bank a quarter of the time that
///   passes, up to this, so later once-work (a character baked as it
///   streams in) still finds some, and frames are held for no more than a
///   quarter of any long stretch.
const LASTING_BANK: Duration = Duration::from_secs(8);

/// Puts `p`, asked for and not taken by a worker yet, at the front of the queue.
fn bump(p: &Arc<Pending>) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.queue_state.load(Ordering::Relaxed) == REQUESTED {
        // The entry further back is passed over once a worker has taken it.
        queue.requested.push_front(p.clone());
        URGENT.notify_one();
    }
}

/// A draw or dispatch keeps what it would write when its pipeline is still
/// being made:
///
/// - A graphics pipeline no worker has taken yet is made by the title's
///   thread that waits for it, within the frame's wait ([`wait`]), not
///   behind the queued ones. In one run the workers were
///   at the compute programs a change had made new (1,757 queued), and the
///   decoration bake's first draw (`PS_BakeDecorations`) waited
///   its 500 ms for one of them to come free and was dropped: its pipeline
///   was made 0.8 s after its first bind, the driver's part in 11 ms.
///   Graphics pipelines took a driver at most 2.1 s in those runs
///   (90% under 0.45 s); compute pipelines up to 14 s (90% under 2.6 s),
///   and are left to the workers.
/// - A draw or dispatch whose loss lasts ([`Pending::lasting`]) waits on
///   past the frame's wait ([`wait_lasting`]).
///
/// Takes `p` from the queue for the calling thread to make, if it is queued
/// and no worker has taken it ([`Queue::pop`] passes it over then); whether
/// it did.
fn claim(p: &Pending) -> bool {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let state = p.queue_state.load(Ordering::Relaxed);
    if state != QUEUED && state != REQUESTED {
        return false;
    }
    p.queue_state.store(MAKING, Ordering::Relaxed);
    true
}

/// Makes `p` on this thread ([`claim`]ed): counted as a worker counts it,
/// and the last one made says the queue ran out as a worker would (in one run
/// title threads made the last ones of world entry, and the "all
/// made" line after it never came).
fn make_here(p: &Pending) {
    HERE_NOW.fetch_add(1, Ordering::Relaxed);
    let made = guarded(p, || p.make()).is_some();
    HERE_NOW.fetch_sub(1, Ordering::Relaxed);
    MADE_HERE.fetch_add(u64::from(made), Ordering::Relaxed);
    finished(p);
}

/// Runs `f`, a part of making `p` (its translations, its creation), and catches a panic in
/// it. Uncaught, a worker's panic ended the worker with the pipeline never made, so a wait
/// for it waited on ([`waits_for_all`]: for good), and a title thread's ([`make_here`])
/// unwound into the title's `extern "system"` call. `None` after a panic: `p` stands as one
/// that cannot be made ([`Pending::failed`]).
fn guarded<R>(p: &Pending, f: impl FnOnce() -> R) -> Option<R> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => Some(r),
        Err(payload) => {
            p.failed(&*payload);
            None
        }
    }
}

/// Pipelines whose making panicked ([`guarded`]).
static FAILED: AtomicU64 = AtomicU64::new(0);

/// Pipelines made by the title's threads that waited for them ([`claim`]).
static MADE_HERE: AtomicU64 = AtomicU64::new(0);
/// Title threads making a pipeline now ([`make_here`]), workers making one
/// now, and workers started ([`workers`]).
static HERE_NOW: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);
static WORKERS: AtomicU64 = AtomicU64::new(0);

/// Pipelines being made now, by workers and by title threads.
pub(crate) fn making_now() -> u64 {
    BUSY.load(Ordering::Relaxed) + HERE_NOW.load(Ordering::Relaxed)
}

/// What all of a frame's waits past its budget may take ([`wait_lasting`]).
const LASTING_FRAME: Duration = Duration::from_secs(4);

/// Waits on for `p` after the frame's budget ([`wait`]) when what its draw
/// or dispatch writes would be lost for good: up to [`LASTING_FRAME`] for
/// all of a frame's such waits together, and what is banked
/// ([`LASTING_BANK`]), so no frame is held anywhere near the title's watchdog (about 30 s
/// without its main thread advancing, `larp-loader` `hooks`). A compute
/// pipeline is waited for, not made here: one can take a driver many
/// seconds, and a wait can end.
fn wait_lasting(p: &Arc<Pending>, frame: u64) {
    wait_lasting_within(p, frame, LASTING_FRAME, Duration::ZERO);
}

/// What a frame's depth-only waits until made ([`wait_depth_until_made`]) may take of
/// [`LASTING_FRAME`], and what they leave in [`LASTING_BANK`]: they share the bounds of
/// [`wait_lasting`], but a draw or dispatch whose loss lasts waits only in the frame of its
/// first ask, while a depth-only draw is waited for again in every frame until made. Without
/// the reserve a cold cache's burst of shadow casters emptied the bank, and a once-only
/// draw or dispatch asked for in it found nothing left and was lost for good.
const DEPTH_FRAME: Duration = Duration::from_secs(2);
const DEPTH_BANK_RESERVE: Duration = LASTING_FRAME;

/// [`wait_lasting`] with at most `frame_cap` of the frame's [`LASTING_FRAME`] spent in all,
/// and only what the bank holds above `reserve`.
fn wait_lasting_within(p: &Arc<Pending>, frame: u64, frame_cap: Duration, reserve: Duration) {
    let _zone = larp_tracy::zone!("pipeline: wait past the frame's budget");
    /// The frame `frame_spent` is of; what was taken of it; what is
    /// banked ([`LASTING_BANK`]) and when that was last counted.
    struct Spent {
        frame: u64,
        frame_spent: Duration,
        bank: Option<(Duration, Instant)>,
    }
    static SPENT: Mutex<Spent> = Mutex::new(Spent {
        frame: u64::MAX,
        frame_spent: Duration::ZERO,
        bank: None,
    });
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame != frame {
            (spent.frame, spent.frame_spent) = (frame, Duration::ZERO);
        }
        let now = Instant::now();
        let (banked, at) = spent.bank.unwrap_or((LASTING_BANK, now));
        let room = (banked + now.duration_since(at) / 4).min(LASTING_BANK);
        spent.bank = Some((room, now));
        let left = bounded_left(spent.frame_spent, room, frame_cap.min(LASTING_FRAME), reserve);
        spent.frame_spent += left;
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = banked.saturating_sub(left);
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    // A depth-only one is not made here either: a mesh one took a tester's
    // driver over 3 minutes, past the title's watchdog.
    if !p.computes() && !p.depth_only() && claim(p) {
        make_here(p);
    } else {
        bump(p);
        until_made(p, left);
    }
    let waited = started.elapsed().min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame == frame {
            spent.frame_spent = spent.frame_spent.saturating_sub(left - waited);
        }
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = (*banked + (left - waited)).min(LASTING_BANK);
        }
    }
    let kept = p.made.get().is_some();
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::debug!(
            frame,
            ms = waited.as_millis() as u64,
            kept,
            "pipeline: a draw or dispatch whose loss would last waited for it past the frame's budget (the first)"
        );
    });
    KEPT[usize::from(!kept)].fetch_add(1, Ordering::Relaxed);
    KEPT_MS.fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
}

/// What a wait past the frame's budget may take ([`wait_lasting_within`]): what is left of
/// `frame_cap` after `frame_spent`, and no more than the bank's `room` above `reserve`.
fn bounded_left(frame_spent: Duration, room: Duration, frame_cap: Duration, reserve: Duration) -> Duration {
    frame_cap.saturating_sub(frame_spent).min(room.saturating_sub(reserve))
}

/// Waits past the frames' budgets ([`wait_lasting`]) that ended with the
/// pipeline made, and those that did not; and their milliseconds.
static KEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static KEPT_MS: AtomicU64 = AtomicU64::new(0);

/// Waits until `p` is made or `left` has passed.
fn until_made(p: &Pending, left: Duration) {
    let started = Instant::now();
    let mut look = makerlook::Look::new();
    while p.made.get().is_none() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        look.find(|| maker_of(p));
        sleep_until_done(p, look.sleep(rest));
    }
    look.end();
}

/// Sleeps until a worker has made a pipeline, at most `most`; not at all if `p` is made.
fn sleep_until_done(p: &Pending, most: Duration) {
    let (lock, done) = &DONE;
    let held = lock.lock().unwrap_or_else(|e| e.into_inner());
    if p.made.get().is_none() {
        drop(done.wait_timeout(held, most).unwrap_or_else(|e| e.into_inner()));
    }
}

/// The handle of the worker that makes `p` now, if one does ([`makerlook`]).
fn maker_of(p: &Pending) -> Option<usize> {
    let held = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    held.iter().find(|(q, handle)| std::ptr::eq(Arc::as_ptr(q), p) && *handle != 0).map(|&(_, handle)| handle)
}

/// The key of the quad mask variant of the pipeline with `key`.
fn quad_key(key: &str) -> String {
    blake3::hash(format!("{key} quad mask").as_bytes()).to_hex()[..32].to_owned()
}

/// Title pipelines by key: the title's creation of one the list named
/// gets the one queued or made already, and so does a second creation of
/// the same.
static SHARED: Mutex<Option<HashMap<String, Arc<Pending>>>> = Mutex::new(None);

/// The one pipeline with `p`'s key.
pub(crate) fn shared(p: Pending) -> Arc<Pending> {
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    shared
        .get_or_insert_with(HashMap::new)
        .entry(p.key.clone())
        .or_insert_with(|| {
            if p.rank.is_some() {
                DRAWN_FOUND.fetch_add(1, Ordering::Relaxed);
            }
            if rules_read() != 0 {
                note_likely(&p);
            }
            Arc::new(p)
        })
        .clone()
}

/// Hands `p` to the workers unless it is queued or made, or one of its
/// shaders is skipped (`LARP_SKIP_PIPELINES`), or its blob is known to be
/// on disk ([`leave_out`]).
fn queue(p: &Arc<Pending>) {
    // One made and released already has its blob: its first draw makes it.
    if p.warmed.load(Ordering::Relaxed) {
        return;
    }
    if super::skipped_shader(&p.shaders).is_some() || p.shaders.is_empty() {
        return;
    }
    // (not waiting for the names to be read: this can be a title thread)
    if super::names::if_ready().is_some_and(|names| leave_out(p, names)) {
        return;
    }
    // `LARP_PIPELINE_LIST_USED=1`: one the workers would never make unasked stays out of
    // the queue; a draw's ask queues it ([`list_used`]).
    if never_made_here() && !p.computes() && class_of(p) >= C_BACKGROUND {
        LEFT_UNUSED[1].fetch_add(1, Ordering::Relaxed);
        return;
    }
    // The launcher's count ([`count`]): counted once, not made.
    if COUNTING.load(Ordering::Relaxed) {
        if p.queue_state.swap(QUEUED, Ordering::Relaxed) == NOT_QUEUED {
            TO_MAKE.fetch_add(1, Ordering::Relaxed);
        }
        return;
    }
    start(p, QUEUED);
}

/// Whether `p` would only be made for its blob, and so passed over if its
/// blob is on disk (`Pending::make`'s `warming`): a graphics/mesh pipeline (or
/// an undispatched background compute pipeline when not every compute is
/// kept, [`keep_all_computes`]) nothing has asked for that is not one of the
/// drawn list's to keep (or keeping has stopped). With every compute kept, an
/// undispatched one is queued as background work, not left out: left out at
/// a second start (blob on disk), its first dispatch made it on the draw path
/// from its blob, 5.0, 6.9 and 7.0 s freezes in a tester's build 15b log
/// (12-08 20:59, RTX 4070 Ti).
fn for_blob_only(p: &Pending) -> bool {
    !p.keeps_compute()
        && p.asked.load(Ordering::Relaxed) == u64::MAX
        && (p.rank.is_none()
            || KEEP_FULL.load(Ordering::Relaxed)
            || (KEEP_FLOOR.load(Ordering::Relaxed) && p.rank.is_some_and(|rank| rank >= keep_top())))
}

/// Leaves `p` out of the queue if it would only be made for its blob and
/// its blob is known to be on disk (`super::names`): it stands as one made
/// and released at the start ([`Pending::warmed`]), its first draw makes it
/// from its blob. Not translated, hashed nor counted in the loading
/// screen's wait and its ring. Whether it was left out.
fn leave_out(p: &Arc<Pending>, names: &super::names::Names) -> bool {
    if !for_blob_only(p) || !names.known_on_disk(&p.key) {
        return false;
    }
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.queue_state.load(Ordering::Relaxed) != NOT_QUEUED
        || p.asked.load(Ordering::Relaxed) != u64::MAX
        || p.made.get().is_some()
    {
        return false;
    }
    p.warmed.store(true, Ordering::Relaxed);
    p.flags.fetch_or(KNOWN, Ordering::Relaxed);
    super::names::LEFT_OUT.fetch_add(1, Ordering::Relaxed);
    true
}

/// A worker took `p`, queued before the names were read ([`leave_out`]):
/// released at once, not made, if it would only be made for its blob and
/// that is known to be on disk (waits for the names to be read). Whether it
/// was released.
fn release_known(p: &Arc<Pending>) -> bool {
    if !for_blob_only(p) {
        return false;
    }
    let Some(names) = super::names::ready() else { return false };
    if !names.known_on_disk(&p.key) {
        return false;
    }
    let released = {
        let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let asked = p.asked.load(Ordering::Relaxed) != u64::MAX;
        if !asked {
            p.warmed.store(true, Ordering::Relaxed);
            p.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
            p.flags.fetch_or(KNOWN, Ordering::Relaxed);
        }
        !asked
    };
    if released {
        super::names::LEFT_OUT.fetch_add(1, Ordering::Relaxed);
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
    released
}

/// The target sets whose pipelines' quad mask variants are made ahead: those
/// of the pipelines the list's file names a variant of (`listed`), and those
/// a draw asked a variant of in this run ([`variants_of_set`]).
static VARIANT_SETS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// `LARP_QUAD_VARIANTS_AHEAD=0`: the variants of a target set first asked
/// for in this run are not made ahead ([`variants_of_set`]); only those a
/// draw asks for are, and the next start compiles the rest.
fn variants_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_QUAD_VARIANTS_AHEAD").is_ok_and(|v| matches!(v.trim(), "0" | "off"));
        if !on {
            tracing::info!("LARP_QUAD_VARIANTS_AHEAD=0: quad mask variants are made ahead only for the list's target sets");
        }
        on
    })
}

/// `LARP_PIPELINE_VARIANTS_EXACT` (on by default; `=0` or `=off` disables):
/// quad mask variants are queued at the start only for the pipelines a draw of
/// an earlier run asked a variant of (`super::created::quads`) and for those
/// whose variant is in the drawn list or seed ([`drawn_variant`]), not for
/// every pipeline that draws to the same targets as one of them ([`listed`]).
fn variants_exact() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_default_on(std::env::var("LARP_PIPELINE_VARIANTS_EXACT").ok().as_deref());
        tracing::info!(
            on,
            "LARP_PIPELINE_VARIANTS_EXACT: quad mask variants are queued at the start only for asked/drawn variants, \
             not by target set (default on; =0 to queue by target set)"
        );
        on
    })
}

/// Whether a listed pipeline's quad mask variant is queued with it at the
/// start ([`listed`]): if it draws to a target set a variant was drawn
/// with (`in_listed_set`), or, with `exact` ([`variants_exact`]), only if a
/// draw asked for the variant of this very pipeline (`asked_of_it`).
fn variant_listed(exact: bool, asked_of_it: bool, in_listed_set: bool) -> bool {
    if exact { asked_of_it } else { in_listed_set }
}

/// Whether `p`'s quad mask variant is in the drawn list ([`drawn_rank`]):
/// queued with it, made first and kept, whatever its target set. In one
/// warm run such a variant (885th of the drawn list, drawn in 741 frames of
/// 2 runs) was never queued, and its first draw waited 1,029 ms for its
/// creation from its blob.
fn drawn_variant(p: &Pending) -> bool {
    p.base.is_none()
        && p.graphics.is_some()
        && (drawn_rank(&quad_key(&p.key)).is_some()
            // With the `drawn` rule, at any place of the list ([`LIKELY_DRAWN`]).
            || (rules_read() & LIKELY_DRAWN != 0 && drawn_any(&quad_key(&p.key))))
}

/// Whether `p`'s quad mask variant is made ahead ([`VARIANT_SETS`]).
fn variant_ahead(p: &Pending) -> bool {
    if p.base.is_some() || p.computes() || !variants_ahead() {
        return false;
    }
    let Some(g) = p.graphics.as_deref() else { return false };
    let sets = VARIANT_SETS.lock().unwrap_or_else(|e| e.into_inner());
    sets.as_ref().is_some_and(|sets| !sets.is_empty() && sets.contains(&g.target_set()))
}

/// A draw asked for the quad mask variant of `base`. If no variant of its
/// target set was asked for before (in this run, or in an earlier one by
/// the list's file), the variants of every pipeline the title created with
/// that set are queued, on a thread of their own, and made for their
/// blobs, as the next start queues them ([`listed`]); so are those of the
/// pipelines it creates with the set from now on ([`created`]).
///
/// Without it the first start made only the variants draws asked for, and
/// the second one queued all the others the list named and compiled them
/// on its loading screen: on a tester's laptop 8,151 compiles in the 7.4
/// minutes the second start held its menu (7,051 quad mask variants listed).
fn variants_of_set(base: &Arc<Pending>) {
    if super::blobs::dir().is_none() {
        return;
    }
    // Only the variants draws ask for are made ([`variants_exact`]): no
    // target set's are made ahead, in this run or the next.
    if variants_exact() {
        return;
    }
    let Some(set) = base.graphics.as_deref().map(GraphicsState::target_set) else { return };
    let new = VARIANT_SETS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(set.clone());
    if !new {
        return;
    }
    let spawned = super::worker_builder().name("larp-pipelines-variants".into()).spawn(move || {
        let began = Instant::now();
        let all: Vec<Arc<Pending>> =
            SHARED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|m| m.values().cloned().collect()).unwrap_or_default();
        let bases: Vec<&Arc<Pending>> = all
            .iter()
            .filter(|p| p.base.is_none() && !p.computes())
            .filter(|p| p.graphics.as_deref().is_some_and(|g| g.target_set() == set))
            .collect();
        let waiting = WAITING.load(Ordering::Relaxed);
        if !variants_ahead() {
            tracing::info!(
                target_set = %set,
                pipelines = bases.len(),
                "quad mask variants: a draw asked for the first of a target set no earlier start listed (LARP_QUAD_VARIANTS_AHEAD=0: the variants of the pipelines created with it are not queued; the next start compiles them)"
            );
            return;
        }
        let leave_unused = never_made_here();
        for p in &bases {
            // (`LARP_PIPELINE_LIST_USED=1`: never made unasked unless the drawn list has it)
            if leave_unused && drawn_rank(&quad_key(&p.key)).is_none() {
                LEFT_UNUSED[2].fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let variant = shared(Pending::quad_of(p));
            variant.origin.fetch_or(FROM_SET, Ordering::Relaxed);
            queue(&variant);
        }
        tracing::info!(
            target_set = %set,
            pipelines = bases.len(),
            queued = WAITING.load(Ordering::Relaxed).saturating_sub(waiting),
            ms = began.elapsed().as_millis() as u64,
            "quad mask variants: a draw asked for the first of a target set no earlier start listed; the variants \
             of the pipelines created with it are queued, made for their blobs (the next start has them)"
        );
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "quad mask variants: no thread to queue those of a new target set");
    }
}

/// At the title's creation of a pipeline: the one with its key, queued for
/// the workers. The first creation starts the listed ones ([`listed`]).
pub(crate) fn created(p: Pending) -> Arc<Pending> {
    LISTED.call_once(listed);
    CREATED[usize::from(p.computes())].fetch_add(1, Ordering::Relaxed);
    let p = shared(p);
    p.origin.fetch_or(FROM_TITLE, Ordering::Relaxed);
    note_order(&p, ORDER_TITLE);
    queue(&p);
    // Its quad mask variant, if its target set's are made ahead or the
    // drawn list has it (only the drawn list's with `LARP_PIPELINE_LIST_USED=1`).
    if (variant_ahead(&p) && !never_made_here()) || drawn_variant(&p) {
        let variant = shared(Pending::quad_of(&p));
        variant.origin.fetch_or(FROM_SET, Ordering::Relaxed);
        queue(&variant);
    }
    p
}

/// Queues every pipeline the list of earlier runs names
/// (`super::created`), on a thread of its own ([`LISTING`] meanwhile). The
/// title creates its first pipelines in its first seconds, before its
/// menu; from then the workers have the whole set, the second batch
/// included, which the title itself creates only when its world loads.
///
/// With each listed pipeline the quad mask variant ([`Pending::quad_of`])
/// if it draws to a target set a variant was drawn with. The title sets a
/// quad sample mask for the fading draws of its G-buffer draw lists, LOD
/// cross-fades and entity alpha, and one title pipeline serves its masked
/// and unmasked draws:
/// which pipelines fade is said only at the draw, but a creation
/// says what it draws to. In one run 382 of the 451 pipelines with a
/// variant drew to the two six-target sets, which 6,924 of the listed
/// creations do.
fn listed() {
    LISTING.store(true, Ordering::Relaxed);
    super::blobs::say_times("the start");
    let _ = KEEP_BASE.set((Instant::now(), memory()));
    if keep_mode() == Keep::Off {
        tracing::info!("pipelines: none kept with nothing asking, no drawn list recorded (LARP_KEEP_DRAWN=0)");
    } else {
        let (drawn, most_runs) = if records() { super::drawn::size() } else { (0, 0) };
        tracing::info!(
            mode = ?keep_mode(),
            drawn_list = drawn,
            most_runs,
            at_most = keep_max(),
            cap_mb = mb(keep_cap()),
            floor_mb = mb(keep_floor()),
            commit_floor_mb = mb(keep_commit_floor()),
            "pipelines: the drawn list's most drawn are made first and kept with nothing asking (LARP_KEEP_DRAWN=0: \
             none), at most LARP_KEEP_DRAWN_MAX of them, while their blobs come to less than LARP_KEEP_DRAWN_MB and \
             the PC's available memory stays over LARP_KEEP_DRAWN_FREE_MB (and its commit headroom over \
             LARP_KEEP_DRAWN_COMMIT_MB, 0: not looked at)"
        );
    }
    let spawned = super::worker_builder().name("larp-pipelines-listed".into()).spawn(|| {
        let began = Instant::now();
        // The blobs' names of earlier runs first: the listed ones whose blob
        // is on disk are left out of the queue ([`leave_out`]); the workers
        // wait for them.
        let _ = super::names::ready();
        // (the file read once and its records decoded one at a time, twice: the decoded
        // records are not all held while the queued ones are made)
        let bytes = super::created::list_bytes();
        let containers = super::created::containers();
        let with_variant = super::created::quads();
        let mut target_sets: HashSet<String> = HashSet::new();
        super::created::visit_listed(&bytes, |listed| {
            if with_variant.contains(&listed.key())
                && let Some(g) = listed.graphics()
            {
                target_sets.insert(g.target_set());
            }
        });
        // (not with [`variants_exact`]: no target set's variants are made
        // ahead then, for the listed ones below nor for the title's
        // creations, [`variant_ahead`])
        if !variants_exact() {
            VARIANT_SETS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert_with(HashSet::new)
                .extend(target_sets.iter().cloned());
        }
        let [mut queued, mut variants, mut without_shader, mut drawn_variants] = [0u64; 4];
        let leave_unused = never_made_here();
        super::created::visit_listed(&bytes, |listed| {
            let shaders: Option<Vec<Arc<Shader>>> = listed
                .shaders
                .iter()
                .map(|(stage, hash)| containers.get(hash).map(|container| super::shader(stage, container)))
                .collect();
            let Some(shaders) = shaders else {
                without_shader += 1;
                return;
            };
            let graphics = listed.graphics();
            let variant = graphics.as_ref().is_some_and(|g| target_sets.contains(&g.target_set()));
            let p = shared(Pending::new(shaders, graphics));
            // (`LARP_PIPELINE_LIST_USED=1`: a graphics/mesh one of a background class, whose quad
            // mask variant is not in the drawn list either, is let go: the title's creation of it
            // sets it up again; a likely one, `LARP_PIPELINE_LIKELY`, is kept)
            if leave_unused && !p.computes() && class_of(&p) >= C_BACKGROUND && drawn_rank(&quad_key(&p.key)).is_none() {
                let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
                if Arc::strong_count(&p) == 2 && p.origin.load(Ordering::Relaxed) == 0 {
                    if let Some(m) = shared.as_mut() {
                        m.remove(&p.key);
                    }
                }
                LEFT_UNUSED[0].fetch_add(1, Ordering::Relaxed);
                return;
            }
            let variant = variant_listed(variants_exact(), variants_exact() && with_variant.contains(&p.key), variant);
            p.origin.fetch_or(FROM_LIST, Ordering::Relaxed);
            note_order(&p, ORDER_LIST);
            queue(&p);
            queued += 1;
            let drawn = !variant && drawn_variant(&p);
            drawn_variants += u64::from(drawn);
            if variant || drawn {
                let v = shared(Pending::quad_of(&p));
                v.origin.fetch_or(FROM_LIST, Ordering::Relaxed);
                queue(&v);
                variants += 1;
            }
        });
        drop(bytes);
        tracing::info!(
            listed = queued + without_shader,
            queued,
            left_out_blob_known_on_disk = super::names::LEFT_OUT.load(Ordering::Relaxed),
            of_the_drawn_list = DRAWN_FOUND.load(Ordering::Relaxed),
            quad_mask_variants = variants,
            of_them_drawn_with_no_target_set_listed = drawn_variants,
            their_target_sets = target_sets.len(),
            without_a_stored_shader = without_shader,
            not_set_up_never_made_unasked = LEFT_UNUSED[0].load(Ordering::Relaxed),
            ms = began.elapsed().as_millis() as u64,
            "pipelines: those of the title's creations in earlier runs are queued"
        );
        // Every listed pipeline of the drawn list is seen now: those listed
        // before the last of them are judged again (`LARP_PIPELINE_LIKELY`,
        // `LARP_PIPELINE_FILL_FIRST`).
        if rules_read() != 0 {
            promote_likely("the listed ones are queued");
        }
        LISTING.store(false, Ordering::Relaxed);
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread to queue the listed ones");
        LISTING.store(false, Ordering::Relaxed);
    }
}

/// Whether [`listed`] is queueing the listed pipelines (the queue can stand
/// empty for a moment while it does).
static LISTING: AtomicBool = AtomicBool::new(false);

/// [`listed`] once: at the title's first creation ([`created`]), or by the
/// launcher's shader compile ([`prepare`], [`count`]).
static LISTED: std::sync::Once = std::sync::Once::new();

/// The launcher's shader compile (`prepare-shaders`, [`prepare`]): no title
/// runs in this process. [`COUNTING`]: the listed ones are only counted
/// ([`count`]), none is made.
static PREPARING: AtomicBool = AtomicBool::new(false);
static COUNTING: AtomicBool = AtomicBool::new(false);
/// The listed pipelines [`count`] found to make (not left out).
static TO_MAKE: AtomicU64 = AtomicU64::new(0);

/// What [`prepare`] did.
#[derive(Clone, Copy, Debug, Default)]
pub struct Prepared {
    /// Pipelines queued and made (compiled, created from a blob, or passed
    /// over with their blob on disk), of those queued.
    pub made: u64,
    pub of: u64,
    /// Compiled by the driver (no blob on disk, a damaged one, one refused).
    pub compiled: u64,
    /// Passed over: their blob was on disk under a name no start recorded.
    pub passed_over: u64,
    /// Left out: their blob is known on disk (the names of earlier starts).
    pub left_out: u64,
    /// The driver could not make them (the game cannot either).
    pub failed: u64,
    /// Blobs still in the writer's queue at the end (lost, made again).
    pub not_written: u64,
    /// Ended by `stop` before all were made.
    pub stopped: bool,
}

/// No title runs: every pipeline is made only for its blob ([`for_blob_only`]:
/// computes too, [`Pending::keeps_compute`]; none of the drawn list kept,
/// [`KEEP_FULL`]), the workers at normal priority ([`AT_PHASES`]), and the
/// host device made (the names' identity reads it, the workers' count too).
fn begin_prepare() {
    PREPARING.store(true, Ordering::Relaxed);
    KEEP_FULL.store(true, Ordering::Relaxed);
    AT_PHASES.store(true, Ordering::Relaxed);
    let _ = crate::host::host();
}

/// The launcher's shader compile (`mangrove-game.exe prepare-shaders`): every
/// pipeline the records of earlier runs name goes the way the game's start
/// takes it ([`listed`]): queued unless its blob is known on disk
/// ([`leave_out`]), then translated and made by the driver for its blob
/// ([`Pending::make`]), which the writer puts on disk with its name for the
/// next start. The game's workers ([`worker_count`]). `progress(made, of)`
/// about four times a second; `stop()` true ends it early: the workers take
/// no more, what is written stays (the next run goes on from there).
pub fn prepare(stop: &dyn Fn() -> bool, progress: &mut dyn FnMut(u64, u64)) -> Prepared {
    begin_prepare();
    LISTED.call_once(listed);
    let mut stopped = false;
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let made = FINISHED.load(Ordering::Relaxed);
        let waiting = WAITING.load(Ordering::Relaxed);
        progress(made, made + waiting);
        if !LISTING.load(Ordering::Relaxed) && waiting == 0 {
            break;
        }
        if stop() {
            stopped = true;
            break;
        }
    }
    let made = FINISHED.load(Ordering::Relaxed);
    let of = made + WAITING.load(Ordering::Relaxed);
    if stopped {
        // Those being made finish (a driver's compile is not given up).
        stop_workers();
        let began = Instant::now();
        while BUSY.load(Ordering::Relaxed) > 0 && began.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    // Every blob made on disk before the end (which waits 15 s at most).
    let began = Instant::now();
    while super::blobs::writer_counts()[2] > 0 && began.elapsed() < Duration::from_secs(180) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let not_written = super::blobs::writer_counts()[2];
    super::blobs::end();
    super::blobs::save_created();
    Prepared {
        made,
        of,
        compiled: COMPILED.iter().map(|c| c.load(Ordering::Relaxed)).sum(),
        passed_over: super::blobs::PASSED_OVER.load(Ordering::Relaxed),
        left_out: super::names::LEFT_OUT.load(Ordering::Relaxed),
        failed: FAILED.load(Ordering::Relaxed),
        not_written,
        stopped,
    }
}

/// What [`prepare`] would make, nothing made: the listed pipelines that are
/// not left out with their blob known on disk, and those left out.
pub fn count() -> (u64, u64) {
    COUNTING.store(true, Ordering::Relaxed);
    begin_prepare();
    LISTED.call_once(listed);
    while LISTING.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(20));
    }
    (TO_MAKE.load(Ordering::Relaxed), super::names::LEFT_OUT.load(Ordering::Relaxed))
}

/// Whether the title stands in [`wait_until_all_made`]: its watchdog is
/// fed meanwhile ([`feeder`]) and the workers run at normal priority
/// ([`workers`]).
static AT_PHASES: AtomicBool = AtomicBool::new(false);

/// When the title's wait in [`wait_until_all_made`] began, while it lasts.
static WAIT_BEGAN: Mutex<Option<Instant>> = Mutex::new(None);

/// How long the title waits on its loading screen before the window's
/// caption says how much is made ([`loading_note`]): a warm start's wait
/// is over at once, the first start after a change of the translation
/// waits minutes.
const NOTED_FROM: Duration = Duration::from_secs(10);

/// The loading screen's wait ends with this many pipelines or fewer still
/// queued or being made, once none has been made for [`STILL_FOR`]: the
/// last few are the slowest compiles (ld1 and ld3: 2 left for 67 s and
/// 50 s of the wait), made on by the workers at normal priority; a draw
/// that asks for one first waits for it, as for any pipeline being made
/// (said in a line). `LARP_WAIT_ALL_PIPELINES=1`: the wait lasts until
/// every one is made.
///
/// ld4 (every shader translated again): the wait ended at 73 s with 8
/// left. All 8 were graphics pipelines (4 of them quad mask variants)
/// with one of two pixel programs, 134379ec4e54d218 and cbe258e224519eac.
/// Each is a 22 KB container whose translation took 81 s in the
/// translator (130 KB of host code), and the quad mask variants another
/// 39 s and 2 s. None of the 8 is on the drawn list, and no draw asked
/// for one in the 93 s of the world that followed.
const STRAGGLERS: u64 = 8;
const STILL_FOR: Duration = Duration::from_secs(3);

fn waits_for_stragglers() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_WAIT_ALL_PIPELINES").is_ok_and(|v| v.trim() == "1"))
}

/// Returns when no pipeline is queued or being made: called on the
/// title's thread where the title itself waits for all its pipeline jobs,
/// at the end of the routine that builds its render phases
/// (`frame_render_phases_create`), on its loading screen after the start
/// is pressed. That routine's constructors create the
/// title's second batch, some 23,500 pipelines, and then wait with no
/// limit for the console's compiles; here a creation returns at once, so
/// that wait is over at once and the world started 23 s later with the
/// batch still being made.
///
/// The title's menus run while the workers make the queue, below the
/// title's threads; here the workers go to normal priority until it is
/// empty ([`workers`]). In a warm start the queue is empty by then (9 s
/// from the first creation) and this returns at once. After a change of
/// the translation every shader is translated again and the title waits
/// here (one run, ld1: 48,009 of 101,026 left when the start was pressed,
/// 157 s here), with no panel of ours: a line every 10 s, and the share
/// made in the window's caption from [`NOTED_FROM`] on. The last few
/// pipelines are the slowest compiles by far (ld1, ld3: the last 2 took 67
/// and 50 s of the wait), so the wait ends with [`STRAGGLERS`] or fewer
/// left once none has been made for [`STILL_FOR`]; the workers make those
/// on at normal priority, each said in a line, and a draw that asks for one
/// first waits for it as for any pipeline being made.
///
/// The thread that waits is `title-main`, and the loading screen's
/// pictures are its work: the title's other threads go on presenting at
/// 60 fps (9,435 frames in those 157 s), but the picture on screen when
/// the wait began stays some 4 s, fades out and the screen stays black
/// until the wait ends, when the slideshow goes on and the world loads in
/// 7 s. So while the title waits the present shows the picture of the
/// wait's first present in place of the title's, still, with a small
/// progress ring at the bottom right, and fades it out over the title's
/// slideshow when the wait ends ([`crate::loading`]). (The routine is a step of the title's session start, a task-graph
/// node: `0x1421B8EB0`, added by `0x145B465D0` with hash `0x8512CC92`,
/// calls `0x145B6D3F0(2)`, which ends in this routine. The step always
/// returns true and the title's step runner, `0x14258DB70`, drops what a
/// step returns, so a step cannot answer "not yet, again next frame": the
/// wait cannot be moved into the title's own loop that way. A wait that
/// keeps the slideshow going needs a place the title polls each frame on
/// its loading screen; none is known yet, hence [`crate::loading`].)
pub fn wait_until_all_made() {
    let began = Instant::now();
    let waiting = WAITING.load(Ordering::Relaxed);
    let finished = FINISHED.load(Ordering::Relaxed);
    let (frame, presented) = (crate::frame::current(), crate::queue::presented());
    feeder();
    *WAIT_BEGAN.lock().unwrap_or_else(|e| e.into_inner()) = Some(began);
    AT_PHASES.store(true, Ordering::Relaxed);
    let needed_only = waits_for_needed_only();
    // The title's second batch is created by now: every pipeline it created
    // with a shader of the drawn list's is judged with all of them known
    // (`LARP_PIPELINE_LIKELY`, `LARP_PIPELINE_FILL_FIRST`), before what is
    // left is counted.
    if rules_read() != 0 {
        promote_likely("the loading screen's wait begins");
    }
    let left_now = || if needed_only { NEEDED.load(Ordering::Relaxed) } else { WAITING.load(Ordering::Relaxed) };
    let busy = || left_now() > 0 || LISTING.load(Ordering::Relaxed);
    let held = busy();
    if held {
        crate::loading::hold();
        tracing::info!(
            queued = waiting,
            made_so_far = finished,
            frame,
            thread = %this_thread(),
            "pipelines: the title builds its render phases and waits on its loading screen until every queued \
             pipeline is made (the workers at normal priority)"
        );
    }
    let mut said = Duration::from_secs(10);
    // The last pipeline made, and since when none was ([`STRAGGLERS`]).
    let (mut made_last, mut still_since) = (FINISHED.load(Ordering::Relaxed), Instant::now());
    let mut left_behind = 0u64;
    while busy() {
        std::thread::sleep(Duration::from_millis(50));
        let made_now = FINISHED.load(Ordering::Relaxed);
        if made_now != made_last {
            (made_last, still_since) = (made_now, Instant::now());
        }
        let left = left_now();
        if !waits_for_stragglers()
            && left <= STRAGGLERS
            && !LISTING.load(Ordering::Relaxed)
            && still_since.elapsed() >= STILL_FOR
        {
            left_behind = leave_behind(left);
            break;
        }
        if began.elapsed() >= said {
            said += Duration::from_secs(10);
            tracing::info!(
                s = began.elapsed().as_secs(),
                made = FINISHED.load(Ordering::Relaxed).saturating_sub(finished),
                left = WAITING.load(Ordering::Relaxed),
                needed_left = NEEDED.load(Ordering::Relaxed),
                frames_begun = crate::frame::current().saturating_sub(frame),
                presented = crate::queue::presented().saturating_sub(presented),
                "pipelines: the title still waits on its loading screen (every 10 s while it does)"
            );
        }
    }
    if held {
        crate::loading::release();
    }
    AT_PHASES.store(false, Ordering::Relaxed);
    *WAIT_BEGAN.lock().unwrap_or_else(|e| e.into_inner()) = None;
    tracing::info!(
        queued_at_its_start = waiting,
        made_meanwhile = FINISHED.load(Ordering::Relaxed).saturating_sub(finished),
        ms = began.elapsed().as_millis() as u64,
        frames_begun_meanwhile = crate::frame::current().saturating_sub(frame),
        presented_meanwhile = crate::queue::presented().saturating_sub(presented),
        left_being_made = left_behind,
        needed_only,
        queued_left_for_the_background = WAITING.load(Ordering::Relaxed),
        thread = %this_thread(),
        "pipelines: the title's render phases are built, it waited on its loading screen until every queued \
         pipeline was made (or a few slow ones were left: left_being_made)"
    );
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        say_kept(FINISHED.load(Ordering::Relaxed));
        super::blobs::say_times("the loading screen's wait's end");
    });
    if !IN_WORLD.swap(true, Ordering::Relaxed) {
        probe();
        prewarm();
        heapcap::start();
    }
}

/// The loading screen's wait ends with `left` pipelines still queued or
/// being made ([`STRAGGLERS`]): those the workers hold are marked
/// ([`LEFT_BEHIND`]) and said, each in a line. Returns how many were
/// marked.
fn leave_behind(left: u64) -> u64 {
    let held: Vec<Arc<Pending>> = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(p, _)| p.clone()).collect();
    let mut marked = 0;
    for p in &held {
        // Counted on first, so that a make ending meanwhile never counts
        // off more than was counted on ([`MakeEnds`]).
        LEFT.fetch_add(1, Ordering::AcqRel);
        let flags = p.flags.fetch_or(LEFT_BEHIND, Ordering::AcqRel);
        if flags & LEFT_BEHIND != 0 {
            LEFT.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        if flags & MAKE_ENDED != 0 {
            if p.flags.fetch_or(LEFT_COUNTED, Ordering::AcqRel) & LEFT_COUNTED == 0 {
                LEFT.fetch_sub(1, Ordering::AcqRel);
            }
            continue;
        }
        marked += 1;
        tracing::info!(
            key = %p.key,
            kind = p.kind(),
            taken_s_ago = p.taken.get().map_or(0, |t| t.elapsed().as_secs()),
            drawn_list_rank_runs_frames = ?super::drawn::entry_of(&p.key),
            asked_at_frame = ?p.asked_at(),
            shaders = %p.described(),
            "pipeline: left being made as the loading screen's wait ends (the workers make it on below the title's threads, raised for a draw that asks; LARP_PIPELINE_LEFT_NORMAL=1: at normal priority)"
        );
    }
    tracing::info!(
        left,
        held_by_workers = held.len(),
        marked,
        still_s = STILL_FOR.as_secs(),
        "pipelines: the loading screen's wait ends with a few slow ones left, none made for a while"
    );
    marked
}

/// What the window's caption adds (`crate::host`) while the title has
/// waited on its loading screen for [`NOTED_FROM`] or more: the share of
/// the pipelines queued since the start that is made. Empty otherwise.
pub(crate) fn loading_note() -> String {
    if !AT_PHASES.load(Ordering::Relaxed) {
        return String::new();
    }
    let began = *WAIT_BEGAN.lock().unwrap_or_else(|e| e.into_inner());
    if began.is_none_or(|b| b.elapsed() < NOTED_FROM) {
        return String::new();
    }
    format!(" | preparing shaders {}%", (made_share() * 100.0).floor() as u32)
}

/// The share of the pipelines queued since the start that is made, 0 to 1:
/// what the caption ([`loading_note`]) and the loading screen's progress
/// (`crate::loading`) show. With [`progress_of_needed`], the share of the
/// needed ones instead ([`needed_share`]).
pub(crate) fn made_share() -> f32 {
    if progress_of_needed() {
        let left = NEEDED.load(Ordering::Relaxed);
        return needed_share(left, NEEDED_MOST.fetch_max(left, Ordering::Relaxed).max(left));
    }
    let made = FINISHED.load(Ordering::Relaxed);
    let of = made + WAITING.load(Ordering::Relaxed);
    if of == 0 { 1.0 } else { (made as f64 / of as f64) as f32 }
}

/// `LARP_PIPELINE_PROGRESS_NEEDED` (on by default when needed-only wait is on;
/// `=0` or `=off` disables): the loading screen's progress and the caption show
/// the share made of the needed pipelines ([`NEEDED`]), not of all queued.
fn progress_of_needed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        waits_for_needed_only()
            && parse_default_on(std::env::var("LARP_PIPELINE_PROGRESS_NEEDED").ok().as_deref())
    })
}

/// The most needed pipelines [`made_share`] has seen left at once.
static NEEDED_MOST: AtomicU64 = AtomicU64::new(0);

/// The share made of the needed pipelines, 0 to 1: `left` of them are
/// queued or being made, `most` were at once. All when none ever was.
fn needed_share(left: u64, most: u64) -> f32 {
    if most == 0 { 1.0 } else { (1.0 - left.min(most) as f64 / most as f64) as f32 }
}

/// The calling thread's id and the name it was given
/// (`SetThreadDescription`), if any.
fn this_thread() -> String {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, GetThreadDescription};
    // SAFETY: the thread's own pseudo handle; the description is the
    // system's string, freed with `LocalFree`.
    unsafe {
        let id = GetCurrentThreadId();
        let mut text: *mut u16 = std::ptr::null_mut();
        let mut name = String::new();
        if GetThreadDescription(GetCurrentThread(), &mut text) >= 0 && !text.is_null() {
            let mut n = 0;
            while *text.add(n) != 0 && n < 256 {
                n += 1;
            }
            name = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            windows_sys::Win32::Foundation::LocalFree(text.cast());
        }
        format!("{id} {name:?}")
    }
}

/// Pipelines made of those ever queued (by workers and by title threads).
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued or being made that the loading screen's wait needs
/// ([`waits_for_needed_only`]): asked for by a draw or dispatch, or of
/// [`C_SOON`], [`C_COMPUTE`] or [`C_DRAWN`] (or [`C_LIKELY`], with a rule of
/// `LARP_PIPELINE_LIKELY` set).
static NEEDED: AtomicU64 = AtomicU64::new(0);

/// `p` is queued, and needed ([`NEEDED`]).
fn mark_needed(p: &Pending) {
    if !p.needed.swap(true, Ordering::Relaxed) {
        NEEDED.fetch_add(1, Ordering::Relaxed);
    }
}

/// `LARP_PIPELINE_WAIT_NEEDED` (default on since 12-13, with skipped draws
/// on; `=0` waits for all): the loading screen's wait ([`wait_until_all_made`]) lasts until the needed pipelines
/// are made ([`NEEDED`]): asked pipelines, dispatched compute, drawn list
/// (including built-in seed), and `LARP_PIPELINE_LIKELY` (`lasting`); the
/// rest compile once the world is up.
///
/// Off by default since 12-09 (user: "Yes" to "make new builds compile all
/// shaders on the first start"): the loading screen waits for every queued
/// pipeline. A warm start queues none (those with a blob on disk are left
/// out, [`super::names::LEFT_OUT`]), so only the first start after a change
/// of the translation waits longer, about 12 minutes on an RTX 5080. With
/// the needed-only wait, the user's first start of build 24 entered the
/// world with 79,960 pipelines left; 70,600 were still being made 15
/// minutes later, four workers busy all the while and each mesh pipeline
/// 3-8 s to make, and a shootout ran at 50-55 ms a frame with the card
/// 49-91 % busy.
///
/// On again by default since 12-13, with the world's speculative fill off
/// ([`parse_world_fill`]: `compute`), which was what cost those frames: the
/// pipelines left are compiled only when the title first draws one. A first
/// start after build 41's translator change entered the world at 68 s on an
/// RTX 5080 (b41c) with a whole picture, where the wait for all held the
/// loading screen past 20 minutes (b41w: 103k pipelines, "Preparing shaders
/// 4%"); the user 12-13 of the fill in the world: "it impact performance and
/// compile at a pace that will finish only after a year".
fn waits_for_needed_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = skip_on() && needed_only_asked(std::env::var("LARP_PIPELINE_WAIT_NEEDED").ok().as_deref());
        tracing::info!(
            on,
            "LARP_PIPELINE_WAIT_NEEDED: the loading screen waits for needed pipelines only (default on; =0 waits for all)"
        );
        on
    })
}

/// Whether `LARP_PIPELINE_WAIT_NEEDED`'s value keeps the needed-only wait:
/// unset or anything but `0`, `off`, `false`, `no`.
fn needed_only_asked(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

#[cfg(test)]
mod compile_throttle_tests {
    use super::{COMMIT_LOW_BYTES, COMMIT_RESUME_BYTES, CRITICAL_BYTES, THROTTLED_WORKERS, active_workers, throttle_waits};
    use super::{glass_override, glass_safe_device, skip_glass, workers_for};

    /// vodka 5120b1b / 79a6612: under the low mark only the first two workers
    /// compile, until the headroom is back over the resume mark.
    #[test]
    fn workers_compiling_by_commit_headroom() {
        const GIB: u64 = 1 << 30;
        // Plenty, or not known: all of them.
        assert_eq!(active_workers(18, None, false), 18);
        assert_eq!(active_workers(18, Some(10 * GIB), false), 18);
        assert_eq!(active_workers(18, Some(COMMIT_LOW_BYTES), false), 18);
        // Low: the first two.
        assert_eq!(active_workers(18, Some(COMMIT_LOW_BYTES - 1), false), THROTTLED_WORKERS);
        assert_eq!(active_workers(18, Some(CRITICAL_BYTES), false), 2);
        // Critical (vodka ad61e45 `BulkLimit`): the first one only, until back over the low mark.
        assert_eq!(active_workers(18, Some(CRITICAL_BYTES - 1), false), 1);
        assert_eq!(active_workers(18, Some(0), false), 1);
        assert_eq!(active_workers(18, Some(3 * GIB / 2), true), 1);
        assert_eq!(active_workers(18, Some(COMMIT_LOW_BYTES), true), 2);
        // Between the marks: as it was (hysteresis).
        assert_eq!(active_workers(18, Some(5 * GIB / 2), false), 18);
        assert_eq!(active_workers(18, Some(5 * GIB / 2), true), 2);
        assert_eq!(active_workers(18, Some(COMMIT_RESUME_BYTES), true), 18);
        // Fewer workers than are kept: none waits.
        assert_eq!(active_workers(1, Some(0), false), 1);
        assert_eq!(active_workers(2, Some(GIB + 1), true), 1);
        // Which ones wait.
        assert!(!throttle_waits(0, Some(0), true));
        assert!(throttle_waits(1, Some(0), true));
        assert!(!throttle_waits(1, Some(CRITICAL_BYTES), false));
        assert!(throttle_waits(2, Some(0), false));
    }

    /// Workers: three quarters of the processors (2 to 24), at most eight on AMD (larp #208),
    /// at most one per GiB of free RAM but never under two (vodka ad61e45, at 1 GiB).
    #[test]
    fn pipeline_workers_by_host_and_free_ram() {
        const GIB: u64 = 1 << 30;
        assert_eq!(workers_for(32, false, None), 24);
        assert_eq!(workers_for(32, true, None), 8);
        assert_eq!(workers_for(16, false, Some(64 * GIB)), 12);
        assert_eq!(workers_for(16, true, Some(64 * GIB)), 8);
        // 9 GiB free: nine workers; 13 GiB on 16 processors: the twelve of three quarters.
        assert_eq!(workers_for(32, false, Some(9 * GIB)), 9);
        assert_eq!(workers_for(16, false, Some(13 * GIB)), 12);
        // Almost nothing free: still two.
        assert_eq!(workers_for(32, false, Some(GIB)), 2);
        assert_eq!(workers_for(2, false, Some(0)), 2);
    }

    /// vodka ad61e45's tests: the glass prepass is made on known RX 6000/7000 cards, left out on
    /// other AMD cards, and the switch only ever touches that shader on an AMD host.
    #[test]
    fn glass_prepass_defaults_to_known_radeon_rx_devices() {
        for id in [0x73A5, 0x73BF, 0x73DF, 0x73FF, 0x743F, 0x744C, 0x747E, 0x7480] {
            assert!(glass_safe_device(id), "{id:#06x}");
        }
        for id in [0x7550, 0x7551, 0x7590, 0x164E, 0x15BF, 0x0000] {
            assert!(!glass_safe_device(id), "{id:#06x}");
        }
        let glass = "CAD3ECFDCDCF2A7D";
        for value in [None, Some(""), Some("x")] {
            let asked = glass_override(value);
            assert!(skip_glass(glass, true, false, asked));
            assert!(!skip_glass(glass, true, true, asked));
        }
        for safe in [false, true] {
            let force_off = glass_override(Some(" 0 "));
            assert!(skip_glass(glass, true, safe, force_off));
            assert!(!skip_glass(glass, true, safe, glass_override(Some(" 1 "))));
            assert!(!skip_glass(glass, false, safe, force_off));
            assert!(!skip_glass("cad3ecfdcdcf2a7e", true, safe, force_off));
        }
    }
}

#[cfg(test)]
mod needed_only_tests {
    use super::needed_only_asked;

    #[test]
    fn the_loading_screen_waits_for_needed_only_unless_turned_off() {
        assert!(needed_only_asked(None));
        assert!(!needed_only_asked(Some("0")));
        assert!(!needed_only_asked(Some("off")));
        assert!(!needed_only_asked(Some(" False ")));
        assert!(needed_only_asked(Some("")));
        assert!(needed_only_asked(Some("1")));
        assert!(needed_only_asked(Some(" ON ")));
    }
}

/// One left the queue made.
fn finished(p: &Pending) {
    FINISHED.fetch_add(1, Ordering::Relaxed);
    if p.needed.swap(false, Ordering::Relaxed) {
        NEEDED.fetch_sub(1, Ordering::Relaxed);
    }
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        say_drained();
    }
}

/// Title pipelines created (with shaders): graphics and mesh, compute.
static CREATED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` while frame `frame` has budget left ([`WAIT_BUDGET`]).
///
/// The frame's budget is one for all threads together: a thread that
/// waits takes what is left of it and gives back what it did not use.
/// Counted only when a wait had ended, the budget was one per thread: each
/// of the title's five recording threads began its first wait of a frame
/// with nothing counted yet and waited the whole half second, 2.5 s of
/// waiting in every frame in which pipelines were being made (several runs:
/// "2504 ms waiting for pipelines" in each such frame).
fn wait(p: &Pending, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: wait in the frame's budget");
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now).
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = WAIT_BUDGET.saturating_sub(spent.1);
        spent.1 += left;
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    // (A graphics pipeline takes a driver well under the budget mostly;
    // one made here can take longer, and the frame's budget is spent then.
    // A depth-only one in the world waits for a worker, as in
    // `wait_lasting`.)
    if !p.computes() && !(p.depth_only() && IN_WORLD.load(Ordering::Relaxed) && depth_wait_on()) && claim(p) {
        make_here(p);
    } else {
        until_made(p, left);
    }
    let waited = started.elapsed().min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            spent.1 = spent.1.saturating_sub(left - waited);
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
}

/// The title's world is up: the loading screen's first wait ended
/// ([`wait_until_all_made`]).
static IN_WORLD: AtomicBool = AtomicBool::new(false);

/// In the world, a draw whose graphics pipeline is not made is skipped
/// while a worker makes it, waited for only briefly in the frame of its
/// first ask ([`wait_briefly`]), in place of the title's thread waiting for
/// it however long ([`waits_for_all`]); `LARP_PIPELINE_SKIP=0` waits as
/// before. A creation from a blob took 145 ms to 1 s in warm runs here and,
/// on a tester's laptop, seconds: 7 such made one freeze of 11.8 s (35 s of
/// waits over the title's threads), 29 another of 10 s. The object is drawn
/// from the frame after its pipeline is made. Dispatches and the draws
/// whose loss would last ([`Pending::lasting`]) still wait.
///
/// Runs cs1b (on) and cs1c (off), the drawn list not kept so that some
/// 1,200 pipelines were asked for on the draw path: off, a freeze of 7.2 s
/// at the world's first frames and one of 0.9 s; on, no frame over 217 ms,
/// 1,024 first asks skipped, made 270 ms after the ask on average (1.3 s
/// the longest), and shots of the walk at the same seconds showed the same
/// objects.
fn skip_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_PIPELINE_SKIP").is_ok_and(|v| v.trim() == "0");
        tracing::info!(
            on,
            wait_ms = skip_budget().as_millis() as u64,
            "pipelines in the world: a draw whose graphics pipeline is not made is skipped until a worker made it, \
             after a short wait in its first frame (LARP_PIPELINE_SKIP=0: waits as before; dispatches and lasting \
             draws wait)"
        );
        on
    })
}

/// `LARP_SHADOW_WAIT=1` (off): a draw of a program the title names for shadows
/// whose pipeline is still being made waits for it instead of being skipped:
/// a shadow map drawn once and kept (the far cascades) otherwise lacks its
/// casters until it is drawn again (ported from ka1qux/clancy-larp 88df4480
/// and funkyraptorzz/funk-larp ae014fd9). The cost is a short wait the first
/// time such a pipeline is not ready.
fn shadow_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_SHADOW_WAIT").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("pipelines in the world: shadow programs' draws wait for their pipeline (LARP_SHADOW_WAIT)");
        }
        on
    })
}

/// Depth-only draws (shadow maps, depth pre-passes) are not skipped in the
/// world while their pipeline is made: they wait for it until a worker made it,
/// in every frame they are asked for it, bounded only by the watchdog's bank
/// ([`wait_depth_until_made`]); with `LARP_PIPELINE_DEPTH_WAIT_MS` set, in the frame
/// of their first ask within that budget ([`wait_depth`]), then skipped until made.
/// A tester's first run after the
/// translator changed (every blob made again, 8 min) had shadows missing
/// until close to them; the second run, warm, had them.
/// `LARP_PIPELINE_DEPTH_WAIT=0`: skipped like other draws.
fn depth_wait_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_PIPELINE_DEPTH_WAIT").is_ok_and(|v| v.trim() == "0");
        tracing::info!(
            on,
            "pipelines in the world: depth-only draws (shadow maps, depth pre-passes) wait for their pipeline \
             instead of being skipped (LARP_PIPELINE_DEPTH_WAIT=0: skipped like the others)"
        );
        on
    })
}

/// What a frame's depth-only first asks in the world may wait in all, over the title's
/// threads ([`wait_depth`]), when `LARP_PIPELINE_DEPTH_WAIT_MS` is set: past it their draws
/// are skipped until made, and a caster can be missing from a shadow map the title does not
/// draw again every frame (the console never skips a draw). Unset (`None`, the default since
/// 12-15): no such budget; a depth-only draw waits until made ([`wait_depth_until_made`]).
/// 50 was the default from 12-14 (1000 before: a VIrage flyover through areas never drawn
/// held 14 frames 100-1042 ms each on mesh pipelines compiled there; the player felt them
/// with G-Sync and chose shorter hitches). The cost of the default is those hitches, on a
/// cold or partly warm pipeline cache only (first run after an update, a new driver, an area
/// never drawn); a warm cache makes these pipelines from their blobs in a few ms.
fn depth_wait_budget() -> Option<Duration> {
    static MS: OnceLock<Option<u64>> = OnceLock::new();
    MS.get_or_init(|| {
        let ms = depth_budget_of(std::env::var("LARP_PIPELINE_DEPTH_WAIT_MS").ok().as_deref());
        match ms {
            Some(ms) => tracing::info!(
                ms,
                "pipelines in the world: a depth-only draw waits for its pipeline in the frame of its first ask, up \
                 to this much a frame over all of them (LARP_PIPELINE_DEPTH_WAIT_MS), then is skipped until a worker \
                 made it (a shadow caster can be missing from a cached shadow map)"
            ),
            None => tracing::info!(
                "pipelines in the world: a depth-only draw (shadow caster, depth pre-pass) waits until its pipeline is \
                 made, in every frame, as the console never skips a draw; at most 2 s a frame, and the 8 s bank of the \
                 waits whose loss lasts down to its last 4 s (LARP_PIPELINE_DEPTH_WAIT_MS=50: the shorter hitches of before, casters skipped until made)"
            ),
        }
        ms
    })
    .map(Duration::from_millis)
}

/// [`depth_wait_budget`]'s ms from `LARP_PIPELINE_DEPTH_WAIT_MS`: `None` (unset or not a
/// number) for the wait until made.
fn depth_budget_of(v: Option<&str>) -> Option<u64> {
    v.and_then(|v| v.trim().parse().ok())
}

/// The wait of a depth-only draw in the world by default ([`depth_wait_budget`] `None`):
/// put at the front of the workers' queue and waited for until made, in every frame it is
/// asked for unmade, within the bounds of the waits whose loss would last
/// ([`wait_lasting_within`]: of their 4 s a frame and 8 s bank refilled at a quarter of the
/// time passed, at most [`DEPTH_FRAME`] a frame and the bank above [`DEPTH_BANK_RESERVE`],
/// which stays for the once-only waits; no frame nears the title's watchdog). Never made on the title's
/// thread (a mesh pipeline took a tester's driver over 3 minutes). Counted with
/// [`DEPTH_WAITS`], its ms in [`DEPTH_WAIT_MS`]; one past the bounds is skipped and said.
fn wait_depth_until_made(p: &Arc<Pending>, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: depth-only wait until made");
    let started = Instant::now();
    // (within its share: what a once-only draw or dispatch needs stays for it, [`DEPTH_FRAME`])
    wait_lasting_within(p, frame, DEPTH_FRAME, DEPTH_BANK_RESERVE);
    let waited = started.elapsed().as_millis() as u64;
    DEPTH_WAIT_MS[0].fetch_add(waited, Ordering::Relaxed);
    DEPTH_WAIT_MS[1].fetch_max(waited, Ordering::Relaxed);
    let made = p.made.get().is_some();
    DEPTH_WAITS[usize::from(!made)].fetch_add(1, Ordering::Relaxed);
    if waited >= 250 || !made {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
            tracing::info!(
                key = %p.key,
                frame,
                waited_ms = waited,
                made,
                "pipeline: a depth-only draw held its frame for its pipeline{} (the first 16 of 250 ms or more)",
                if made { "" } else { "; past the watchdog's bounds, skipped this frame and waited for again in the next" }
            );
        }
    }
}

/// The bounded wait of a depth-only draw in the world ([`Pending::depth_bounded`]): put at
/// the front of the workers' queue, waited for until made or the frame's share of
/// [`depth_wait_budget`] is gone. Never made on the title's thread.
fn wait_depth(p: &Arc<Pending>, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: depth-only wait");
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = depth_wait_budget().unwrap_or_default().saturating_sub(spent.1);
        spent.1 += left;
        left
    };
    if left.is_zero() {
        return;
    }
    bump(p);
    let started = Instant::now();
    until_made(p, left);
    let waited = started.elapsed().min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 == frame {
            spent.1 = spent.1.saturating_sub(left - waited);
        }
    }
    let made = p.made.get().is_some();
    DEPTH_WAITS[usize::from(!made)].fetch_add(1, Ordering::Relaxed);
    if !made {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::info!(
                key = %p.key,
                frame,
                waited_ms = waited.as_millis() as u64,
                "pipeline: a depth-only draw's wait ended before its pipeline was made; skipped until made (the first)"
            );
        });
    }
}

/// Depth-only waits in the world ([`wait_depth`], [`wait_depth_until_made`]) that ended
/// with the pipeline made, and those that did not.
static DEPTH_WAITS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The ms of the waits until made ([`wait_depth_until_made`]) since the start, in all and
/// the longest one.
static DEPTH_WAIT_MS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether a draw skips waiting for a non-lasting quad mask variant
/// (`Pending::quad_of`), drawing with its base pipeline meanwhile (upstream
/// #1640: on by default). Set `LARP_QUAD_VARIANT_WAIT=1` (or
/// `LARP_PIPELINE_VARIANT_NO_WAIT=0`) to restore waiting.
fn variant_no_wait_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let wait = std::env::var("LARP_QUAD_VARIANT_WAIT").ok().is_some_and(|v| v.trim() == "1")
            || std::env::var("LARP_PIPELINE_VARIANT_NO_WAIT").ok().is_some_and(|v| v.trim() == "0");
        if wait {
            tracing::info!("pipelines: draws wait for their quad mask variant being made (LARP_QUAD_VARIANT_WAIT)");
        }
        !wait
    })
}

/// Whether a skipped pipeline ([`skips`]) is waited for briefly: in the frame of its first
/// ask, unless it is a quad mask variant (`variant`) and [`variant_no_wait_on`] (`no_wait`).
fn waits_briefly(first_frame: bool, variant: bool, no_wait: bool) -> bool {
    first_frame && !(variant && no_wait)
}

/// Whether a draw or dispatch with `p` not made is skipped ([`skip_on`]).
fn skips(p: &Pending) -> bool {
    IN_WORLD.load(Ordering::Relaxed) && !p.lasting() && skip_on()
}

/// What a frame's first asks may wait in all, over the title's threads
/// ([`wait_briefly`]): `LARP_PIPELINE_WAIT_MS`, 16 by default (a frame at
/// 60 fps). A pipeline created from its blob in a few ms is drawn in that
/// frame.
fn skip_budget() -> Duration {
    static MS: OnceLock<u64> = OnceLock::new();
    Duration::from_millis(*MS.get_or_init(|| {
        std::env::var("LARP_PIPELINE_WAIT_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(16).min(500)
    }))
}

/// Waits for `p`, made by a worker, while frame `frame` has some of
/// [`skip_budget`] left: one budget for all threads together, a thread
/// taking what is left and giving back what it did not use (as [`wait`]).
fn wait_briefly(p: &Pending, frame: u64) {
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = skip_budget().saturating_sub(spent.1);
        spent.1 += left;
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    until_made(p, left);
    let waited = started.elapsed().min(left);
    let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
    if spent.0 == frame {
        spent.1 = spent.1.saturating_sub(left - waited);
    }
}

/// First asks whose draws were skipped ([`SKIPPED`]).
static SKIPS: AtomicU64 = AtomicU64::new(0);

/// The upper ends of [`READY_AFTER`]'s buckets, in ms.
const READY_EDGES_MS: [u64; 8] = [50, 100, 250, 500, 1000, 2000, 5000, 10000];

/// Pipelines whose first ask was skipped, by the ms from that ask until
/// made ([`READY_EDGES_MS`]): how long their objects were not drawn; and
/// the total and longest ms.
static READY_AFTER: [AtomicU64; READY_EDGES_MS.len() + 1] = [const { AtomicU64::new(0) }; READY_EDGES_MS.len() + 1];
static READY_AFTER_MS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `p`, whose first ask was skipped, is made ([`READY_AFTER`]).
fn note_ready_after_skips(p: &Pending) {
    let ms = crate::host::now_ms().saturating_sub(p.first_ask_ms.load(Ordering::Relaxed));
    let b = READY_EDGES_MS.iter().position(|&e| ms < e).unwrap_or(READY_EDGES_MS.len());
    READY_AFTER[b].fetch_add(1, Ordering::Relaxed);
    READY_AFTER_MS[0].fetch_add(ms, Ordering::Relaxed);
    READY_AFTER_MS[1].fetch_max(ms, Ordering::Relaxed);
}

/// The line of the skipped draws ([`skip_on`]) and the worker boosts.
fn say_skips() {
    makerlook::say();
    let n: u64 = READY_AFTER.iter().map(|b| b.load(Ordering::Relaxed)).sum();
    tracing::info!(
        first_asks_skipped = SKIPS.load(Ordering::Relaxed),
        made_after_skips = n,
        buckets_ms = "<50 50-100 100-250 250-500 500-1000 1000-2000 2000-5000 5000-10000 >=10000",
        ready_after = %READY_AFTER.iter().map(|b| b.load(Ordering::Relaxed).to_string()).collect::<Vec<_>>().join(" "),
        mean_ms = READY_AFTER_MS[0].load(Ordering::Relaxed) / n.max(1),
        longest_ms = READY_AFTER_MS[1].load(Ordering::Relaxed),
        workers_boosted = BOOSTS.load(Ordering::Relaxed),
        "pipelines: draws skipped while their pipeline was made (LARP_PIPELINE_SKIP=0: none), by the ms from the first ask \
         to made; workers raised to normal priority for a draw that asked for their pipeline"
    );
    if boost_shared_on() {
        tracing::info!(
            workers_boosted = BOOSTS_SHARED.load(Ordering::Relaxed),
            "pipelines: workers raised to normal priority for a draw that asked for a pipeline with a shader they              held untranslated (LARP_PIPELINE_BOOST_SHARED=1)"
        );
    }
    if compute_neighbors() > 0 {
        tracing::info!(
            first_dispatches_not_made = NEIGHBOR_ASKS[0].load(Ordering::Relaxed),
            neighbours_asked = NEIGHBOR_ASKS[1].load(Ordering::Relaxed),
            dispatched_since = NEIGHBOR_ASKS[2].load(Ordering::Relaxed),
            made_by_their_dispatch = NEIGHBOR_ASKS[3].load(Ordering::Relaxed),
            being_made_at_their_dispatch = NEIGHBOR_ASKS[4].load(Ordering::Relaxed),
            "pipelines: computes asked for with a neighbour's first dispatch (LARP_COMPUTE_NEIGHBORS): those dispatched \
             since found made (no wait) or being made (a shorter one)"
        );
    }
    if compute_neighbors() > 0 || super::seed::is_1221() {
        tracing::info!(
            waits = COMPUTE_SLOW_ASKS[0].load(Ordering::Relaxed),
            ms = COMPUTE_SLOW_ASKS[1].load(Ordering::Relaxed),
            longest_ms = COMPUTE_SLOW_ASKS[2].load(Ordering::Relaxed),
            "pipelines: dispatches that held their frame 100 ms or more for a compute not made, since the start \
             (LARP_PIPELINE_SEED=1221, LARP_COMPUTE_NEIGHBORS)"
        );
    }
    if throttle_blob_asks() {
        tracing::info!(
            taken_past_the_throttle = PAST_THROTTLE.load(Ordering::Relaxed),
            throttle_waits = THROTTLE_WAITS[0].load(Ordering::Relaxed),
            throttle_wait_ms = THROTTLE_WAITS[1].load(Ordering::Relaxed),
            "pipelines: asked for with their blobs on disk, made by workers the memory throttle held \
             (LARP_THROTTLE_BLOB_ASKS)"
        );
    }
    if keep_top() > 0 {
        tracing::info!(
            past_the_floor = KEEP_FLOOR.load(Ordering::Relaxed),
            kept_from_drawn_list = KEPT_DRAWN.load(Ordering::Relaxed),
            kept_blob_mb = mb(KEPT_BLOB_BYTES.load(Ordering::Relaxed)),
            first_asks_in_world_found_made = KEPT_TOP_FOUND.load(Ordering::Relaxed),
            first_asks_skipped = SKIPS.load(Ordering::Relaxed),
            "pipelines: the drawn list's first kept past the memory floor (LARP_KEEP_DRAWN_TOP): first asks in the \
             world that found one of them made"
        );
    }
    let (yields, floor_mb) = fill_holds();
    if yields || floor_mb != 0 {
        // (read only with a floor set)
        let available_mb = if floor_mb != 0 { AVAILABLE_MB[0].load(Ordering::Relaxed) } else { 0 };
        tracing::info!(
            found_held_for_needed = FILL_HELD[0].load(Ordering::Relaxed),
            found_held_for_memory = FILL_HELD[1].load(Ordering::Relaxed),
            floor_mb,
            available_mb,
            background_left = WAITING.load(Ordering::Relaxed),
            "pipelines: times a worker found the background work held (LARP_PIPELINE_FILL_YIELDS,              LARP_PIPELINE_FILL_FREE_MB; available_mb 0: no floor set)"
        );
    }
}

/// Every minute in which pipelines were created, from the frame line
/// ([`report_draw_path`]): the creation times (`super::blobs::say_times`)
/// and [`say_skips`].
fn say_every_minute() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static MADE: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if now < LAST.load(Ordering::Relaxed) + 60_000 {
        return;
    }
    LAST.store(now, Ordering::Relaxed);
    // Every minute (BACKLOG 1r): what the driver's shader heap holds grows
    // with the pipelines alive, and whether it has its 1 GiB.
    match heapcap::note() {
        // (`LARP_PIPELINE_HEAP_CAP` on: the cap and what it did)
        Some(cap) => tracing::info!("pipelines every minute: {}; {}; {}; {cap}", super::host::alive(), crate::nvprofile::heap_state(), crate::heaps::memory_note()),
        None => tracing::info!("pipelines every minute: {}; {}; {}", super::host::alive(), crate::nvprofile::heap_state(), crate::heaps::memory_note()),
    }
    if let Some(line) = super::dedup::line() {
        tracing::info!("{line}");
    }
    let made = made_so_far();
    if MADE.swap(made, Ordering::Relaxed) == made {
        return;
    }
    super::blobs::say_times("every minute with creations");
    say_skips();
}

/// `LARP_PIPELINE_PROBE=<n>`: 20 s after the world is up, a thread creates
/// `n` graphics and mesh pipelines that were not created at the start
/// (their blobs on disk), the first by key, each twice from its blob, and
/// says the times: whether a first creation from a blob is slow where the
/// driver's own cache lacks it (the times of a second process with the same
/// path say whether its cache kept them), and whether a second creation in
/// the same process is fast.
fn probe() {
    let n = std::env::var("LARP_PIPELINE_PROBE").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
    if n == 0 {
        return;
    }
    let spawned = super::worker_builder().name("larp-pipelines-probe".into()).spawn(move || {
        std::thread::sleep(Duration::from_secs(20));
        // SAFETY: a plain call on our own thread.
        unsafe {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
            SetThreadPriority(GetCurrentThread(), THREAD_BELOW_NORMAL);
        }
        let mut all: Vec<Arc<Pending>> = SHARED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        all.retain(|p| {
            !p.computes()
                && p.warmed.load(Ordering::Relaxed)
                && p.made.get().is_none()
                && p.asked.load(Ordering::Relaxed) == u64::MAX
        });
        all.sort_by(|a, b| a.key.cmp(&b.key));
        all.truncate(n);
        super::blobs::set_probing(true);
        // By kind (graphics, quad mask variant, mesh): the first and the
        // second creation's ms, by bucket ([`probe_bucket`]).
        let mut hist = [[[0u64; 9]; 2]; 3];
        let mut sums = [[0u64; 2]; 3];
        let mut counts = [0u64; 3];
        let (mut not_loaded, mut slow) = (0u64, Vec::new());
        let began = Instant::now();
        for p in &all {
            if p.asked.load(Ordering::Relaxed) != u64::MAX {
                continue;
            }
            for s in &p.shaders {
                let _ = s.translated();
                if p.base.is_some() && s.stage == "pixel" {
                    let _ = s.quad_translated();
                }
            }
            let mut ms = [0u64; 2];
            let mut loaded = true;
            for (i, ms) in ms.iter_mut().enumerate() {
                super::blobs::reset_outcome();
                let t = Instant::now();
                let made = p.host_new();
                *ms = t.elapsed().as_micros() as u64;
                loaded &= made.is_some() && super::blobs::outcome().0 == super::blobs::HOW_LOADED;
                drop(made);
                let _ = i;
            }
            if !loaded {
                not_loaded += 1;
                continue;
            }
            let k = match p.kind_index() {
                1 => 1,
                2 => 2,
                _ => 0,
            };
            counts[k] += 1;
            for i in 0..2 {
                hist[k][i][probe_bucket(ms[i])] += 1;
                sums[k][i] += ms[i];
            }
            if ms[0] >= 100_000 {
                slow.push((ms[0] / 1000, ms[1] / 1000, p.kind(), p.key.clone()));
            }
        }
        super::blobs::set_probing(false);
        let row = |h: &[u64; 9]| h.iter().map(u64::to_string).collect::<Vec<_>>().join(" ");
        let kinds = ["graphics", "quad mask variant", "mesh"];
        let text = |i: usize| {
            (0..3)
                .map(|k| {
                    format!(
                        "{} {} mean {:.1} ms [{}]",
                        kinds[k],
                        counts[k],
                        sums[k][i] as f64 / 1e3 / counts[k].max(1) as f64,
                        row(&hist[k][i])
                    )
                })
                .collect::<Vec<_>>()
                .join("; ")
        };
        slow.sort_by(|a, b| b.0.cmp(&a.0));
        tracing::info!(
            asked = n,
            probed = counts.iter().sum::<u64>(),
            not_created_from_a_blob = not_loaded,
            s = began.elapsed().as_secs(),
            buckets_ms = "<1 1-5 5-20 20-50 50-100 100-250 250-500 500-1000 >=1000",
            first = %text(0),
            second = %text(1),
            slowest_first_ms_second_ms = ?slow.iter().take(20).collect::<Vec<_>>(),
            nvidia_dxcache_after = "(the next creation times line)",
            "pipelines probe: creations from a blob of pipelines not created at the start, each twice"
        );
        super::blobs::say_times("the probe's end");
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines probe: no thread");
    }
}

/// The bucket of `us` for [`probe`].
fn probe_bucket(us: u64) -> usize {
    [1, 5, 20, 50, 100, 250, 500, 1000].iter().position(|&e| us < e * 1000).unwrap_or(8)
}

/// What [`prewarm`] does (`LARP_PIPELINE_PREWARM`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Prewarm {
    /// The default (`0`): nothing.
    Off,
    /// `1`: the mesh pipelines and quad mask variants that share a shader
    /// with a pipeline drawn in this run or on the drawn list.
    Near,
    /// `all`: every mesh pipeline and quad mask variant not created at the
    /// start, those near the drawn ones first.
    All,
    /// `depth`: the depth-only ones (shadow casters, depth pre-passes) of
    /// those, the drawn list's first in its order (the most drawn first),
    /// then those near the drawn, then the rest. Only a depth-only draw
    /// holds its frame for a pipeline in the world ([`wait_depth_until_made`],
    /// until made); the others are skipped until made ([`skip_on`]).
    /// Build 33's 5080 tester (12-11, a new exe path: the driver's cache
    /// cold for it): 15 of the 19 frames over 100 ms in 579 s of the world
    /// were such waits, 101-276 ms each, mesh pipelines of the drawn list
    /// passed over at the start (their blobs on disk), none kept (the PC's
    /// available memory under the keeping floor).
    Depth,
}

fn prewarm_mode() -> Prewarm {
    static MODE: OnceLock<Prewarm> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LARP_PIPELINE_PREWARM").map(|v| v.trim().to_ascii_lowercase()) {
        Ok(v) if v == "1" || v == "near" => Prewarm::Near,
        Ok(v) if v == "all" => Prewarm::All,
        Ok(v) if v == "depth" => Prewarm::Depth,
        _ => Prewarm::Off,
    })
}

/// Threads of [`prewarm`]: `LARP_PIPELINE_PREWARM_THREADS`, 2 by default.
fn prewarm_threads() -> usize {
    std::env::var("LARP_PIPELINE_PREWARM_THREADS").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(2).clamp(1, 8)
}

/// The priority of [`prewarm`]'s threads: `LARP_PIPELINE_PREWARM_PRIORITY`
/// (`idle`, `lowest`, `below`), the lowest by default, the floor of the
/// title's own threads: two threads that share the processors with the
/// title's lowest and are not starved while they hold a lock of the
/// driver's that a draw's creation waits for (at idle they get no time while
/// the title or any other program keeps every processor busy).
fn prewarm_priority() -> (i32, &'static str) {
    static PRIORITY: OnceLock<(i32, &'static str)> = OnceLock::new();
    *PRIORITY.get_or_init(|| match std::env::var("LARP_PIPELINE_PREWARM_PRIORITY").map(|v| v.trim().to_ascii_lowercase()) {
        Ok(v) if v == "idle" => (-15, "idle"),
        Ok(v) if v == "below" => (THREAD_BELOW_NORMAL, "below normal"),
        _ => (-2, "lowest"),
    })
}

/// Pipelines [`prewarm`] created and released, by kind (graphics, quad mask
/// variant, mesh), and their ms in all.
static PREWARMED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static PREWARMED_US: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Prewarmed pipelines a draw asked for later, by the ms of their creation
/// then ([`probe_bucket`]), and those ms in all.
static PREWARMED_ASKED: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
static PREWARMED_ASKED_US: AtomicU64 = AtomicU64::new(0);
/// The same for the mesh pipelines and quad mask variants a draw asked for
/// in the world that [`prewarm`] had not created.
static NOT_PREWARMED_ASKED: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
static NOT_PREWARMED_ASKED_US: AtomicU64 = AtomicU64::new(0);

/// `LARP_PIPELINE_PREWARM` ([`Prewarm`]): once the world is up, threads
/// ([`prewarm_threads`], at [`prewarm_priority`]) create from their
/// blobs, and release, the pipelines not created at the start that are
/// likely to be drawn, so that the driver's slow first creation happens off
/// the draw path. Probe of 300 such pipelines, created twice in one process
/// (cs1): the first creation from a blob took a mean of 222 ms for a mesh
/// pipeline (up to 1.8 s) and 377 ms for a quad mask variant, the second
/// 6.9 ms and 12 ms; a graphics pipeline 6.7 ms the first time, so those are
/// left to the draws. Near the drawn ones first: those that share a shader
/// with a pipeline drawn in this run or on the drawn list, looked for again
/// every 30 s as the player moves. Stops for good when memory runs short
/// ([`prewarm_room`]).
///
/// Off by default: in its one run (cs1d, the drawn list not kept) 4,852
/// pipelines were near the 1,345 shaders drawn at the world's first frames,
/// 5 minutes of two threads at 133 ms each, and it stopped after 217 for
/// want of memory (the PC had 1.5 GB available, other programs holding the
/// rest); by then no draw had asked for one of those 217, and 714 others
/// had been asked for. The skipped draws ([`skip_on`]) already keep a slow
/// creation off the frame.
fn prewarm() {
    let mode = prewarm_mode();
    if mode == Prewarm::Off {
        return;
    }
    let threads = prewarm_threads();
    let spawned = super::worker_builder().name("larp-pipelines-prewarm".into()).spawn(move || {
        // The world's first draws first.
        std::thread::sleep(Duration::from_secs(5));
        let began = Instant::now();
        let start_memory = memory();
        let done: Mutex<HashSet<String>> = Mutex::new(HashSet::new());
        let mut passes = 0u64;
        let mut low_memory = false;
        while !STOPPED.load(Ordering::Relaxed) {
            passes += 1;
            let all: Vec<Arc<Pending>> = SHARED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|m| m.values().cloned().collect())
                .unwrap_or_default();
            // Shaders of the drawn: drawn in this run, or of the drawn list.
            let mut near: HashSet<&str> = HashSet::new();
            for p in &all {
                if !p.computes() && (p.rank.is_some() || p.asked.load(Ordering::Relaxed) != u64::MAX) {
                    near.extend(p.shaders.iter().map(|s| s.hash.as_str()));
                }
            }
            let mut picked: Vec<(bool, &Arc<Pending>)> = {
                let done = done.lock().unwrap_or_else(|e| e.into_inner());
                all.iter()
                    .filter(|p| {
                        matches!(p.kind_index(), 1 | 2)
                            && p.warmed.load(Ordering::Relaxed)
                            && p.made.get().is_none()
                            && p.asked.load(Ordering::Relaxed) == u64::MAX
                            && !done.contains(&p.key)
                            && (mode != Prewarm::Depth || p.depth_only())
                    })
                    .map(|p| (p.shaders.iter().any(|s| near.contains(s.hash.as_str())), p))
                    .filter(|(is_near, _)| *is_near || mode != Prewarm::Near)
                    .collect()
            };
            if mode == Prewarm::Depth {
                // The drawn list's in its order, then near ones, then mesh pipelines before
                // variants, then by key.
                picked.sort_by(|a, b| {
                    (a.1.rank.unwrap_or(u32::MAX), !a.0, b.1.kind_index(), &a.1.key).cmp(&(
                        b.1.rank.unwrap_or(u32::MAX),
                        !b.0,
                        a.1.kind_index(),
                        &b.1.key,
                    ))
                });
            } else {
                // Near ones first, then mesh pipelines before variants, then by key.
                picked.sort_by(|a, b| (!a.0, b.1.kind_index(), &a.1.key).cmp(&(!b.0, a.1.kind_index(), &b.1.key)));
            }
            let ranked_n = picked.iter().filter(|(_, p)| p.rank.is_some()).count();
            let picked: Vec<Arc<Pending>> = picked.into_iter().map(|(_, p)| p.clone()).collect();
            let near_n = picked.iter().filter(|p| p.shaders.iter().any(|s| near.contains(s.hash.as_str()))).count();
            let next = AtomicUsize::new(0);
            let low = AtomicBool::new(false);
            std::thread::scope(|scope| {
                for _ in 0..threads {
                    scope.spawn(|| {
                        // SAFETY: a plain call on our own thread.
                        unsafe {
                            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
                            SetThreadPriority(GetCurrentThread(), prewarm_priority().0);
                        }
                        super::blobs::set_probing(true);
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            let Some(p) = picked.get(i) else { break };
                            if STOPPED.load(Ordering::Relaxed) || low.load(Ordering::Relaxed) {
                                break;
                            }
                            if i % 32 == 0 && !prewarm_room() {
                                low.store(true, Ordering::Relaxed);
                                break;
                            }
                            if p.asked.load(Ordering::Relaxed) != u64::MAX || p.made.get().is_some() {
                                continue;
                            }
                            done.lock().unwrap_or_else(|e| e.into_inner()).insert(p.key.clone());
                            let t = Instant::now();
                            let ok = guarded(p, || {
                                for s in &p.shaders {
                                    let _ = s.translated();
                                    if p.base.is_some() && s.stage == "pixel" {
                                        let _ = s.quad_translated();
                                    }
                                }
                                super::blobs::reset_outcome();
                                let made = p.host_new();
                                let loaded = made.is_some() && super::blobs::outcome().0 == super::blobs::HOW_LOADED;
                                drop(made);
                                loaded
                            });
                            if ok == Some(true) {
                                p.prewarmed.store(true, Ordering::Relaxed);
                                let k = p.kind_index().min(2);
                                PREWARMED[k].fetch_add(1, Ordering::Relaxed);
                                PREWARMED_US[k].fetch_add(t.elapsed().as_micros() as u64, Ordering::Relaxed);
                            }
                        }
                        super::blobs::set_probing(false);
                    });
                }
            });
            low_memory |= low.load(Ordering::Relaxed);
            if !picked.is_empty() || passes == 1 || passes % 10 == 0 {
                say_prewarm(passes, picked.len(), ranked_n, near_n, near.len(), began, start_memory, low_memory);
            }
            if low_memory {
                break;
            }
            std::thread::sleep(Duration::from_secs(30));
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines prewarm: no thread");
    }
}

/// Whether [`prewarm`] may go on: the PC has more physical memory available
/// than `LARP_PIPELINE_PREWARM_FREE_MB` (1,500 by default). (The process's
/// private bytes are no measure of what the driver keeps of the pipelines
/// it created and released: they grew by 12 GB in 2.5 minutes of the world
/// without it, run cs1b.)
fn prewarm_room() -> bool {
    static FLOOR: OnceLock<u64> = OnceLock::new();
    let floor = *FLOOR.get_or_init(|| {
        std::env::var("LARP_PIPELINE_PREWARM_FREE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(1_500)
            * 1_000_000
    });
    memory().available >= floor
}

/// The line of a pass of [`prewarm`] that found pipelines to create.
#[allow(clippy::too_many_arguments)]
fn say_prewarm(
    pass: u64,
    picked: usize,
    ranked: usize,
    near: usize,
    near_shaders: usize,
    began: Instant,
    at_start: Memory,
    low_memory: bool,
) {
    let now = memory();
    let kinds = ["graphics", "quad mask variant", "mesh"];
    let made = (0..3)
        .map(|k| {
            let n = PREWARMED[k].load(Ordering::Relaxed);
            format!("{} {} mean {:.1} ms", kinds[k], n, PREWARMED_US[k].load(Ordering::Relaxed) as f64 / 1e3 / n.max(1) as f64)
        })
        .collect::<Vec<_>>()
        .join("; ");
    let asked: u64 = PREWARMED_ASKED.iter().map(|b| b.load(Ordering::Relaxed)).sum();
    let missed: u64 = NOT_PREWARMED_ASKED.iter().map(|b| b.load(Ordering::Relaxed)).sum();
    tracing::info!(
        pass,
        picked,
        of_the_drawn_list = ranked,
        near_the_drawn = near,
        shaders_of_the_drawn = near_shaders,
        mode = ?prewarm_mode(),
        threads = prewarm_threads(),
        priority = prewarm_priority().1,
        made_so_far = %made,
        s = began.elapsed().as_secs(),
        asked_by_draws_since = asked,
        buckets_ms = "<1 1-5 5-20 20-50 50-100 100-250 250-500 500-1000 >=1000",
        their_creation_then = %PREWARMED_ASKED.iter().map(|b| b.load(Ordering::Relaxed).to_string()).collect::<Vec<_>>().join(" "),
        their_mean_ms = format_args!("{:.1}", PREWARMED_ASKED_US.load(Ordering::Relaxed) as f64 / 1e3 / asked.max(1) as f64),
        not_prewarmed_asked_since = missed,
        their_creation = %NOT_PREWARMED_ASKED.iter().map(|b| b.load(Ordering::Relaxed).to_string()).collect::<Vec<_>>().join(" "),
        not_prewarmed_mean_ms =
            format_args!("{:.1}", NOT_PREWARMED_ASKED_US.load(Ordering::Relaxed) as f64 / 1e3 / missed.max(1) as f64),
        private_mb_at_start = mb(at_start.private),
        private_mb = mb(now.private),
        available_mb = mb(now.available),
        stopped_for_memory = low_memory,
        "pipelines prewarm: created from their blobs and released in the world, off the draw path \
         (LARP_PIPELINE_PREWARM); a draw that asks for one later creates it again"
    );
}

/// Where a pipeline stands with the makers.
const NOT_QUEUED: u8 = 0;
/// Listed, or created by the title, and asked for by nothing yet.
const QUEUED: u8 = 1;
/// A draw or dispatch asks for it now ([`ready`]): ahead of the queued.
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

/// A queued pipeline of the drawn list: the most drawn ([`Pending::rank`])
/// come out of [`Queue::drawn`] first, then the first queued.
struct Ranked {
    rank: u32,
    seq: u64,
    p: Arc<Pending>,
}

impl PartialEq for Ranked {
    fn eq(&self, other: &Self) -> bool {
        (self.rank, self.seq) == (other.rank, other.seq)
    }
}

impl Eq for Ranked {}

impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Ranked {
    /// The heap's greatest is the lowest rank, then the lowest sequence.
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (other.rank, other.seq).cmp(&(self.rank, self.seq))
    }
}

/// The classes of the queue ([`Queue`]), made in this order after the
/// pipelines draws and dispatches ask for ([`Queue::requested`]). Before,
/// one queue held the listed pipelines and the title's creations alike, in
/// order of queueing: in one warm run pipelines the title created in its
/// world waited 0.7 to 1.1 s for their first draws, queued behind
/// listed ones and quad mask variants made ahead.
///
/// - [`C_SOON`]: created by the title once its world is up, drawn soon
///   most likely.
/// - [`C_COMPUTE`]: compute pipelines, all kept ([`Pending::make`]).
/// - [`C_DRAWN`]: the drawn list's ([`Pending::rank`]), the most drawn first.
/// - [`C_LIKELY`]: those a rule of `LARP_PIPELINE_LIKELY` names
///   ([`likely_rules`]); empty with no rule set, as by default.
/// - [`C_FIRST`]: those a rule of `LARP_PIPELINE_FILL_FIRST` names
///   ([`fill_rules`]), by [`fill_tier`]; empty with no rule set, as by
///   default.
/// - [`C_TITLE`]: created by the title before its world.
/// - [`C_LIST`]: listed by an earlier run only (and the checks of their
///   blobs, [`release_known`]).
/// - [`C_VARIANT`]: quad mask variants made ahead ([`listed`],
///   [`variants_of_set`]).
///
/// From [`C_BACKGROUND`] on the work is background work: at the priority
/// [`background_priority`] gives, and once the world is up on at most
/// [`background_limit`] workers at once.
const C_SOON: u8 = 0;
const C_COMPUTE: u8 = 1;
const C_DRAWN: u8 = 2;
const C_LIKELY: u8 = 3;
/// Undispatched compute pipelines (`LARP_PIPELINE_COMPUTE_DISPATCHED`): first
/// of the background work once the world opens, ahead of graphics/mesh fill,
/// without blocking the loading screen.
const C_COMPUTE_BG: u8 = 4;
const C_FIRST: u8 = 5;
const C_TITLE: u8 = 6;
const C_LIST: u8 = 7;
const C_VARIANT: u8 = 8;
const C_BACKGROUND: u8 = C_COMPUTE_BG;
/// Not queued yet.
const C_NONE: u8 = u8::MAX;
const CLASSES: usize = 9;

/// `p`'s class ([`C_SOON`] and the others).
fn class_of(p: &Pending) -> u8 {
    if p.computes() {
        // (a neighbour's first dispatch asked for it: `LARP_COMPUTE_NEIGHBORS`, never with it off)
        if p.neighbor.load(Ordering::Relaxed) {
            return C_SOON;
        }
        return if p.dispatched_compute { C_COMPUTE } else { C_COMPUTE_BG };
    }
    if p.rank.is_some() {
        return C_DRAWN;
    }
    // A likely one, or one of the first of the background work
    // ([`Pending::likely`], [`Pending::fill`]; none with no rule set), unless
    // the title creates it in its world, which is sooner still.
    if (p.likely.load(Ordering::Relaxed) != 0 || p.fill.load(Ordering::Relaxed) != 0)
        && !(p.origin.load(Ordering::Relaxed) & FROM_TITLE != 0 && IN_WORLD.load(Ordering::Relaxed))
    {
        return if p.likely.load(Ordering::Relaxed) != 0 { C_LIKELY } else { C_FIRST };
    }
    if p.origin.load(Ordering::Relaxed) & FROM_TITLE != 0 {
        return if IN_WORLD.load(Ordering::Relaxed) { C_SOON } else { C_TITLE };
    }
    if p.base.is_some() { C_VARIANT } else { C_LIST }
}

struct Queue {
    requested: VecDeque<Arc<Pending>>,
    /// Queued ones of the drawn list ([`C_DRAWN`]).
    drawn: BinaryHeap<Ranked>,
    /// The first of the background work ([`C_FIRST`]), by [`fill_tier`],
    /// then the first queued.
    first: BinaryHeap<Ranked>,
    /// The other classes' queues, by class (the drawn list's unused). A
    /// pipeline queued in one class and then in a higher one (the title
    /// created a listed one) stands in both; the entry further back is
    /// passed over once it is taken.
    fifo: [VecDeque<Arc<Pending>>; CLASSES],
    seq: u64,
}

impl Queue {
    const fn new() -> Self {
        Self {
            requested: VecDeque::new(),
            drawn: BinaryHeap::new(),
            first: BinaryHeap::new(),
            fifo: [const { VecDeque::new() }; CLASSES],
            seq: 0,
        }
    }

    /// Queues a pipeline, or puts a queued one among those asked for, or a
    /// queued one into a higher class ([`class_of`]). Returns whether it is
    /// new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            if prev == QUEUED && priority == QUEUED && class_of(p) < p.class.load(Ordering::Relaxed) {
                self.push_queued(p);
                return Some(false);
            }
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED {
            mark_needed(p);
            self.requested.push_back(p.clone());
        } else {
            self.push_queued(p);
        }
        Some(prev == NOT_QUEUED)
    }

    /// Puts `p`, not made nor being made, first among those asked for (a compute
    /// neighbour's first dispatch asked for it: [`ask_neighbors`]). Whether it is new to
    /// the queue, or `None` if it is asked for or being made already.
    fn push_ahead(&mut self, p: &Arc<Pending>) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= REQUESTED {
            return None;
        }
        p.queue_state.store(REQUESTED, Ordering::Relaxed);
        mark_needed(p);
        self.requested.push_front(p.clone());
        Some(prev == NOT_QUEUED)
    }

    /// Queues `p` (asked for by nothing) in its class.
    fn push_queued(&mut self, p: &Arc<Pending>) {
        let class = class_of(p);
        p.class.store(class, Ordering::Relaxed);
        // (the classes before the background's: with no rule of
        // `LARP_PIPELINE_LIKELY` set, those up to [`C_DRAWN`])
        if class < C_BACKGROUND {
            mark_needed(p);
        }
        match p.rank {
            Some(rank) if class == C_DRAWN => {
                self.seq += 1;
                self.drawn.push(Ranked { rank, seq: self.seq, p: p.clone() });
            }
            _ if class == C_FIRST => {
                self.seq += 1;
                self.first.push(Ranked { rank: fill_tier(p.fill.load(Ordering::Relaxed)), seq: self.seq, p: p.clone() });
            }
            _ => self.fifo[usize::from(class)].push_back(p.clone()),
        }
    }

    /// Entries queued, of every class (some can be passed over).
    fn len(&self) -> usize {
        self.drawn.len() + self.first.len() + self.fifo.iter().map(VecDeque::len).sum::<usize>()
    }

    /// The next pipeline to make, whether a draw or dispatch asks for it,
    /// and its class: those asked for first, then by class, up to class
    /// `upto`.
    fn pop(&mut self, upto: u8) -> Option<(Arc<Pending>, bool, u8)> {
        // A requested entry can have been claimed by a title thread ([`claim`]).
        if let Some(p) =
            std::iter::from_fn(|| self.requested.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == REQUESTED)
        {
            p.queue_state.store(MAKING, Ordering::Relaxed);
            return Some((p, true, C_SOON));
        }
        // A queued entry can have been asked for since, and claimed.
        let queued = |p: &Arc<Pending>| p.queue_state.load(Ordering::Relaxed) == QUEUED;
        for class in 0..=upto.min(C_VARIANT) {
            let p = if class == C_DRAWN {
                std::iter::from_fn(|| self.drawn.pop().map(|r| r.p)).find(queued)
            } else if class == C_FIRST {
                std::iter::from_fn(|| self.first.pop().map(|r| r.p)).find(queued)
            } else {
                std::iter::from_fn(|| self.fifo[usize::from(class)].pop_front()).find(queued)
            };
            if let Some(p) = p {
                p.queue_state.store(MAKING, Ordering::Relaxed);
                return Some((p, false, class));
            }
        }
        None
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
/// Signalled when a pipeline is queued (the workers), and when one is
/// asked for (the urgent workers too, [`URGENT`]).
static AVAILABLE: Condvar = Condvar::new();
static URGENT: Condvar = Condvar::new();

/// Queues `p`, or puts it ahead of the queued for a draw that asks. Queue
/// changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    // An ask looks under the lock ([`Queue::push`]): a worker may be about
    // to release the pipeline it is making ([`Pending::make`]).
    let state = p.queue_state.load(Ordering::Relaxed);
    if priority != REQUESTED
        && state >= priority
        && !(state == QUEUED && class_of(p) < p.class.load(Ordering::Relaxed))
    {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            let _ = guarded(p, || p.make());
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority) {
        if new {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        if priority == REQUESTED {
            URGENT.notify_one();
        }
        AVAILABLE.notify_one();
    }
}

/// Background workers ([`C_BACKGROUND`]) busy now.
static BACKGROUND_NOW: AtomicU64 = AtomicU64::new(0);

/// A worker holds a background pipeline while this lives: counted in
/// [`BACKGROUND_NOW`], and a worker waiting for a slot is woken at its end.
struct BackgroundSlot;

impl Drop for BackgroundSlot {
    fn drop(&mut self) {
        BACKGROUND_NOW.fetch_sub(1, Ordering::Relaxed);
        AVAILABLE.notify_one();
    }
}

/// Whether a worker may take background work now ([`background_limit`],
/// and [`fill_held`] with one of its switches set).
fn background_open() -> bool {
    if !IN_WORLD.load(Ordering::Relaxed) {
        return true;
    }
    BACKGROUND_NOW.load(Ordering::Relaxed) < background_limit() && !fill_held()
}

/// What holds the background work back in the world, besides its count of
/// workers ([`background_limit`]); neither by default:
/// - `LARP_PIPELINE_FILL_YIELDS=1`: no worker takes new background work
///   while a needed pipeline is queued or being made ([`NEEDED`]: in the
///   world, one a draw or dispatch asked for or the title just created).
///   The background's workers run at idle priority and leave the
///   processors to the title, but a compile begun is not given up: with
///   this, none begins while a draw waits for a pipeline.
/// - `LARP_PIPELINE_FILL_FREE_MB=<n>`: none while the PC has less than `n`
///   MB of physical memory available (read once a second at most). The
///   translations stay in memory for the run, and the driver's compiler
///   takes its own: one start that made 101,699 went from 3.4 to 12.3 GB
///   of private memory.
///
/// A worker that finds the background held waits as one that finds the
/// queue empty ([`next`]): it looks again in half a second at the latest.
/// What background pipeline classes are drained once the world is up
/// (`LARP_PIPELINE_WORLD_FILL`):
/// - `all` / `1`: drain all background classes in the world (the default until
///   12-13).
/// - `compute` (default since 12-13): drain undispatched compute pipelines (`C_COMPUTE_BG`) so compute
///   dispatches don't stall, but stop speculative background compilation of the
///   ~81k never-drawn graphics/mesh permutations (`C_FIRST`..=`C_VARIANT`). Any
///   pipeline actually drawn in the world still jumps to `Queue::requested` and
///   compiles immediately on an uncontended urgent worker.
/// - `off` / `0`: pause all background classes (`C_COMPUTE_BG`..=`C_VARIANT`) in
///   the world.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WorldFill {
    Off,
    Compute,
    All,
}

fn parse_world_fill(value: Option<&str>) -> WorldFill {
    match value.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("all" | "1" | "on" | "true") => WorldFill::All,
        Some("off" | "0" | "false" | "none") => WorldFill::Off,
        _ => WorldFill::Compute,
    }
}

fn world_fill() -> WorldFill {
    static MODE: OnceLock<WorldFill> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_world_fill(std::env::var("LARP_PIPELINE_WORLD_FILL").ok().as_deref());
        tracing::info!(
            ?mode,
            "LARP_PIPELINE_WORLD_FILL: background pipeline compilation in the world \
             (default compute: undispatched compute only, a drawn pipeline is made when first drawn; \
             =all every queued one, =off none)"
        );
        mode
    })
}

/// `LARP_PIPELINE_USED_ONLY=1` (off by default): before the world too, the
/// workers make only what is drawn or dispatched (the drawn list's and the
/// seed's, the computes, those a draw asked for) and never the title's other
/// creations, the earlier runs' listed ones or quad mask variants made ahead
/// ([`C_TITLE`], [`C_LIST`], [`C_VARIANT`]), as `LARP_PIPELINE_WORLD_FILL`'s
/// default already keeps them out of the world. A pipeline drawn after all
/// is made on its first draw as any unmade one is ([`skip_on`]). Each
/// pipeline the driver compiles takes room in NVIDIA's shader cache (16 GiB
/// by default for every program together): a new build's menus and loading
/// screens made 11-23k on the owner's PC (12-20, test cache) where some
/// 6,800 are used, and the cache, full, dropped the entries the owner's game
/// used (pipelines made from blobs 4-5x slower in play, 3.5-5.1 long frames
/// a minute against 0.17 warm).
fn used_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_PIPELINE_USED_ONLY").is_ok_and(|v| v.trim() == "1");
        tracing::info!(on, "LARP_PIPELINE_USED_ONLY: before the world only drawn/dispatched pipelines are made (the title's other creations, listed ones and variants wait for a draw)");
        on
    })
}

/// `LARP_PIPELINE_LIST_USED=1` (off by default): where the workers would never make a
/// graphics or mesh pipeline nothing asked for ([`never_made_here`]), such ones are not
/// set up from the earlier runs' list, not queued as the title creates them before its
/// world, and their quad mask variants are not set up ahead ([`listed`], [`queue`],
/// [`variants_of_set`]). A draw that asks for one makes it as it makes one left out with
/// its blob on disk ([`leave_out`]), and a title creation of it sets it up then.
///
/// A tester's laptop (12-21, build 64, i7-12700H): 99,069 listed, 80,594 queued for the
/// whole session and none of them made in the world; the queue's watchdog line said
/// "only background pipelines are queued" every 30 s.
fn list_used() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_PIPELINE_LIST_USED").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                used_only = used_only(),
                world_fill = ?world_fill(),
                rules = rules_read(),
                "LARP_PIPELINE_LIST_USED=1: graphics/mesh pipelines the workers would never make unasked (background classes) are neither kept from the list nor queued (with LARP_PIPELINE_USED_ONLY=1 and a world fill other than all)"
            );
        }
        on
    })
}

/// Whether the workers make no graphics/mesh pipeline of a background class ([`C_FIRST`],
/// [`C_TITLE`], [`C_LIST`], [`C_VARIANT`]) unless a draw asks for it, and [`list_used`]
/// leaves such ones out: `LARP_PIPELINE_USED_ONLY=1` before the world and a world fill
/// other than `all` in it ([`next`]). Those of [`C_LIKELY`] (`LARP_PIPELINE_LIKELY`'s
/// rules) and the drawn list's are made as before.
fn never_made_here() -> bool {
    list_used() && used_only() && world_fill() != WorldFill::All
}

/// Pipelines [`list_used`] left out: listed ones not set up, title creations not queued,
/// quad mask variants not set up ahead.
static LEFT_UNUSED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Computes the highest queue class a worker may pop from.
fn next_upto(urgent: bool, in_world: bool, bg_open: bool, ahead: bool, fill: WorldFill) -> u8 {
    if urgent {
        return C_SOON;
    }
    if !in_world {
        return if bg_open { C_VARIANT } else { C_BACKGROUND - 1 };
    }
    match fill {
        WorldFill::Off => C_BACKGROUND - 1,
        WorldFill::Compute => {
            if ahead || bg_open {
                C_COMPUTE_BG
            } else {
                C_BACKGROUND - 1
            }
        }
        WorldFill::All => {
            if bg_open {
                C_VARIANT
            } else if ahead {
                C_COMPUTE_BG
            } else {
                C_BACKGROUND - 1
            }
        }
    }
}

/// Default physical memory floor (MB) below which speculative background fill pauses
/// (0: off unless `LARP_PIPELINE_FILL_FREE_MB` is set).
const DEFAULT_FILL_FREE_MB: u64 = 0;

fn parse_fill_free_mb(value: Option<&str>) -> u64 {
    match value.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(n) => n,
        None => DEFAULT_FILL_FREE_MB,
    }
}

fn fill_holds() -> (bool, u64) {
    static HOLDS: OnceLock<(bool, u64)> = OnceLock::new();
    *HOLDS.get_or_init(|| {
        let yields = parse_default_on(std::env::var("LARP_PIPELINE_FILL_YIELDS").ok().as_deref());
        let floor_mb = parse_fill_free_mb(std::env::var("LARP_PIPELINE_FILL_FREE_MB").ok().as_deref());
        if yields || floor_mb != 0 {
            tracing::info!(
                yields_to_needed = yields,
                floor_mb,
                "LARP_PIPELINE_FILL_YIELDS, LARP_PIPELINE_FILL_FREE_MB: in the world no background pipeline is begun \
                 while a needed one is queued or being made, or with less physical memory available than the floor \
                 (yields default on, floor default 4096 MB; =0 to disable)"
            );
        }
        (yields, floor_mb)
    })
}

/// Why the background work is held now, if it is ([`fill_holds`]): for
/// the `needed` pipelines queued or being made, or for the memory
/// available, below the floor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Held {
    ForNeeded,
    ForMemory,
}

/// Whether the background work is held, and why: `yields` and `floor_mb`
/// are the switches ([`fill_holds`]; 0: no floor), `needed` the needed
/// pipelines queued or being made, `available_mb` the memory available.
fn held(yields: bool, needed: u64, floor_mb: u64, available_mb: u64) -> Option<Held> {
    if yields && needed > 0 {
        Some(Held::ForNeeded)
    } else if floor_mb != 0 && available_mb < floor_mb {
        Some(Held::ForMemory)
    } else {
        None
    }
}

/// The PC's available physical memory in MB, and the ms ([`crate::host::now_ms`])
/// it was read at ([`available_mb`]).
static AVAILABLE_MB: [AtomicU64; 2] = [AtomicU64::new(u64::MAX), AtomicU64::new(0)];

/// The PC's available physical memory in MB, read again when the last
/// reading is a second old.
fn available_mb() -> u64 {
    let now = crate::host::now_ms();
    let read_at = AVAILABLE_MB[1].load(Ordering::Relaxed);
    if read_at == 0 || now.saturating_sub(read_at) >= 1000 {
        AVAILABLE_MB[0].store(mb(memory().available), Ordering::Relaxed);
        AVAILABLE_MB[1].store(now.max(1), Ordering::Relaxed);
    }
    AVAILABLE_MB[0].load(Ordering::Relaxed)
}

/// Times a worker found the background work held ([`fill_held`]): for
/// needed pipelines, for memory.
static FILL_HELD: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether the background work is held now ([`fill_holds`]); never with
/// neither switch set.
fn fill_held() -> bool {
    let (yields, floor_mb) = fill_holds();
    if !yields && floor_mb == 0 {
        return false;
    }
    let available = if floor_mb != 0 { available_mb() } else { u64::MAX };
    match held(yields, NEEDED.load(Ordering::Relaxed), floor_mb, available) {
        Some(Held::ForNeeded) => {
            FILL_HELD[0].fetch_add(1, Ordering::Relaxed);
            true
        }
        Some(Held::ForMemory) => {
            FILL_HELD[1].fetch_add(1, Ordering::Relaxed);
            true
        }
        None => false,
    }
}

/// The next pipeline for a worker (an urgent one takes only those asked
/// for and [`C_SOON`]), whether it is asked for, how many stand queued
/// behind it, its class, and its background slot if it is background work.
fn next(urgent: bool) -> (Arc<Pending>, bool, usize, u8, Option<BackgroundSlot>) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    // `Queue::pop`, or with `LARP_PIPELINE_STAGE_ONCE=1` the next one free of
    // stages being compiled ([`stage_once`]).
    let mut looking = stage_once::Looking::default();
    loop {
        // In the world the undispatched computes go ahead of the background
        // on every worker, outside its count and its holds ([`compute_ahead`]).
        let in_world = IN_WORLD.load(Ordering::Relaxed);
        let fill = world_fill();
        let ahead = in_world && compute_ahead() && fill != WorldFill::Off;
        let upto = if !urgent && !in_world && used_only() {
            // `LARP_PIPELINE_USED_ONLY=1`: before the world as in it, nothing
            // past the undispatched computes ([`used_only`]).
            if background_open() { C_COMPUTE_BG } else { C_BACKGROUND - 1 }
        } else {
            next_upto(urgent, in_world, background_open(), ahead, fill)
        };
        if let Some((p, asked, class)) = looking.pop(&mut queue, upto) {
            let slot = (!asked && class >= C_BACKGROUND && !(ahead && class == C_COMPUTE_BG)).then(|| {
                BACKGROUND_NOW.fetch_add(1, Ordering::Relaxed);
                BackgroundSlot
            });
            return (p, asked, queue.len(), class, slot);
        }
        let signal = if urgent { &URGENT } else { &AVAILABLE };
        queue = signal.wait_timeout(queue, looking.timeout(Duration::from_millis(500))).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// Queues `p` again, taken by a worker that has not started it
/// ([`Pending::translations_elsewhere`]): among those asked for if a draw
/// or dispatch has asked for it since (its ask found it taken, [`Queue::push`]).
fn put_back(p: &Arc<Pending>) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.asked.load(Ordering::Relaxed) != u64::MAX {
        mark_needed(p);
        p.queue_state.store(REQUESTED, Ordering::Relaxed);
        queue.requested.push_back(p.clone());
        URGENT.notify_one();
    } else {
        p.queue_state.store(QUEUED, Ordering::Relaxed);
        queue.push_queued(p);
    }
    AVAILABLE.notify_one();
}

/// Pipelines a worker put back ([`put_back`]).
static PUT_BACK: AtomicU64 = AtomicU64::new(0);

/// How many workers make pipelines: three quarters of the logical
/// processors, 2 to 24. A worker is busy for the whole of a compile (the
/// driver's compiler runs on the calling thread), and the whole set is
/// made while the title stands at its menus and its loading screen, where
/// it has little to do itself. On a 32-thread PC (16 cores) the
/// driver's compiles run side by side, at a cost each: the 176 compute
/// pipelines over 0.2 s that one run made one or two at a time took 344 s
/// there, 427 s with eight in flight (1.24 times as long each)
/// and 710 s with 24 (an offline warm of that time on an empty cache, our
/// translation on the same threads, 2.06 times): 8 / 1.24 = 6.5 and
/// 24 / 2.06 = 11.7 compiles' worth at once. Offline, 32 threads made the
/// 83,579 listed pipelines anew in 253 s.
///
/// The logical processors counted are those the process may run on (its
/// affinity, as `start /affinity` sets it), not all of the PC's.
fn worker_count() -> usize {
    let mut logical = std::thread::available_parallelism().map_or(4, |n| n.get());
    let (mut allowed, mut system) = (0usize, 0usize);
    // SAFETY: our own process; two sized outputs.
    let got = unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
        GetProcessAffinityMask(GetCurrentProcess(), &mut allowed, &mut system)
    };
    if got != 0 && allowed != 0 {
        logical = logical.min(allowed.count_ones() as usize);
    }
    LOGICAL.store(logical, Ordering::Relaxed);
    let amd = larp_shader::emit::host_is_amd();
    let avail_phys = memory_status().map(|m| m.ullAvailPhys);
    let workers = workers_for(logical, amd, avail_phys);
    tracing::info!(
        workers,
        logical_processors = logical,
        amd_cap = amd.then_some(AMD_WORKERS),
        avail_phys_mb = ?avail_phys.map(|b| b >> 20),
        "host pipeline workers: started (one per {} MiB of free RAM at most, at most {AMD_WORKERS} on AMD)",
        PHYS_PER_WORKER >> 20
    );
    workers
}

/// The most pipeline workers on an AMD host: its driver's compiler can crash with more than
/// eight jobs in flight (larp #208). Port of vodka ad61e45 (Radeon support), GPL-3.0.
const AMD_WORKERS: usize = 8;

/// Free physical RAM each pipeline worker is sized for at the start: a translation and the
/// driver's compile, with the title loading alongside ("8 workers on a 32 GiB PC still ran it
/// out of physical RAM", vodka #244). Port of vodka ad61e45 `fit_to_free_ram`, GPL-3.0, at
/// 1 GiB where vodka sizes 1.5: a 31 GiB PC starting the title with 12-14 GiB free got 7-9
/// workers in place of its 12 (build 41's first walks), the cold fill slower by as much, and
/// the commit-headroom throttle ([`THROTTLED_WORKERS`]) already holds the compiles back when
/// memory runs short.
const PHYS_PER_WORKER: u64 = 1 << 30;

/// The pipeline workers for `logical` processors: three quarters of them, 2 to 24; at most
/// [`AMD_WORKERS`] on an AMD host; and at most one per [`PHYS_PER_WORKER`] of `avail_phys`
/// free physical RAM (never under [`THROTTLED_WORKERS`]; as counted when it is not known).
fn workers_for(logical: usize, amd: bool, avail_phys: Option<u64>) -> usize {
    let mut workers = (logical * 3 / 4).clamp(2, 24);
    if amd {
        workers = workers.min(AMD_WORKERS);
    }
    if let Some(avail) = avail_phys {
        let cap = usize::try_from(avail / PHYS_PER_WORKER).unwrap_or(usize::MAX).max(THROTTLED_WORKERS);
        workers = workers.min(cap);
    }
    workers
}

/// Windows' memory status (`GlobalMemoryStatusEx`).
fn memory_status() -> Option<windows_sys::Win32::System::SystemInformation::MEMORYSTATUSEX> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data; the length set as the call asks.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized, owned output.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(m)
}

// Radeon glass prepass: port of vodka ad61e45 (from vodka-rdna 830c64b / 66a9a94), GPL-3.0.
// The breakable-glass prepass `cad3ecfdcdcf2a7d` crashes amdxc64 on RX 9000, but leaving it
// out can make car glass black or flickering on RX 6000/7000: it is left out on AMD cards
// other than the known RX 6000/7000 ones. `LARP_AMD_GLASS_PREPASS=1` makes it, `=0` leaves it
// out on every AMD card. Never on other hosts.
static GLASS_SAFE: AtomicBool = AtomicBool::new(false);

/// Called for the host's AMD adapter when the host device is made, before any pipeline.
pub(crate) fn set_glass_safe_device(device: u32) {
    GLASS_SAFE.store(glass_safe_device(device), Ordering::Relaxed);
}

/// Whether an AMD PCI device id is a Radeon RX 6000/7000 card known to make the glass prepass
/// (display ids from pci.ids; the ranges around them also hold other devices).
fn glass_safe_device(device: u32) -> bool {
    matches!(
        device,
        0x73A5 | 0x73AF | 0x73BF // Navi 21
        | 0x73DF // Navi 22
        | 0x73EF | 0x73FF // Navi 23
        | 0x7424 | 0x743F // Navi 24
        | 0x744C // Navi 31
        | 0x747E // Navi 32
        | 0x73F0 | 0x7480 | 0x7483 | 0x7499 | 0x749F // Navi 33
    )
}

fn glass_override(value: Option<&str>) -> Option<bool> {
    match value.map(str::trim) {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    }
}

/// Whether the shader `hash` is left out of pipelines on this host (the glass prepass on AMD
/// cards not known to make it).
pub(crate) fn left_out_on_amd(hash: &str) -> bool {
    static ASKED: OnceLock<Option<bool>> = OnceLock::new();
    skip_glass(
        hash,
        larp_shader::emit::host_is_amd(),
        GLASS_SAFE.load(Ordering::Relaxed),
        *ASKED.get_or_init(|| glass_override(std::env::var("LARP_AMD_GLASS_PREPASS").ok().as_deref())),
    )
}

/// Whether this host leaves the glass prepass out (for the AMD measures' line, `crate::amd`).
pub(crate) fn glass_prepass_left_out() -> bool {
    left_out_on_amd("cad3ecfdcdcf2a7d")
}

fn skip_glass(hash: &str, amd: bool, safe: bool, asked: Option<bool>) -> bool {
    amd && !asked.unwrap_or(safe) && hash.eq_ignore_ascii_case("cad3ecfdcdcf2a7d")
}

/// Under this much memory headroom (the least of Windows' commit headroom,
/// the commit limit less the commit charge, and the free physical RAM) the
/// compile workers past [`THROTTLED_WORKERS`] wait ([`wait_for_commit_headroom`]);
/// they go on again from [`COMMIT_RESUME_BYTES`]. Each compile holds some
/// hundreds of MB of the driver's memory, and on a PC with little RAM and a
/// small pagefile a cold start's compiles ran the commit out: the title then
/// failed its allocations (os error 1455). From vodka 5120b1b and its fix in
/// 79a6612. Physical RAM too, and one worker under [`CRITICAL_BYTES`]: two
/// workers still ran a 16 GB PC out of physical RAM while the commit looked
/// healthy (port of vodka ad61e45 `BulkLimit`, #244, GPL-3.0).
const COMMIT_LOW_BYTES: u64 = 2 << 30;
const COMMIT_RESUME_BYTES: u64 = 3 << 30;
/// Under this much headroom only the first worker compiles, until it is back
/// over [`COMMIT_LOW_BYTES`].
const CRITICAL_BYTES: u64 = 1 << 30;
/// The (non-urgent) workers that keep compiling while the headroom is low.
const THROTTLED_WORKERS: usize = 2;

/// `LARP_COMPILE_THROTTLE` (on; `=0` off): the compile workers past the
/// first two wait while the commit headroom is low ([`COMMIT_LOW_BYTES`]).
fn compile_throttle() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_COMPILE_THROTTLE").is_ok_and(|v| v.trim() == "0");
        tracing::info!(
            on,
            low_mb = COMMIT_LOW_BYTES >> 20,
            resume_mb = COMMIT_RESUME_BYTES >> 20,
            "host pipeline workers: while Windows' commit headroom is low only {THROTTLED_WORKERS} (and the urgent ones) \
             compile (LARP_COMPILE_THROTTLE=0: all of them)"
        );
        on
    })
}

/// Whether non-urgent worker `index` waits with `headroom` bytes of commit
/// headroom left (`None`: not known, never); `throttled`: a wait is on
/// already, so the bar is [`COMMIT_RESUME_BYTES`], not [`COMMIT_LOW_BYTES`].
fn throttle_waits(index: usize, headroom: Option<u64>, throttled: bool) -> bool {
    let Some(h) = headroom else { return false };
    let critical = if throttled { COMMIT_LOW_BYTES } else { CRITICAL_BYTES };
    if index >= 1 && h < critical {
        return true;
    }
    let bar = if throttled { COMMIT_RESUME_BYTES } else { COMMIT_LOW_BYTES };
    index >= THROTTLED_WORKERS && h < bar
}

/// Of `workers` non-urgent workers, how many compile with `headroom` bytes
/// of commit headroom ([`throttle_waits`]).
#[cfg(test)]
fn active_workers(workers: usize, headroom: Option<u64>, throttled: bool) -> usize {
    (0..workers).filter(|&i| !throttle_waits(i, headroom, throttled)).count()
}

/// The memory headroom the throttle reads: the least of Windows' commit
/// headroom (`ullAvailPageFile`) and the free physical RAM (`ullAvailPhys`).
fn avail_commit_bytes() -> Option<u64> {
    memory_status().map(|m| m.ullAvailPageFile.min(m.ullAvailPhys))
}

/// Throttle waits begun, and the milliseconds workers waited in them.
static THROTTLE_WAITS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Before non-urgent worker `index` takes its next pipeline: past the first
/// [`THROTTLED_WORKERS`], it waits while the commit headroom is low (under
/// [`COMMIT_LOW_BYTES`] until it is back to [`COMMIT_RESUME_BYTES`]). The
/// headroom is asked every 16th turn while no wait is on, every turn while
/// one is. It waits holding no pipeline (vodka 79a6612's fix: a worker that
/// waited with one taken held up whoever waited for that pipeline, at the
/// menu hold for good), and stops waiting at the end ([`STOPPED`]).
fn wait_for_commit_headroom(index: usize) -> bool {
    const SAMPLE_STRIDE: u64 = 16;
    static CHECKS: AtomicU64 = AtomicU64::new(0);
    static THROTTLED: AtomicBool = AtomicBool::new(false);
    static SAID: AtomicBool = AtomicBool::new(false);
    if index < 1 || !compile_throttle() {
        return false;
    }
    let already = THROTTLED.load(Ordering::Relaxed);
    if !already && CHECKS.fetch_add(1, Ordering::Relaxed) % SAMPLE_STRIDE != 0 {
        return false;
    }
    let Some(mut avail) = avail_commit_bytes() else { return false };
    if !throttle_waits(index, Some(avail), already) {
        return false;
    }
    THROTTLED.store(true, Ordering::Relaxed);
    THROTTLE_WAITS[0].fetch_add(1, Ordering::Relaxed);
    if !SAID.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            avail_mb = avail >> 20,
            "host pipeline workers: memory headroom (commit or free RAM) is low; only {THROTTLED_WORKERS} (one under 1 GB; \
             and the urgent ones) compile until it is back over {} MB (said once)",
            COMMIT_RESUME_BYTES >> 20
        );
    }
    let began = Instant::now();
    let mut blob_ask = false;
    while throttle_waits(index, Some(avail), true) && !STOPPED.load(Ordering::Relaxed) {
        if throttle_blob_asks() && blob_ask_waiting() {
            blob_ask = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        match avail_commit_bytes() {
            Some(next) => avail = next,
            None => break,
        }
    }
    THROTTLE_WAITS[1].fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
    // (held still, to take one ask: the throttle stays on, and the next turn looks again)
    if blob_ask {
        return true;
    }
    THROTTLED.store(false, Ordering::Relaxed);
    false
}

/// `LARP_THROTTLE_BLOB_ASKS=1` (off by default): a worker the memory throttle holds
/// ([`wait_for_commit_headroom`]) still takes a pipeline a draw or dispatch asks for whose
/// blob is known to be on disk (`super::names`): made from its blob, not compiled, it does
/// not hold the hundreds of MB of a driver compile the throttle is for. A tester's build
/// 63 start (16 GB PC, 12-21) was throttled from before its world on (1,563 MB of
/// headroom): its world's first seconds asked for some 1,000 pipelines with their blobs on
/// disk, made on the 2 urgent workers and 1 or 2 others while 2 to 3 workers waited for
/// memory, and 617 first asks waited 5 to 10 s.
fn throttle_blob_asks() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_THROTTLE_BLOB_ASKS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "LARP_THROTTLE_BLOB_ASKS: workers held for memory still make what draws ask for whose blob is on disk"
            );
        }
        on
    })
}

/// Pipelines taken past the memory throttle ([`throttle_blob_asks`]).
static PAST_THROTTLE: AtomicU64 = AtomicU64::new(0);

/// Whether `p`, queued among the asked for, would be made from its blob on disk.
fn blob_ask(p: &Pending, names: &super::names::Names) -> bool {
    p.queue_state.load(Ordering::Relaxed) == REQUESTED && names.known_on_disk(&p.key)
}

/// Whether a pipeline asked for whose blob is on disk is queued ([`throttle_blob_asks`]).
fn blob_ask_waiting() -> bool {
    let Some(names) = super::names::if_ready() else { return false };
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).requested.iter().any(|p| blob_ask(p, names))
}

/// Takes the first pipeline asked for whose blob is on disk off the queue, as
/// [`Queue::pop`] takes one ([`throttle_blob_asks`]).
fn take_blob_ask() -> Option<Arc<Pending>> {
    let names = super::names::if_ready()?;
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let at = queue.requested.iter().position(|p| blob_ask(p, names))?;
    let p = queue.requested.remove(at)?;
    p.queue_state.store(MAKING, Ordering::Relaxed);
    PAST_THROTTLE.fetch_add(1, Ordering::Relaxed);
    Some(p)
}

/// The workers take no more pipelines: the process ends
/// (`super::blobs::end`).
static STOPPED: AtomicBool = AtomicBool::new(false);

/// At the end: the workers take no more pipelines ([`STOPPED`]).
pub(crate) fn stop_workers() {
    STOPPED.store(true, Ordering::Relaxed);
}

/// Starts the workers ([`worker_count`]) on first use, and the urgent
/// workers ([`urgent_count`]), which make only the pipelines draws and
/// dispatches ask for and those the title creates in its world: a draw's
/// pipeline no longer waits for a worker to finish a background compile
/// of seconds.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let workers = worker_count();
        let urgent = urgent_count();
        for i in 0..workers + urgent {
            let is_urgent = i >= workers;
            let name = if is_urgent { format!("larp-pipelines-urgent-{}", i - workers) } else { format!("larp-pipelines-{i}") };
            // (8 MiB stacks: `super::worker_builder`)
            let spawned = super::worker_builder().name(name).spawn(move || work(is_urgent, i));
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "host pipeline workers: one not started");
            } else {
                WORKERS.fetch_add(1, Ordering::Relaxed);
                running = true;
            }
        }
        tracing::info!(
            urgent,
            background_at_most_in_the_world = background_limit(),
            background_priority = background_priority().1,
            "host pipeline workers: the urgent ones make only what draws ask for and what the title creates in its \
             world; background work (the title's creations before its world, the listed, quad mask variants made \
             ahead) at its own priority, on at most this many workers once the world is up"
        );
        running
    })
}

/// A worker's loop ([`workers`]): `urgent`, one of the urgent workers.
///
/// Each pipeline is made at the priority its class gives: normal for those
/// asked for, those the title creates in its world, and every one while
/// the title waits on its loading screen ([`wait_until_all_made`]), where
/// the workers are all it waits for; below normal for the needed ones
/// ([`C_COMPUTE`], [`C_DRAWN`], [`C_LIKELY`]); background work at
/// [`background_priority`], below the title's own threads (their floor is
/// the lowest priority, `larp_hle` placement): at below normal the
/// workers held the title's loading threads back, and a start that
/// translated every shader again stood 527 s on its loading screen before
/// its render phases (27 s warm).
fn work(urgent: bool, index: usize) {
    high_qos();
    // This thread's real handle, for [`boost`].
    // SAFETY: plain calls on our own thread; the handle is kept for the
    // process's life.
    unsafe {
        use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread};
        let mut handle: HANDLE = std::ptr::null_mut();
        if DuplicateHandle(GetCurrentProcess(), GetCurrentThread(), GetCurrentProcess(), &mut handle, 0, 0, DUPLICATE_SAME_ACCESS)
            != 0
        {
            MY_HANDLE.set(handle as usize);
        }
    }
    // Pipelines put back in a row: once every queued one was
    // looked at, the next is made whatever it waits for.
    let mut passed = 0usize;
    loop {
        // Low commit headroom: past the first two, a worker waits here, before
        // it takes a pipeline, so none is held while it waits
        // ([`wait_for_commit_headroom`]). The urgent ones never wait.
        // With `LARP_THROTTLE_BLOB_ASKS=1` a worker the throttle holds still takes what a
        // draw asks for whose blob is on disk ([`throttle_blob_asks`]).
        let mut past = None;
        if !urgent && wait_for_commit_headroom(index) {
            past = take_blob_ask();
            if past.is_none() {
                // (taken by another meanwhile: held again)
                continue;
            }
        }
        let was_past = past.is_some();
        let asked = Instant::now();
        let (p, requested, queued, class, _slot) = match past {
            Some(p) => {
                let queued = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).len();
                (p, true, queued, C_SOON, None)
            }
            None => next(urgent),
        };
        // The stages the look counted in flight, given back at the end of
        // this turn however it ends (`LARP_PIPELINE_STAGE_ONCE`; none are
        // counted for one taken past the throttle).
        let _stages = (!was_past).then(|| stage_once::Taken::new(&p));
        // The end ([`stop_workers`]): the process ends soon.
        while STOPPED.load(Ordering::Relaxed) {
            std::thread::park();
        }
        let priority = if urgent || requested || class == C_SOON || AT_PHASES.load(Ordering::Relaxed) {
            THREAD_NORMAL
        } else if class < C_BACKGROUND {
            if LEFT.load(Ordering::Relaxed) > 0 && left_normal() {
                THREAD_NORMAL
            } else if !IN_WORLD.load(Ordering::Relaxed) && !boot_below_normal() {
                // Before the render-phase loading wait begins (`AT_PHASES`), keep
                // unasked compiles below the title's `lowest` (-2) boot/loading
                // threads so they reach `frame_render_phases_create` in ~45 s
                // instead of starving for 150-260 s while still saturating idle cores.
                background_priority().0
            } else {
                THREAD_BELOW_NORMAL
            }
        } else if class == C_COMPUTE_BG && IN_WORLD.load(Ordering::Relaxed) && compute_ahead() {
            // The title's compute programs no run dispatched: one it
            // dispatches in the world first waits for its whole compile
            // (2-7 s each), so they go ahead of the fill at the floor of
            // the title's own priorities, not below it ([`compute_ahead`]).
            COMPUTE_AHEAD_MADE.fetch_add(1, Ordering::Relaxed);
            THREAD_LOWEST
        } else {
            background_priority().0
        };
        // Background work in the world (the computes ahead of it too) on the
        // processors apart from the title's, if it has its own
        // ([`free_processors`]); everything else where the process may run.
        place_worker(if IN_WORLD.load(Ordering::Relaxed) && !requested && class >= C_BACKGROUND { free_processors() } else { 0 });
        // Every time: a [`boost`] may have raised it since.
        // SAFETY: a plain call on our own thread.
        unsafe {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
            SetThreadPriority(GetCurrentThread(), priority);
        }
        let taken = *p.taken.get_or_init(Instant::now);
        let _in_flight = InFlight::new(&p);
        if !requested && release_known(&p) {
            finished(&p);
            continue;
        }
        let translating = Instant::now();
        if !requested && passed <= queued {
            match guarded(&p, || p.translations_elsewhere()) {
                Some(false) => {}
                Some(true) => {
                    put_back(&p);
                    passed += 1;
                    PUT_BACK.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                // A translation panicked: not made ([`Pending::failed`]).
                None => {
                    passed = 0;
                    finished(&p);
                    continue;
                }
            }
        }
        passed = 0;
        let began = Instant::now();
        BUSY.fetch_add(1, Ordering::Relaxed);
        let _ = guarded(&p, || p.make());
        BUSY.fetch_sub(1, Ordering::Relaxed);
        let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
        WORKER_NS[0].fetch_add(ns(began - asked), Ordering::Relaxed);
        WORKER_NS[1].fetch_add(ns(began.elapsed()), Ordering::Relaxed);
        // Its translations made here and its creation: a
        // pipeline only put back meanwhile is not slow.
        if translating.elapsed() >= SLOW_FROM {
            p.flags.fetch_or(SLOW, Ordering::Relaxed);
            tracing::info!(
                key = %p.key,
                kind = p.kind(),
                taken_ms = taken.elapsed().as_millis() as u64,
                translating_here_ms = (began - translating).as_millis() as u64,
                making_ms = began.elapsed().as_millis() as u64,
                drawn_list_rank_runs_frames = ?super::drawn::entry_of(&p.key),
                asked_at_frame = ?p.asked_at(),
                shaders = %p.described(),
                "pipeline: slow to make (taken: since a worker first took it; making: the host's \
                 creation, with any wait for a translation made elsewhere)"
            );
        }
        finished(&p);
    }
}

/// Thread priorities ([`work`]).
const THREAD_NORMAL: i32 = 0;
const THREAD_BELOW_NORMAL: i32 = -1;
const THREAD_LOWEST: i32 = -2;

/// In the world, the compute programs no list names as dispatched
/// ([`C_COMPUTE_BG`]) are taken by every worker, not only by the
/// background's few ([`background_limit`]), and whatever holds the
/// background ([`fill_held`]); at the lowest priority, the floor of the
/// title's own, where the background's is idle ([`work`]); and on the
/// processors apart from the title's where it has its own
/// ([`free_processors`]). A dispatch never is skipped: one that finds its
/// pipeline not made waits for the whole compile, made on its own thread.
/// A tester's first start of build 15 (32 processors, 24 workers): 28 of
/// its 29 waits of 100 ms or more in the world were computes (2 to 4.7 s
/// each, 6-7.5 s frames), 1.5 to 3 minutes into the world, while the
/// background's 8 workers at idle priority were still making the
/// undispatched computes ahead of them.
///
/// `LARP_PIPELINE_COMPUTE_AHEAD=0`: they are background work as the rest.
fn compute_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_PIPELINE_COMPUTE_AHEAD").is_ok_and(|v| v.trim() == "0"))
}

/// Undispatched computes ([`compute_ahead`]) made in the world.
static COMPUTE_AHEAD_MADE: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// The processors a worker is bound to by [`place_worker`] (0: the
    /// process's).
    static PLACED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Binds the calling worker to `mask`, or to the process's processors for
/// 0, if it is not bound so already.
fn place_worker(mask: u64) {
    if PLACED.get() == mask {
        return;
    }
    let to = if mask == 0 { process_processors() } else { mask };
    if to == 0 {
        return;
    }
    // SAFETY: our own thread; a mask inside the process's.
    let ok = unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadAffinityMask};
        SetThreadAffinityMask(GetCurrentThread(), to as usize)
    } != 0;
    if ok {
        PLACED.set(mask);
    }
}

/// The urgent workers ([`workers`]): `LARP_PIPELINE_URGENT_WORKERS`, 2 by
/// default (0: none, the workers alone take what draws ask for first).
fn urgent_count() -> usize {
    std::env::var("LARP_PIPELINE_URGENT_WORKERS").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(2).min(8)
}

/// The most workers on background work at once once the world is up
/// ([`C_BACKGROUND`]): `LARP_PIPELINE_BACKGROUND_WORKERS`, a quarter of
/// the logical processors by default (1 at least): background compiles
/// beside the title's threads share their cores (two threads on one core
/// each run slower) and the PC's power. Where the title's threads have
/// processors of their own, the background runs on the others
/// ([`free_processors`]). Not raised while the PC has processors to spare:
/// a tester's first start of build 15, GPU-bound at 30-33 ms a frame, went
/// to 42-48 ms (11-16 ms preparing its frames, from 4-9) while the
/// background's 8 workers at idle priority made some 60,000 quick graphics
/// pipelines in 40 s.
fn parse_background_limit(value: Option<&str>, logical: usize) -> u64 {
    match value.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(n) => n,
        None => ((logical / 4) as u64).max(1),
    }
}

fn background_limit() -> u64 {
    static LIMIT: OnceLock<u64> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        parse_background_limit(
            std::env::var("LARP_PIPELINE_BACKGROUND_WORKERS").ok().as_deref(),
            LOGICAL.load(Ordering::Relaxed),
        )
    })
}

/// The processors the title's threads are bound to (`larp_hle`'s thread
/// placement, [`set_title_processors`]); 0: nothing is bound.
static TITLE_PROCESSORS: AtomicU64 = AtomicU64::new(0);

/// `larp_hle`'s thread placement binds the title's threads (and the
/// layer's frame threads) to `mask`, the host's better cores: in the world
/// the background's pipeline work runs on the process's other processors
/// ([`free_processors`]).
pub(crate) fn set_title_processors(mask: u64) {
    TITLE_PROCESSORS.store(mask, Ordering::Relaxed);
}

/// The processors the process may run on (its affinity), read once.
fn process_processors() -> u64 {
    static MASK: OnceLock<u64> = OnceLock::new();
    *MASK.get_or_init(|| {
        let (mut allowed, mut system) = (0usize, 0usize);
        // SAFETY: our own process; two sized outputs.
        let got = unsafe {
            use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
            GetProcessAffinityMask(GetCurrentProcess(), &mut allowed, &mut system)
        };
        if got != 0 { allowed as u64 } else { 0 }
    })
}

/// The process's processors none of the title's threads is bound to: where
/// background pipeline work runs in the world ([`work`]); 0 when the
/// title's threads are not bound, or that leaves fewer than 2.
///
/// `LARP_PIPELINE_BACKGROUND_APART=0`: background work in the world runs on
/// all of the process's processors, as before.
fn free_processors() -> u64 {
    static APART: OnceLock<bool> = OnceLock::new();
    if !*APART.get_or_init(|| !std::env::var("LARP_PIPELINE_BACKGROUND_APART").is_ok_and(|v| v.trim() == "0")) {
        return 0;
    }
    let title = TITLE_PROCESSORS.load(Ordering::Relaxed);
    let free = process_processors() & !title;
    if title == 0 || free.count_ones() < 2 { 0 } else { free }
}

/// The background's workers in the world for the frame line: busy now and
/// allowed, and the undispatched computes ahead of it ([`compute_ahead`]):
/// taken so far and still queued.
pub(crate) fn background_note() -> String {
    let computes_queued = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).fifo[usize::from(C_COMPUTE_BG)]
        .iter()
        .filter(|p| p.queue_state.load(Ordering::Relaxed) == QUEUED)
        .count();
    format!(
        "background workers {} busy of {} allowed; undispatched computes ahead of it: {} taken in the world, {} queued{}",
        BACKGROUND_NOW.load(Ordering::Relaxed),
        background_limit(),
        COMPUTE_AHEAD_MADE.load(Ordering::Relaxed),
        computes_queued,
        match free_processors() {
            0 => String::new(),
            f => format!(", on processors {f:#x} apart from the title's"),
        }
    )
}

/// The priority of background work ([`work`]) and its name:
/// `LARP_PIPELINE_BACKGROUND_PRIORITY=idle` (the default), `lowest` or
/// `below` (below normal, as all non-asked work was before).
fn background_priority() -> (i32, &'static str) {
    static PRIORITY: OnceLock<(i32, &'static str)> = OnceLock::new();
    *PRIORITY.get_or_init(|| match std::env::var("LARP_PIPELINE_BACKGROUND_PRIORITY").map(|v| v.trim().to_ascii_lowercase()) {
        Ok(v) if v == "lowest" => (-2, "lowest"),
        Ok(v) if v == "below" => (THREAD_BELOW_NORMAL, "below normal"),
        _ => (-15, "idle"),
    })
}

/// The logical processors the process may run on ([`worker_count`]).
static LOGICAL: AtomicUsize = AtomicUsize::new(4);

thread_local! {
    /// A worker's own real thread handle ([`work`]), for [`InFlight`].
    static MY_HANDLE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A draw or dispatch asks for `p`, which a worker is making: that worker
/// goes to normal priority until its next pipeline ([`work`]), so a
/// background worker below the title's threads is not left behind them
/// while the title waits for it.
fn boost(p: &Arc<Pending>) {
    let held = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, handle)) = held.iter().find(|(q, _)| Arc::ptr_eq(q, p))
        && *handle != 0
    {
        // SAFETY: a worker's own real handle, never closed.
        unsafe { windows_sys::Win32::System::Threading::SetThreadPriority(*handle as _, THREAD_NORMAL) };
        BOOSTS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Workers raised by [`boost`].
static BOOSTS: AtomicU64 = AtomicU64::new(0);

/// `LARP_PIPELINE_BOOT_BELOW_NORMAL=1`: restores the previous below-normal (-1)
/// worker priority for needed pipelines before the loading screen's wait
/// (`AT_PHASES`). Off by default so the title's `lowest`-priority boot threads
/// are not starved by 12 compiling workers.
fn boot_below_normal() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_PIPELINE_BOOT_BELOW_NORMAL").is_ok_and(|v| v.trim() == "1"))
}

/// `LARP_PIPELINE_BOOST_SHARED` (on by default; `=0` or `=off` disables): a
/// draw's or dispatch's first ask for a pipeline not made also raises to normal
/// priority, until its next pipeline, every worker that holds another pipeline
/// with a shader of the asked one whose translation is not made yet
/// ([`boost_sharing`]).
fn boost_shared_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_default_on(std::env::var("LARP_PIPELINE_BOOST_SHARED").ok().as_deref());
        tracing::info!(
            on,
            "LARP_PIPELINE_BOOST_SHARED: a draw's first ask for a pipeline not made raises the workers that \
             hold a pipeline with one of its shaders not translated yet (default on; =0 to disable)"
        );
        on
    })
}

/// Whether a maker of `p` may have to wait for a translation the maker of
/// `q` makes: they share a shader whose translation is not made, or, both
/// being quad mask variants, a pixel shader whose variant's is not.
fn shares_untranslated(p: &Pending, q: &Pending) -> bool {
    p.shaders.iter().any(|s| {
        q.shaders.iter().any(|t| Arc::ptr_eq(s, t))
            && (s.translated.get().is_none()
                || (p.base.is_some() && q.base.is_some() && s.stage == "pixel" && s.quad.get().is_none()))
    })
}

/// A draw or dispatch first asks for `p`, not made ([`boost_shared_on`]):
/// the workers that hold another pipeline whose translations `p`'s maker
/// may wait for ([`shares_untranslated`]) go to normal priority until their
/// next pipeline ([`work`]).
fn boost_sharing(p: &Arc<Pending>) {
    let held = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    for (q, handle) in held.iter() {
        if *handle != 0 && !Arc::ptr_eq(q, p) && shares_untranslated(p, q) {
            // SAFETY: a worker's own real handle, never closed.
            unsafe { windows_sys::Win32::System::Threading::SetThreadPriority(*handle as _, THREAD_NORMAL) };
            BOOSTS_SHARED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Workers raised by [`boost_sharing`].
static BOOSTS_SHARED: AtomicU64 = AtomicU64::new(0);

/// The pipelines workers hold now, and each worker's handle ([`InFlight`]):
/// what the loading screen's wait leaves being made when it ends early
/// ([`wait_until_all_made`]), and whom [`boost`] raises.
static IN_FLIGHT: Mutex<Vec<(Arc<Pending>, usize)>> = Mutex::new(Vec::new());

/// A worker holds a pipeline while this lives.
struct InFlight(Arc<Pending>);

impl InFlight {
    fn new(p: &Arc<Pending>) -> InFlight {
        IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner()).push((p.clone(), MY_HANDLE.get()));
        InFlight(p.clone())
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let mut held = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = held.iter().position(|(p, _)| Arc::ptr_eq(p, &self.0)) {
            held.swap_remove(i);
        }
    }
}

/// Left being made when the loading screen's wait ended ([`LEFT_BEHIND`]),
/// and not made yet: the workers stay at normal priority meanwhile only
/// with `LARP_PIPELINE_LEFT_NORMAL=1` ([`left_normal`]).
static LEFT: AtomicU64 = AtomicU64::new(0);

/// Whether the workers stay at normal priority while pipelines left behind
/// at the loading screen's end are made (`LARP_PIPELINE_LEFT_NORMAL=1`, as
/// before). By default they go below the title's threads: a draw that asks
/// for one raises its maker anyway ([`boost`]). A tester's laptop made 4
/// left behind for 3.3 to 3.7 min into the world, none asked for, the
/// workers at normal priority all that time, and far shadows were missing
/// in that run only.
fn left_normal() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_PIPELINE_LEFT_NORMAL").is_ok_and(|v| v.trim() == "1"))
}

/// Opts the calling thread out of Windows' power throttling (EcoQoS): on
/// a hybrid CPU a throttled thread runs on the efficient cores, at their
/// lowest clocks, and Windows throttles below-normal threads of a window
/// that is not in front. `LARP_HIGH_QOS=0` leaves it to Windows.
fn high_qos() {
    if std::env::var("LARP_HIGH_QOS").is_ok_and(|v| v.trim() == "0") {
        return;
    }
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadInformation, THREAD_POWER_THROTTLING_CURRENT_VERSION,
        THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE, ThreadPowerThrottling,
    };
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    // SAFETY: the state lives across the call, its size given.
    unsafe {
        SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            (&raw const state).cast(),
            size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

/// The workers' time since the start, in ns: waiting for a pipeline to
/// make, and making them (of which the translations' and the host's are
/// `TRANSLATION_NS` and the blobs' counts). Read by [`say_drained`].
static WORKER_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: the "host pipelines: all made" line, after
/// a batch of 10 or more.
fn say_drained() {
    use super::blobs::{LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::info!(
            workers = WORKERS.load(Ordering::Relaxed),
            put_back = PUT_BACK.load(Ordering::Relaxed),
            panicked = FAILED.load(Ordering::Relaxed),
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed),
            kept_for_draws = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
            kept_compute = KEPT_COMPUTE.load(Ordering::Relaxed),
            kept_from_drawn_list = KEPT_DRAWN.load(Ordering::Relaxed),
            released_unasked = RELEASED.load(Ordering::Relaxed),
            not_made_blob_on_disk = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
            left_out_blob_known_on_disk = super::names::LEFT_OUT.load(Ordering::Relaxed),
            compiled_without_blob = %format_args!(
                "graphics {}, quad mask variants {}, mesh {}, compute {}",
                COMPILED[0].load(Ordering::Relaxed),
                COMPILED[1].load(Ordering::Relaxed),
                COMPILED[2].load(Ordering::Relaxed),
                COMPILED[3].load(Ordering::Relaxed)
            ),
            blob_names_changed = super::names::CHANGED.load(Ordering::Relaxed),
            slow_first_asks = SLOW_ASKS[0].load(Ordering::Relaxed),
            slow_first_ask_ms = SLOW_ASKS[1].load(Ordering::Relaxed),
            blobs_written_failed_queued_peak = ?super::blobs::writer_counts(),
            lasting_waits_kept = KEPT[0].load(Ordering::Relaxed),
            lasting_waits_lost = KEPT[1].load(Ordering::Relaxed),
            lasting_wait_ms = KEPT_MS.load(Ordering::Relaxed),
            created_graphics = CREATED[0].load(Ordering::Relaxed),
            created_compute = CREATED[1].load(Ordering::Relaxed),
            short_wait_episodes = SHORT[0].load(Ordering::Relaxed),
            short_wait_episode_ms = SHORT[1].load(Ordering::Relaxed),
            watchdog_feeds = FEEDS.load(Ordering::Relaxed),
            watchdog_feeds_queue_alone = FEEDS_QUEUE_ALONE.load(Ordering::Relaxed),
            resident_gb = format_args!("{:.1}", crate::host::private_resident() as f64 / 1e9),
            workers_waiting_s = WORKER_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            workers_making_s = WORKER_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            translating_s = super::TRANSLATION_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            waiting_for_translations_s =
                super::TRANSLATION_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            "host pipelines: all made"
        );
        if let Some(host) = crate::host::host() {
            host.log_video_memory("when the host pipelines are all made");
        }
        super::blobs::say_times("all made");
        say_skips();
        stage_once::say("all made");
    }
}

/// For the memory report (`crate::memreport`): the lengths of the tables.
pub(crate) fn mem_lens(out: &mut Vec<(&'static str, u64)>) {
    use crate::memreport::push;
    push(out, "pipeline_drawn", DRAWN.lock().unwrap_or_else(|e| e.into_inner()).len());
    let shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    push(out, "pipeline_shared", shared.as_ref().map_or(0, |m| m.len()));
    push(out, "pipeline_shared_made", shared.as_ref().map_or(0, |m| m.values().filter(|p| p.made.get().is_some_and(|h| h.is_some())).count()));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `LARP_PIPELINE_VARIANT_NO_WAIT`: only a quad mask variant in its first frame changes.
    #[test]
    fn keeping_past_the_memory_floor_takes_the_drawn_list_s_first_only_when_asked() {
        // Off (top 0): the floor stops keeping, as before.
        assert_eq!(admit_rule(false, false, false, 0, false, 10), Admit::Keep);
        assert_eq!(admit_rule(false, true, false, 0, false, 0), Admit::Stop);
        // On: under the floor the first `top` are kept, the rest passed over.
        assert_eq!(admit_rule(false, true, false, 1500, false, 1499), Admit::Keep);
        assert_eq!(admit_rule(false, true, false, 1500, false, 1500), Admit::Pass);
        // Past their own cap it stops.
        assert_eq!(admit_rule(false, true, false, 1500, true, 0), Admit::Stop);
        // Above the floor their cap does not count.
        assert_eq!(admit_rule(false, false, false, 1500, true, 0), Admit::Keep);
        // The cap and the commit floor stop it whatever the rank.
        assert_eq!(admit_rule(true, true, false, 1500, false, 0), Admit::Stop);
        assert_eq!(admit_rule(false, true, true, 1500, false, 0), Admit::Stop);
        assert_eq!(admit_rule(true, false, false, 1500, false, 0), Admit::Stop);
    }

    #[test]
    fn compute_neighbours_are_the_unasked_unmade_within_n_places_in_either_order() {
        assert_eq!(parse_neighbors(None), 0);
        assert_eq!(parse_neighbors(Some(" 2 ")), 2);
        assert_eq!(parse_neighbors(Some("99")), 16);
        assert_eq!(parse_neighbors(Some("x")), 0);
        let made: Vec<Arc<Pending>> = (0..6u8).map(|i| pending_undispatched_compute(&[0xc0, i], FROM_LIST)).collect();
        {
            let mut order = COMPUTE_ORDER.lock().unwrap();
            for (at, p) in made.iter().enumerate() {
                order[ORDER_LIST].push(p.clone());
                p.order_at[ORDER_LIST].store(at as u32, Ordering::Relaxed);
            }
            // The title's order puts the last one beside the first.
            order[ORDER_TITLE].push(made[0].clone());
            made[0].order_at[ORDER_TITLE].store(0, Ordering::Relaxed);
            order[ORDER_TITLE].push(made[5].clone());
            made[5].order_at[ORDER_TITLE].store(1, Ordering::Relaxed);
        }
        // One asked already is not asked again.
        made[3].asked.store(7, Ordering::Relaxed);
        let near: Vec<String> = neighbors_of(&made[2], 1).iter().map(|q| q.key.clone()).collect();
        assert_eq!(near, vec![made[1].key.clone()]);
        let near: Vec<String> = neighbors_of(&made[0], 1).iter().map(|q| q.key.clone()).collect();
        assert_eq!(near, vec![made[1].key.clone(), made[5].key.clone()]);
        let near = neighbors_of(&made[2], 2);
        assert_eq!(near.len(), 3);
        // Not placed: none.
        let alone = pending_undispatched_compute(&[0xc1], FROM_LIST);
        assert!(neighbors_of(&alone, 4).is_empty());
        // One a neighbour asked for stands with what is drawn soon.
        assert_eq!(class_of(&made[4]), C_COMPUTE_BG);
        made[4].neighbor.store(true, Ordering::Relaxed);
        assert_eq!(class_of(&made[4]), C_SOON);
        // Put first among those asked for, once; one being made is not.
        let mut queue = Queue::new();
        assert_eq!(queue.push(&made[1], REQUESTED), Some(true));
        assert_eq!(queue.push_ahead(&made[4]), Some(true));
        assert_eq!(queue.push_ahead(&made[4]), None);
        assert!(Arc::ptr_eq(&queue.requested[0], &made[4]));
        made[5].queue_state.store(MAKING, Ordering::Relaxed);
        assert_eq!(queue.push_ahead(&made[5]), None);
        let (first, asked, _) = queue.pop(C_SOON).unwrap();
        assert!(asked && Arc::ptr_eq(&first, &made[4]));
        COMPUTE_ORDER.lock().unwrap().iter_mut().for_each(Vec::clear);
    }

    #[test]
    fn variants_take_no_brief_wait_only_when_asked() {
        assert!(waits_briefly(true, false, false));
        assert!(waits_briefly(true, true, false));
        assert!(waits_briefly(true, false, true));
        assert!(!waits_briefly(true, true, true));
        for (variant, no_wait) in [(false, false), (true, false), (false, true), (true, true)] {
            assert!(!waits_briefly(false, variant, no_wait));
        }
    }

    /// `LARP_PIPELINE_DEPTH_WAIT_MS`: unset, depth-only draws wait until made (as the
    /// console, which never skips a draw); a number asks for the budget and skip of before.
    #[test]
    fn depth_only_draws_wait_until_made_unless_a_budget_is_asked() {
        assert_eq!(depth_budget_of(None), None);
        assert_eq!(depth_budget_of(Some("")), None);
        assert_eq!(depth_budget_of(Some("x")), None);
        assert_eq!(depth_budget_of(Some(" 50 ")), Some(50));
        assert_eq!(depth_budget_of(Some("0")), Some(0));
    }

    /// Depth-only waits until made take their share of the once-only waits' bounds: at most
    /// [`DEPTH_FRAME`] a frame and the bank above [`DEPTH_BANK_RESERVE`], so a draw or dispatch
    /// whose loss lasts, waited for in the frame of its first ask only, always finds some.
    #[test]
    fn depth_waits_leave_the_once_only_waits_their_reserve() {
        let s = Duration::from_secs;
        // A full bank, a fresh frame: depth 2 s, once-only 4 s.
        assert_eq!(bounded_left(s(0), LASTING_BANK, DEPTH_FRAME, DEPTH_BANK_RESERVE), s(2));
        assert_eq!(bounded_left(s(0), LASTING_BANK, LASTING_FRAME, Duration::ZERO), s(4));
        // After the depth waits took their 2 s of the frame: none left for them, 2 s for a
        // once-only wait in the same frame.
        assert_eq!(bounded_left(s(2), s(6), DEPTH_FRAME, DEPTH_BANK_RESERVE), s(0));
        assert_eq!(bounded_left(s(2), s(6), LASTING_FRAME, Duration::ZERO), s(2));
        // The bank down to its reserve (depth waits over many frames): depth gets nothing, a
        // once-only wait still its frame's 4 s.
        assert_eq!(bounded_left(s(0), DEPTH_BANK_RESERVE, DEPTH_FRAME, DEPTH_BANK_RESERVE), s(0));
        assert_eq!(bounded_left(s(0), DEPTH_BANK_RESERVE, LASTING_FRAME, Duration::ZERO), s(4));
        assert!(DEPTH_FRAME < LASTING_FRAME && DEPTH_BANK_RESERVE >= LASTING_FRAME && DEPTH_BANK_RESERVE < LASTING_BANK);
    }

    #[test]
    fn quad_mask_variants_stay_resident_only_while_commit_headroom_holds() {
        assert!(keeps_quad_variant(true, false));
        assert!(!keeps_quad_variant(true, true));
        assert!(!keeps_quad_variant(false, false));
        assert!(!keeps_quad_variant(false, true));
    }

    /// The commit guard of the drawn list's keeping (`LARP_KEEP_DRAWN_COMMIT_MB`): off unless
    /// asked, then under the floor stops it.
    #[test]
    fn the_keep_commit_floor_is_off_unless_asked() {
        assert_eq!(keep_commit_floor_from(None), 0);
        assert_eq!(keep_commit_floor_from(Some("soon")), 0);
        assert_eq!(keep_commit_floor_from(Some(" 4096 ")), 4_096_000_000);
        assert!(!commit_low(0, 0));
        assert!(!commit_low(u64::MAX, 4_096_000_000));
        assert!(commit_low(4_095_999_999, 4_096_000_000));
        assert!(!commit_low(4_096_000_000, 4_096_000_000));
    }

    /// A pipeline of one shader of `stage` with `bytes` for its container,
    /// from `origin`. Compute pipelines created by this helper stand as
    /// dispatched (`C_COMPUTE`); use [`pending_undispatched_compute`] to test
    /// undispatched background compute (`C_COMPUTE_BG`).
    fn pending(stage: &'static str, bytes: &[u8], origin: u8) -> Arc<Pending> {
        let mut p = Pending::new(vec![super::super::shader(stage, bytes)], None);
        if stage == "compute" {
            p.dispatched_compute = true;
        }
        let p = Arc::new(p);
        p.origin.store(origin, Ordering::Relaxed);
        p
    }

    fn pending_undispatched_compute(bytes: &[u8], origin: u8) -> Arc<Pending> {
        let mut p = Pending::new(vec![super::super::shader("compute", bytes)], None);
        p.dispatched_compute = false;
        let p = Arc::new(p);
        p.origin.store(origin, Ordering::Relaxed);
        p
    }

    fn drain(q: &mut Queue, upto: u8) -> Vec<(String, bool)> {
        std::iter::from_fn(|| q.pop(upto)).map(|(p, asked, _)| (p.key.clone(), asked)).collect()
    }

    #[test]
    fn classes_come_out_in_order() {
        let mut q = Queue::new();
        let list = pending("pixel", b"classes: listed", FROM_LIST);
        let variant_like = pending("pixel", b"classes: listed 2", FROM_LIST);
        let title = pending("pixel", b"classes: created", FROM_TITLE);
        let compute = pending("compute", b"classes: compute", FROM_LIST);
        let asked = pending("pixel", b"classes: asked", FROM_LIST);
        for p in [&list, &variant_like, &title, &compute, &asked] {
            assert_eq!(q.push(p, QUEUED), Some(true));
        }
        assert_eq!(q.push(&asked, REQUESTED), Some(false));
        assert_eq!(
            drain(&mut q, C_VARIANT),
            vec![
                (asked.key.clone(), true),
                (compute.key.clone(), false),
                (title.key.clone(), false),
                (list.key.clone(), false),
                (variant_like.key.clone(), false),
            ]
        );
    }

    #[test]
    fn a_listed_one_the_title_creates_moves_ahead_once() {
        let mut q = Queue::new();
        let first = pending("pixel", b"promotion: first listed", FROM_LIST);
        let listed = pending("pixel", b"promotion: listed", FROM_LIST);
        assert_eq!(q.push(&first, QUEUED), Some(true));
        assert_eq!(q.push(&listed, QUEUED), Some(true));
        // Created by the title: into its class, ahead of the listed.
        listed.origin.fetch_or(FROM_TITLE, Ordering::Relaxed);
        assert_eq!(q.push(&listed, QUEUED), Some(false));
        // Again: nothing changes.
        assert_eq!(q.push(&listed, QUEUED), None);
        // Taken once; its entry among the listed is passed over.
        assert_eq!(drain(&mut q, C_VARIANT), vec![(listed.key.clone(), false), (first.key.clone(), false)]);
    }

    #[test]
    fn urgent_and_held_back_workers_take_only_their_classes() {
        let mut q = Queue::new();
        let listed = pending("pixel", b"limits: listed", FROM_LIST);
        let compute = pending("compute", b"limits: compute", FROM_LIST);
        q.push(&listed, QUEUED);
        q.push(&compute, QUEUED);
        // An urgent worker: nothing asked for.
        assert!(q.pop(C_SOON).is_none());
        // A worker held back from background work: the compute one only.
        assert_eq!(drain(&mut q, C_DRAWN), vec![(compute.key.clone(), false)]);
        assert_eq!(drain(&mut q, C_VARIANT), vec![(listed.key.clone(), false)]);
    }

    #[test]
    fn the_needed_are_those_asked_for_and_of_the_needed_classes() {
        let mut q = Queue::new();
        let listed = pending("pixel", b"needed: listed", FROM_LIST);
        let title = pending("pixel", b"needed: created", FROM_TITLE);
        let compute = pending("compute", b"needed: compute", FROM_LIST);
        let asked = pending("pixel", b"needed: asked", FROM_LIST);
        for p in [&listed, &title, &compute, &asked] {
            q.push(p, QUEUED);
        }
        let needed = |p: &Arc<Pending>| p.needed.load(Ordering::Relaxed);
        assert!(!needed(&listed) && !needed(&title) && !needed(&asked));
        assert!(needed(&compute));
        // Asked for: needed from then on.
        q.push(&asked, REQUESTED);
        assert!(needed(&asked));
    }

    #[test]
    fn the_likely_rules_are_read_from_their_names() {
        assert_eq!(parse_likely(""), (0, vec![]));
        assert_eq!(parse_likely("0"), (0, vec![]));
        assert_eq!(parse_likely("off"), (0, vec![]));
        assert_eq!(parse_likely("drawn"), (LIKELY_DRAWN, vec![]));
        assert_eq!(parse_likely(" Mesh , shaders "), (LIKELY_MESH | LIKELY_SHADERS, vec![]));
        assert_eq!(parse_likely("lasting,,drawn"), (LIKELY_LASTING | LIKELY_DRAWN, vec![]));
        assert_eq!(parse_likely("few,mesh"), (LIKELY_FEW | LIKELY_MESH, vec![]));
        assert_eq!(parse_likely("1"), (LIKELY_ALL, vec![]));
        assert_eq!(parse_likely("all"), (LIKELY_ALL, vec![]));
        // `first` is an order of making, not a sign of what is drawn: named
        // by its own word only.
        assert_eq!(parse_likely("first"), (LIKELY_FIRST, vec![]));
        assert_eq!(parse_likely("few, First"), (LIKELY_FEW | LIKELY_FIRST, vec![]));
        assert_eq!(LIKELY_ALL & LIKELY_FIRST, 0);
        assert_eq!(parse_likely("all,first"), (LIKELY_ALL | LIKELY_FIRST, vec![]));
        // A word that names no rule is given back and sets none.
        assert_eq!(parse_likely("mesh,meshes"), (LIKELY_MESH, vec!["meshes".to_owned()]));
        assert_eq!(parse_likely("yes"), (0, vec!["yes".to_owned()]));
    }

    #[test]
    fn a_pipeline_is_likely_by_the_rules_set_only() {
        let drawn = Facts { drawn: true, ..Facts::default() };
        let shaders = Facts { shaders_drawn: true, ..Facts::default() };
        let mesh = Facts { mesh: true, ..Facts::default() };
        let lasting = Facts { lasting: true, ..Facts::default() };
        let few = Facts { few: true, ..Facts::default() };
        // No rule set: nothing is likely, whatever is known of it.
        let every = Facts { drawn: true, shaders_drawn: true, mesh: true, lasting: true, ..Facts::default() };
        assert_eq!(likely(0, every), 0);
        assert_eq!(likely(LIKELY_ALL, every), LIKELY_ALL & !LIKELY_FEW);
        // The `few` rule is for the pipelines with no mesh stage.
        assert_eq!(likely(LIKELY_ALL, Facts { few: true, ..every }), LIKELY_ALL & !LIKELY_FEW);
        assert_eq!(likely(LIKELY_ALL, Facts { few: true, mesh: false, ..every }), LIKELY_ALL & !LIKELY_MESH);
        // Each rule names its own.
        for (rule, facts) in
            [(LIKELY_DRAWN, drawn), (LIKELY_SHADERS, shaders), (LIKELY_MESH, mesh), (LIKELY_LASTING, lasting), (LIKELY_FEW, few)]
        {
            assert_eq!(likely(rule, facts), rule);
            assert_eq!(likely(LIKELY_ALL & !rule, facts), 0);
            assert_eq!(likely(rule, Facts::default()), 0);
        }
        // Compute pipelines and the drawn list's kept stand in earlier classes.
        assert_eq!(likely(LIKELY_ALL, Facts { compute: true, ..every }), 0);
        assert_eq!(likely(LIKELY_ALL, Facts { ranked: true, ..every }), 0);
        // A quad mask variant is likely only as one drawn itself, or lasting.
        assert_eq!(likely(LIKELY_ALL, Facts { variant: true, ..shaders }), 0);
        assert_eq!(likely(LIKELY_ALL, Facts { variant: true, ..mesh }), 0);
        assert_eq!(likely(LIKELY_ALL, Facts { variant: true, ..few }), 0);
        assert_eq!(likely(LIKELY_ALL, Facts { variant: true, ..drawn }), LIKELY_DRAWN);
        assert_eq!(likely(LIKELY_ALL, Facts { variant: true, ..lasting }), LIKELY_LASTING);
    }

    #[test]
    fn the_first_rule_names_the_first_pipeline_of_each_set_of_shaders() {
        // By its own word only: `all` does not name it.
        let first = Facts { first: true, ..Facts::default() };
        assert_eq!(likely(LIKELY_FIRST, first), LIKELY_FIRST);
        assert_eq!(likely(LIKELY_ALL, first), 0);
        assert_eq!(likely(LIKELY_ALL | LIKELY_FIRST, first), LIKELY_FIRST);
        assert_eq!(likely(LIKELY_FIRST, Facts::default()), 0);
        // With a mesh stage or without, and beside the other rules.
        assert_eq!(likely(LIKELY_FIRST | LIKELY_MESH, Facts { mesh: true, ..first }), LIKELY_FIRST | LIKELY_MESH);
        assert_eq!(likely(LIKELY_FIRST | LIKELY_FEW, Facts { few: true, ..first }), LIKELY_FIRST | LIKELY_FEW);
        // Not a quad mask variant, nor one of an earlier class.
        assert_eq!(likely(LIKELY_FIRST, Facts { variant: true, ..first }), 0);
        assert_eq!(likely(LIKELY_FIRST, Facts { compute: true, ..first }), 0);
        assert_eq!(likely(LIKELY_FIRST, Facts { ranked: true, ..first }), 0);
        // Among the first of the background work, before the `mesh` rule's.
        assert_eq!(fill_tier(LIKELY_FIRST), 0);
        assert_eq!(fill_tier(LIKELY_FIRST | LIKELY_MESH), 0);

        // The first key noted with a set of shaders is its first, and stays
        // it whatever is noted after and however often it is asked.
        let set = |vertex: &str, pixel: &str| shader_set([("vertex", vertex), ("pixel", pixel)].into_iter());
        let mut firsts = HashMap::new();
        assert!(first_of_set(&mut firsts, set("v1", "p1"), "a"));
        assert!(!first_of_set(&mut firsts, set("v1", "p1"), "b"));
        assert!(!first_of_set(&mut firsts, set("v1", "p1"), "c"));
        assert!(first_of_set(&mut firsts, set("v1", "p1"), "a"));
        // The shaders in another order are the same set; one other shader
        // makes another.
        assert!(!first_of_set(&mut firsts, shader_set([("pixel", "p1"), ("vertex", "v1")].into_iter()), "d"));
        assert!(first_of_set(&mut firsts, set("v1", "p2"), "b"));
        assert!(first_of_set(&mut firsts, set("v2", "p1"), "c"));
        assert!(!first_of_set(&mut firsts, set("v2", "p1"), "a"));
        assert_eq!(firsts.len(), 3);
    }

    #[test]
    fn the_likely_come_out_before_the_background_and_are_needed() {
        let mut q = Queue::new();
        let listed = pending("pixel", b"likely: listed", FROM_LIST);
        let title = pending("pixel", b"likely: created", FROM_TITLE);
        let likely_listed = pending("mesh", b"likely: listed, likely", FROM_LIST);
        let likely_title = pending("mesh", b"likely: created, likely", FROM_TITLE);
        let compute = pending("compute", b"likely: compute", FROM_LIST);
        likely_listed.likely.store(LIKELY_MESH, Ordering::Relaxed);
        likely_title.likely.store(LIKELY_SHADERS, Ordering::Relaxed);
        for p in [&listed, &title, &likely_listed, &likely_title, &compute] {
            assert_eq!(q.push(p, QUEUED), Some(true));
        }
        let needed = |p: &Arc<Pending>| p.needed.load(Ordering::Relaxed);
        assert!(needed(&likely_listed) && needed(&likely_title) && needed(&compute));
        assert!(!needed(&listed) && !needed(&title));
        assert_eq!(likely_listed.class.load(Ordering::Relaxed), C_LIKELY);
        // A worker held back from background work takes the likely ones too.
        assert_eq!(
            drain(&mut q, C_BACKGROUND - 1),
            vec![(compute.key.clone(), false), (likely_listed.key.clone(), false), (likely_title.key.clone(), false)]
        );
        assert_eq!(drain(&mut q, C_VARIANT), vec![(title.key.clone(), false), (listed.key.clone(), false)]);
    }

    #[test]
    fn one_found_likely_while_queued_moves_ahead_once() {
        let mut q = Queue::new();
        let first = pending("pixel", b"found likely: first listed", FROM_LIST);
        let later = pending("pixel", b"found likely: listed later", FROM_LIST);
        let title = pending("pixel", b"found likely: created", FROM_TITLE);
        for p in [&title, &first, &later] {
            assert_eq!(q.push(p, QUEUED), Some(true));
        }
        assert!(!later.needed.load(Ordering::Relaxed));
        // Judged again and found likely ([`promote_likely`]): into its class.
        later.likely.store(LIKELY_SHADERS, Ordering::Relaxed);
        assert_eq!(q.push(&later, QUEUED), Some(false));
        assert!(later.needed.load(Ordering::Relaxed));
        assert_eq!(later.class.load(Ordering::Relaxed), C_LIKELY);
        // Again: nothing changes.
        assert_eq!(q.push(&later, QUEUED), None);
        // Taken once, ahead of the title's and the listed; its entry among
        // the listed is passed over.
        assert_eq!(
            drain(&mut q, C_VARIANT),
            vec![(later.key.clone(), false), (title.key.clone(), false), (first.key.clone(), false)]
        );
    }

    #[test]
    fn the_first_of_the_background_come_out_by_tier_before_the_rest_of_it() {
        // The `mesh` rule alone stands behind the others.
        assert_eq!(fill_tier(LIKELY_MESH), 1);
        for met in [LIKELY_DRAWN, LIKELY_SHADERS, LIKELY_LASTING, LIKELY_FEW, LIKELY_MESH | LIKELY_SHADERS, LIKELY_ALL] {
            assert_eq!(fill_tier(met), 0);
        }
        let mut q = Queue::new();
        let title = pending("pixel", b"fill: created", FROM_TITLE);
        let mesh = pending("mesh", b"fill: mesh", FROM_TITLE);
        let shaders = pending("pixel", b"fill: shaders", FROM_LIST);
        let both = pending("mesh", b"fill: mesh and shaders", FROM_LIST);
        let likely = pending("mesh", b"fill: likely too", FROM_LIST);
        mesh.fill.store(LIKELY_MESH, Ordering::Relaxed);
        shaders.fill.store(LIKELY_SHADERS, Ordering::Relaxed);
        both.fill.store(LIKELY_MESH | LIKELY_SHADERS, Ordering::Relaxed);
        likely.fill.store(LIKELY_MESH, Ordering::Relaxed);
        likely.likely.store(LIKELY_LASTING, Ordering::Relaxed);
        for p in [&title, &mesh, &shaders, &both, &likely] {
            assert_eq!(q.push(p, QUEUED), Some(true));
        }
        assert_eq!(q.len(), 5);
        // Background work still: not needed by the loading screen's wait,
        // and not taken by a worker held back from the background.
        let needed = |p: &Arc<Pending>| p.needed.load(Ordering::Relaxed);
        assert!(needed(&likely));
        assert!(!needed(&mesh) && !needed(&shaders) && !needed(&both) && !needed(&title));
        assert_eq!(mesh.class.load(Ordering::Relaxed), C_FIRST);
        assert_eq!(likely.class.load(Ordering::Relaxed), C_LIKELY);
        assert_eq!(drain(&mut q, C_BACKGROUND - 1), vec![(likely.key.clone(), false)]);
        // The first tier in the order queued, then the `mesh` rule's, then
        // the rest of the background.
        assert_eq!(
            drain(&mut q, C_VARIANT),
            vec![
                (shaders.key.clone(), false),
                (both.key.clone(), false),
                (mesh.key.clone(), false),
                (title.key.clone(), false),
            ]
        );
    }

    #[test]
    fn one_of_the_first_found_of_the_earlier_tier_is_queued_there_and_taken_once() {
        let mut q = Queue::new();
        let mesh = pending("mesh", b"fill tier: mesh, then of drawn shaders", FROM_LIST);
        let other = pending("mesh", b"fill tier: mesh", FROM_LIST);
        let shaders = pending("pixel", b"fill tier: shaders", FROM_LIST);
        mesh.fill.store(LIKELY_MESH, Ordering::Relaxed);
        other.fill.store(LIKELY_MESH, Ordering::Relaxed);
        shaders.fill.store(LIKELY_SHADERS, Ordering::Relaxed);
        for p in [&mesh, &other, &shaders] {
            assert_eq!(q.push(p, QUEUED), Some(true));
        }
        // Judged again ([`promote_likely`]): its shaders are drawn ones.
        mesh.fill.store(LIKELY_MESH | LIKELY_SHADERS, Ordering::Relaxed);
        q.push_queued(&mesh);
        assert_eq!(
            drain(&mut q, C_VARIANT),
            vec![(shaders.key.clone(), false), (mesh.key.clone(), false), (other.key.clone(), false)]
        );
    }

    #[test]
    fn a_maker_waits_for_a_shared_shader_not_translated_yet() {
        let shared_shader = super::super::shader("pixel", b"boost: the shared pixel shader");
        let vertex_a = super::super::shader("vertex", b"boost: vertex a");
        let vertex_b = super::super::shader("vertex", b"boost: vertex b");
        let a = Arc::new(Pending::new(vec![vertex_a.clone(), shared_shader.clone()], None));
        let b = Arc::new(Pending::new(vec![vertex_b.clone(), shared_shader.clone()], None));
        let apart = pending("pixel", b"boost: one with no shader of theirs", FROM_LIST);
        // The shared shader is not translated: either maker may wait for the other's.
        assert!(shares_untranslated(&a, &b));
        assert!(shares_untranslated(&b, &a));
        assert!(!shares_untranslated(&a, &apart));
        assert!(!shares_untranslated(&apart, &b));
        // Its translation is made (here: found not to translate): no wait.
        // The shaders they do not share do not count.
        assert!(shared_shader.translated.set(None).is_ok());
        assert!(!shares_untranslated(&a, &b));
        // Two quad mask variants also wait for the pixel shader's variant.
        let (qa, qb) = (Pending::quad_of(&a), Pending::quad_of(&b));
        assert!(shares_untranslated(&qa, &qb));
        // A variant and a pipeline that is none: only the program itself.
        assert!(!shares_untranslated(&qa, &b));
        assert!(!shares_untranslated(&a, &qb));
        assert!(shared_shader.quad.set(None).is_ok());
        assert!(!shares_untranslated(&qa, &qb));
        // The tests' environment leaves the cold-start default on.
        assert!(boost_shared_on());
    }

    #[test]
    fn the_background_is_held_for_needed_pipelines_and_for_memory_only_as_set() {
        // Neither switch: never, whatever is needed and however little is free.
        assert_eq!(held(false, 5, 0, 0), None);
        // Yielding: while one needed pipeline is queued or being made.
        assert_eq!(held(true, 1, 0, u64::MAX), Some(Held::ForNeeded));
        assert_eq!(held(true, 0, 0, u64::MAX), None);
        // The floor: while less than it is available.
        assert_eq!(held(false, 3, 4096, 4095), Some(Held::ForMemory));
        assert_eq!(held(false, 3, 4096, 4096), None);
        // Both: the needed are said first.
        assert_eq!(held(true, 2, 4096, 100), Some(Held::ForNeeded));
        assert_eq!(held(true, 0, 4096, 100), Some(Held::ForMemory));
        // Default: yields to needed is on, memory floor is off (0).
        assert_eq!(fill_holds(), (true, 0));
    }

    #[test]
    fn the_progress_of_the_needed_is_what_is_made_of_the_most_left_at_once() {
        assert_eq!(needed_share(0, 0), 1.0);
        assert_eq!(needed_share(4000, 4000), 0.0);
        assert_eq!(needed_share(1000, 4000), 0.75);
        assert_eq!(needed_share(0, 4000), 1.0);
        // More left than the most seen (a reading between two of them): none made.
        assert_eq!(needed_share(5000, 4000), 0.0);
        // The loading screen waits for the needed pipelines only by default (12-13, with skipped draws on),
        // and its progress is then of the needed ones.
        assert_eq!(waits_for_needed_only(), skip_on());
        assert_eq!(progress_of_needed(), waits_for_needed_only());
    }

    #[test]
    fn the_drawn_list_takes_compute_pipelines_only_as_set() {
        // Graphics and mesh pipelines, when the list is recorded.
        assert!(for_the_drawn_list(true, false, false));
        assert!(!for_the_drawn_list(true, true, false));
        assert!(!for_the_drawn_list(false, false, false));
        // With compute recording on: compute pipelines too, never with the list off.
        assert!(for_the_drawn_list(true, true, true));
        assert!(!for_the_drawn_list(false, true, true));
        // Default cold-start set records dispatched compute pipelines.
        assert!(records_compute());
    }

    #[test]
    fn a_listed_variant_is_queued_by_its_target_set_or_only_as_asked_for() {
        // Non-exact: every pipeline of a target set a variant was drawn
        // with, whether a draw asked for its own variant or not.
        assert!(variant_listed(false, false, true));
        assert!(variant_listed(false, true, true));
        assert!(!variant_listed(false, false, false));
        assert!(!variant_listed(false, true, false));
        // Exact: only the pipelines a draw asked a variant of.
        assert!(variant_listed(true, true, true));
        assert!(variant_listed(true, true, false));
        assert!(!variant_listed(true, false, true));
        assert!(!variant_listed(true, false, false));
        // Default cold-start set enables exact quad mask variants.
        assert!(variants_exact());
    }

    #[test]
    fn few_pipelines_have_a_pipeline_s_shaders_by_their_count() {
        // The same shaders name the same set in whatever order, others another.
        let set = shader_set([("vertex", "aa"), ("pixel", "bb")].into_iter());
        assert_eq!(set, shader_set([("pixel", "bb"), ("vertex", "aa")].into_iter()));
        assert_ne!(set, shader_set([("vertex", "aa"), ("pixel", "cc")].into_iter()));
        assert_ne!(set, shader_set([("vertex", "aa")].into_iter()));
        // The stage is part of it: the same container as another stage's is another set.
        assert_ne!(shader_set([("vertex", "aa")].into_iter()), shader_set([("pixel", "aa")].into_iter()));
        // Few: from one up to the most allowed; none counted are not few.
        assert!(!few(0, 8));
        assert!(few(1, 8));
        assert!(few(8, 8));
        assert!(!few(9, 8));
        assert!(!few(150, 8));
        assert!(few(1, 1));
        assert!(!few(2, 1));
        // Counted as the pipelines are seen: a set the title creates with
        // many states is few until its ninth, which is why the rule is
        // judged only once they are all counted.
        let mut sizes: HashMap<String, u32> = HashMap::new();
        let many = shader_set([("vertex", "many"), ("pixel", "states")].into_iter());
        let one = shader_set([("vertex", "one"), ("pixel", "state")].into_iter());
        for seen in 1..=102u32 {
            *sizes.entry(many.clone()).or_default() += 1;
            assert_eq!(few(sizes[&many], 8), seen <= 8);
        }
        *sizes.entry(one.clone()).or_default() += 1;
        assert!(few(sizes[&one], 8));
        assert!(!few(sizes[&many], 8));
        // Default fill rules include `few` with max 8.
        assert_eq!(rules_read() & LIKELY_FEW, LIKELY_FEW);
        assert_eq!(few_max(), 8);
    }

    #[test]
    fn cold_start_defaults_and_opt_out_parsing() {
        assert!(parse_default_on(None));
        assert!(parse_default_on(Some("1")));
        assert!(parse_default_on(Some("on")));
        assert!(!parse_default_on(Some("0")));
        assert!(!parse_default_on(Some("off")));
        assert!(!parse_default_on(Some(" OFF ")));

        // Rules default only when unset; explicit 0/off/empty clears them.
        assert_eq!(parse_rules_or_default(None, LIKELY_LASTING), (LIKELY_LASTING, vec![]));
        assert_eq!(parse_rules_or_default(Some("0"), LIKELY_LASTING), (0, vec![]));
        assert_eq!(parse_rules_or_default(Some("off"), LIKELY_LASTING), (0, vec![]));
        assert_eq!(parse_rules_or_default(Some(""), LIKELY_LASTING), (0, vec![]));
        assert_eq!(parse_rules_or_default(Some("depth"), LIKELY_LASTING), (LIKELY_DEPTH, vec![]));
        assert_eq!(LIKELY_ALL & LIKELY_DEPTH, 0);

        // Live defaults match the safe cold-start set.
        assert_eq!(likely_rules(), LIKELY_LASTING);
        assert_eq!(fill_rules(), LIKELY_FEW | LIKELY_FIRST);
        assert!(compute_dispatched_only());
        assert!(!boot_below_normal());

        // `lasting` does NOT match general depth-only pipelines; `depth` is separate.
        let depth_only_facts = Facts { depth: true, ..Facts::default() };
        assert_eq!(likely(LIKELY_LASTING, depth_only_facts), 0);
        assert_eq!(likely(LIKELY_ALL, depth_only_facts), 0);
        assert_eq!(likely(LIKELY_DEPTH, depth_only_facts), LIKELY_DEPTH);
        assert_eq!(likely(LIKELY_DEPTH, Facts { variant: true, depth: true, ..Facts::default() }), 0);

        // Unranked non-lasting graphics/mesh pipelines keep their normal classes when unflagged.
        let mesh = pending("mesh", b"default rule: mesh", FROM_TITLE);
        assert!(!mesh.drawn_any);
        assert_eq!(mesh.likely.load(Ordering::Relaxed), 0);
        assert_eq!(mesh.fill.load(Ordering::Relaxed), 0);
        assert_eq!(class_of(&mesh), C_TITLE);
        assert_eq!(class_of(&pending("mesh", b"default rule: listed mesh", FROM_LIST)), C_LIST);
    }

    #[test]
    fn undispatched_compute_is_background_first_and_promotes_on_ask() {
        let mut q = Queue::new();
        let disp = pending("compute", b"disp: compute dispatched", FROM_LIST);
        let undisp = pending_undispatched_compute(b"disp: compute undispatched", FROM_LIST);
        let first = pending("pixel", b"disp: fill first", FROM_LIST);
        first.fill.store(LIKELY_FIRST, Ordering::Relaxed);
        let title = pending("pixel", b"disp: title", FROM_TITLE);
        for p in [&title, &first, &undisp, &disp] {
            assert_eq!(q.push(p, QUEUED), Some(true));
        }
        // Dispatched compute is needed and never blob-only; undispatched is background, and
        // blob-only (left out at a start with its blob on disk) only when not every compute
        // is kept.
        assert_eq!(class_of(&disp), C_COMPUTE);
        assert_eq!(class_of(&undisp), C_COMPUTE_BG);
        assert!(disp.needed.load(Ordering::Relaxed));
        assert!(!undisp.needed.load(Ordering::Relaxed));
        assert!(!for_blob_only(&disp));
        assert_eq!(for_blob_only(&undisp), !keep_all_computes());
        // Workers held back from background take only dispatched compute.
        assert_eq!(drain(&mut q, C_BACKGROUND - 1), vec![(disp.key.clone(), false)]);
        // Background drains undispatched compute BEFORE `C_FIRST` and `C_TITLE`.
        assert_eq!(
            drain(&mut q, C_VARIANT),
            vec![(undisp.key.clone(), false), (first.key.clone(), false), (title.key.clone(), false)]
        );
        // Asking for an undispatched compute promotes it to needed immediately.
        let mut q2 = Queue::new();
        let undisp2 = pending_undispatched_compute(b"disp: compute asked later", FROM_LIST);
        assert_eq!(q2.push(&undisp2, QUEUED), Some(true));
        assert!(!undisp2.needed.load(Ordering::Relaxed));
        assert_eq!(q2.push(&undisp2, REQUESTED), Some(false));
        assert!(undisp2.needed.load(Ordering::Relaxed));
        assert_eq!(drain(&mut q2, C_SOON), vec![(undisp2.key.clone(), true)]);
    }

    #[test]
    fn world_fill_defaults_to_compute_and_stops_speculative_graphics_in_world() {
        assert_eq!(parse_world_fill(None), WorldFill::Compute);
        assert_eq!(parse_world_fill(Some("")), WorldFill::Compute);
        assert_eq!(parse_world_fill(Some("all")), WorldFill::All);
        assert_eq!(parse_world_fill(Some("1")), WorldFill::All);
        assert_eq!(parse_world_fill(Some("compute")), WorldFill::Compute);
        assert_eq!(parse_world_fill(Some("off")), WorldFill::Off);
        assert_eq!(parse_world_fill(Some("0")), WorldFill::Off);

        // Before world loads, normal workers can still drain up to C_VARIANT.
        assert_eq!(next_upto(false, false, true, false, WorldFill::Compute), C_VARIANT);
        // Urgent workers always stay capped at C_SOON.
        assert_eq!(next_upto(true, true, true, true, WorldFill::All), C_SOON);
        // In the world with default Compute mode: stops at C_COMPUTE_BG, never drains 81k C_FIRST..C_VARIANT.
        assert_eq!(next_upto(false, true, true, true, WorldFill::Compute), C_COMPUTE_BG);
        assert_eq!(next_upto(false, true, true, false, WorldFill::Compute), C_COMPUTE_BG);
        assert_eq!(next_upto(false, true, false, false, WorldFill::Compute), C_BACKGROUND - 1);
        // In the world with Off mode: skips all background classes even if ahead=true.
        assert_eq!(next_upto(false, true, true, true, WorldFill::Off), C_BACKGROUND - 1);
        // In the world with All mode: drains C_VARIANT when bg_open, C_COMPUTE_BG when ahead only.
        assert_eq!(next_upto(false, true, true, true, WorldFill::All), C_VARIANT);
        assert_eq!(next_upto(false, true, false, true, WorldFill::All), C_COMPUTE_BG);
        assert_eq!(next_upto(false, true, false, false, WorldFill::All), C_BACKGROUND - 1);
    }

    #[test]
    fn background_limit_and_fill_free_mb_honor_explicit_zero() {
        assert_eq!(parse_background_limit(None, 20), 5);
        assert_eq!(parse_background_limit(None, 2), 1);
        assert_eq!(parse_background_limit(Some("0"), 20), 0);
        assert_eq!(parse_background_limit(Some(" 3 "), 20), 3);

        assert_eq!(parse_fill_free_mb(None), DEFAULT_FILL_FREE_MB);
        assert_eq!(parse_fill_free_mb(Some("0")), 0);
        assert_eq!(parse_fill_free_mb(Some("2048")), 2048);
    }
}
