//! `LARP_PIPELINE_STAGE_ONCE=1`: no background pipeline is begun while one
//! of its stages is being compiled. A worker that would take a pipeline of
//! the drawn list ([`C_DRAWN`]) or of the background ([`C_BACKGROUND`] on)
//! one of whose stages ([`keys`]) is held by a creation now under way and
//! has no ended creation yet leaves it queued and takes the next one free of
//! that ([`Queue::pop_free`]); the one left is taken once that creation has
//! ended. Off by default: unset, the workers take from the queue as before
//! (`Queue::pop`), and nothing here is counted or kept.
//!
//! Why: the host's driver compiles a pipeline's shaders at the first
//! creation that has them, keeps the compiled code per stage, and makes
//! every further state of them from it: on one card and driver
//! (`larp variant-bench`, 87 sets of shaders and their 1,759 pipelines, one
//! thread, cold cache) the first took 48 ms at the median with a vertex
//! stage and 332 ms with a mesh stage, each further state 0.5 ms and 2.3 ms.
//! But only once that first creation has ended: twelve states of one cold
//! set on twelve threads at once were each compiled in full (9.9 to 10.9
//! times the CPU of one compile), and so was one pipeline twelve times at
//! once. The list has a set's states next to each other, so the workers take
//! them together: the list's first 5,000 records took 4.5 to 4.9 s on 12
//! workers in the list's order and 1.3 s with one pipeline per set first. A
//! model of a first start (101,705 pipelines, 12 workers, the bench's costs):
//! 950 s in today's order, 761 s (-20 %) with this guard and no other change
//! of order, 740 s with `LARP_PIPELINE_FILL_FIRST=first` as well.
//!
//! It is not `LARP_PIPELINE_SAME_NAME_ONCE`: that one passes a pipeline over
//! for good while another of its name (the same code and state) is compiled,
//! its blob then serving both; this one only defers, because another state
//! has another name and must still be made, in milliseconds once its stages
//! are compiled.
//!
//! - A stage is a shader container (the `Shader` every pipeline with its
//!   bytes shares: its stage and hash), a quad mask variant's pixel shader
//!   as that variant (another translation), and the pixel stage a quad mask
//!   variant adds where its pipeline has none, by the stage it is made from.
//! - In flight ([`Stages`]): a worker holds a pipeline's stages from the
//!   look that takes it to the end of its turn with it ([`Taken`]: its
//!   translations, the check of its blob, a put back, its creation), and
//!   every maker, title threads too, from the start of its creation to its
//!   end ([`Creation`]). Done: a creation with them ended, made from a blob
//!   or compiled, refused, failed or panicked; not one passed over for its
//!   blob on disk, which compiled nothing (the next pipeline with the stages
//!   is then the one that compiles them). So nothing waits for a stage no
//!   one is compiling.
//! - Never held back: what a draw or dispatch asks for (taken first by every
//!   worker and the urgent ones, or made by the asking title thread through
//!   `claim` in its waits, the lasting and depth-only ones' too), what the
//!   title creates in its world ([`C_SOON`]), compute pipelines (one per
//!   shader; [`C_COMPUTE`](super::C_COMPUTE)) and the likely
//!   ([`C_LIKELY`](super::C_LIKELY)). Their creations still hold their
//!   stages, so the background waits for them.
//! - The look-ahead is bounded ([`ahead`], 256 entries a class): the queue's
//!   lock is the one a draw's ask takes. Past consecutive pipelines of one
//!   set it costs a comparison of their shaders each.
//! - With every queued pipeline in the look-ahead of every class held back,
//!   the worker waits, as one that finds the queue empty, on the same signal
//!   ([`super::next`]), woken when a held stage is released ([`wake`]), and
//!   takes the first held one anyway once it has waited [`WAIT`]. Not taken
//!   at once: the queue's end and the families of 102 to 150 states of one
//!   set (10 of the bench's 87) fill a look-ahead with one set, and a worker
//!   that compiles the same stages beside the one under way gains nothing in
//!   time (the same compile, run twice, side by side) and takes a processor
//!   from the others; waiting, it takes that set's next state in
//!   milliseconds once the first has ended. Bounded, so that a long compile
//!   or a hold never released cannot keep the queue from draining: a worker
//!   waits only while a creation holds a stage (that maker is making it,
//!   not waiting), and a pipeline taken anyway ends that stage's wait for
//!   every other when its own creation ends. The loading screen's wait
//!   (`wait_until_all_made`) ends as the queue drains, as before.
//! - Counted, and said in the "all made" line's company ([`say`]): the pops
//!   that took a pipeline past held-back ones, those that took a held-back
//!   one anyway, and the workers' waits.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::{
    AVAILABLE, C_DRAWN, C_FIRST, C_SOON, C_VARIANT, MAKING, Pending, QUEUE, QUEUED, Queue, REQUESTED,
    Ranked,
};

/// Parses `LARP_PIPELINE_STAGE_ONCE`: on by default; `0` or `off` disables it.
fn parse_on(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off"))
}

/// Whether the guard is on: on by default (`LARP_PIPELINE_STAGE_ONCE=0` to disable), read once.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_on(std::env::var("LARP_PIPELINE_STAGE_ONCE").ok().as_deref());
        tracing::info!(
            on,
            look_ahead = ahead(),
            wait_ms = WAIT.as_millis() as u64,
            "LARP_PIPELINE_STAGE_ONCE: no pipeline of the drawn list or the background is begun while one of \
             its stages is being compiled (default on; LARP_PIPELINE_STAGE_ONCE=0 to disable)"
        );
        on
    })
}

/// How many queued entries of one class a worker looks at for one free of
/// stages in flight: `LARP_PIPELINE_STAGE_ONCE_AHEAD=<n>`, 256 by default.
/// More than the states of the largest families of one set in the bench's
/// sample (102 to 150). Looked at under the queue's lock: a few hash
/// lookups an entry, and a comparison of shaders for the next state of a
/// set just found held back.
fn ahead() -> usize {
    static AHEAD: OnceLock<usize> = OnceLock::new();
    *AHEAD.get_or_init(|| {
        std::env::var("LARP_PIPELINE_STAGE_ONCE_AHEAD")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(256)
    })
}

/// How long a worker that finds only held-back pipelines waits before it
/// takes the first of them anyway: longer than every first creation the
/// bench timed (3.7 s at most, of a mesh set, on a loaded PC).
const WAIT: Duration = Duration::from_secs(5);

/// The classes whose pipelines can be held back: the drawn list's and the
/// non-compute background classes (compute has one pipeline per shader).
fn guarded(class: u8) -> bool {
    class == C_DRAWN || class >= C_FIRST
}

/// [`key`] tags: the stage's own code; a pixel shader's quad mask variant;
/// the pixel stage a quad mask variant adds where its pipeline has none (by
/// the stage it is made from).
const PLAIN: u64 = 0;
const QUAD: u64 = 1;
const ADDED: u64 = 2;

/// A stage as [`Stages`] counts it: the shader's address (each container's
/// one `Shader`, kept for the run), shifted, and a tag.
fn key(s: &Arc<crate::pipeline::Shader>, tag: u64) -> u64 {
    ((Arc::as_ptr(s) as usize as u64) << 2) | tag
}

/// The stages `p`'s creation compiles, as [`Stages`] keys: none for a
/// compute pipeline (one per shader, never held back), and for a quad mask
/// variant its pixel shader as the variant, or the stage it adds.
fn keys(p: &Pending) -> impl Iterator<Item = u64> + '_ {
    let quad = p.base.is_some();
    let computes = p.computes();
    let find = |stage: &str| p.shaders.iter().find(|s| s.stage == stage);
    let added = (quad && find("pixel").is_none()).then(|| find("mesh").or_else(|| find("vertex"))).flatten();
    p.shaders
        .iter()
        .filter(move |_| !computes)
        .map(move |s| key(s, if quad && s.stage == "pixel" { QUAD } else { PLAIN }))
        .chain(added.map(|s| key(s, ADDED)))
}

/// Whether `a` and `b` have the same stages ([`keys`]): the same shaders in
/// the same order, both quad mask variants or neither. (A shortcut of the
/// look-ahead past one set's states; another order is looked up.)
fn same_stages(a: &Pending, b: &Pending) -> bool {
    a.base.is_some() == b.base.is_some()
        && a.shaders.len() == b.shaders.len()
        && a.shaders.iter().zip(&b.shaders).all(|(x, y)| Arc::ptr_eq(x, y))
}

/// Whether a pipeline with the stages `keys` is held back: one of them is
/// held by a creation under way (`in_flight`, by count) and none with it
/// has ended (`done`).
pub(super) fn held_back(keys: impl IntoIterator<Item = u64>, in_flight: &HashMap<u64, u32>, done: &HashSet<u64>) -> bool {
    keys.into_iter().any(|k| in_flight.get(&k).is_some_and(|&n| n > 0) && !done.contains(&k))
}

/// The stages of the creations under way, by count, and those with an
/// ended creation. A stage done is no longer counted in flight, and holds
/// nothing back from then on.
#[derive(Default)]
pub(super) struct Stages {
    in_flight: HashMap<u64, u32>,
    done: HashSet<u64>,
}

impl Stages {
    /// Whether a pipeline with `keys` is held back ([`held_back`]).
    fn held(&self, keys: impl IntoIterator<Item = u64>) -> bool {
        held_back(keys, &self.in_flight, &self.done)
    }

    /// A creation (or a worker's hold, [`Taken`]) with `keys` begins: each
    /// not done is counted in flight.
    fn take(&mut self, keys: impl IntoIterator<Item = u64>) {
        for k in keys {
            if !self.done.contains(&k) {
                *self.in_flight.entry(k).or_default() += 1;
            }
        }
    }

    /// The creation (or hold) with `keys` [`Stages::take`] counted ends;
    /// with `done`, a host creation with them ended (made or not), so they
    /// are done. Whether a stage stopped holding pipelines back.
    fn release(&mut self, keys: impl IntoIterator<Item = u64>, done: bool) -> bool {
        let mut freed = false;
        for k in keys {
            if done {
                if self.done.insert(k) {
                    freed |= self.in_flight.remove(&k).is_some();
                }
            } else if let Some(n) = self.in_flight.get_mut(&k) {
                // (one done meanwhile is no longer counted: nothing to give back)
                *n = n.saturating_sub(1);
                if *n == 0 {
                    self.in_flight.remove(&k);
                    freed = true;
                }
            }
        }
        freed
    }
}

/// The run's [`Stages`], with [`on`]. Taken inside the queue's lock by a
/// worker's look ([`Looking::pop`]), never the other way round.
static STAGES: Mutex<Option<Stages>> = Mutex::new(None);

fn with_stages<R>(f: impl FnOnce(&mut Stages) -> R) -> R {
    f(STAGES.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Stages::default))
}

/// Workers waiting now because they found only held-back pipelines
/// ([`Looking::pop`]): a release of a stage wakes them ([`wake`]).
static WAITERS: AtomicU64 = AtomicU64::new(0);

/// A stage stopped holding pipelines back: the workers waiting for one are
/// woken. Under the queue's lock, so that a worker counted in [`WAITERS`]
/// (under the stages' lock, after its look) is waiting by then.
fn wake() {
    if WAITERS.load(Ordering::Relaxed) > 0 {
        let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        AVAILABLE.notify_all();
    }
}

/// `p`'s creation or hold ends ([`Stages::release`]), waking the waiting
/// workers if that frees a stage.
fn release(p: &Pending, done: bool) {
    if with_stages(|s| s.release(keys(p), done)) {
        wake();
    }
}

/// What a look at the front of one class's queue found ([`pick`]).
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Pick {
    /// The first queued entry free of stages in flight: its place among
    /// those looked at, and how many queued held-back ones stood before it.
    Free { at: usize, passed: usize },
    /// Queued entries, every one held back, up to the look-ahead.
    Held,
    /// No queued entry up to the look-ahead.
    Nothing,
}

/// Looks at up to `ahead` of `entries`, in their order, for the first that
/// is `queued` (the others are passed over: taken already, or asked for
/// since) and not `held`.
pub(super) fn pick<T>(
    entries: impl IntoIterator<Item = T>,
    ahead: usize,
    queued: impl Fn(&T) -> bool,
    mut held: impl FnMut(&T) -> bool,
) -> Pick {
    let mut passed = 0;
    for (at, e) in entries.into_iter().take(ahead).enumerate() {
        if !queued(&e) {
            continue;
        }
        if held(&e) {
            passed += 1;
            continue;
        }
        return Pick::Free { at, passed };
    }
    if passed > 0 { Pick::Held } else { Pick::Nothing }
}

/// What [`Queue::pop_free`] found.
pub(super) enum Popped {
    /// The pipeline taken, whether a draw or dispatch asks for it, its
    /// class; `deferred`: queued held-back ones stood before it, in its
    /// class or an earlier one; `anyway`: it is held back itself, taken after
    /// the wait ([`WAIT`]).
    Taken { p: Arc<Pending>, asked: bool, class: u8, deferred: bool, anyway: bool },
    /// Queued pipelines up to the class asked, each in the look-ahead held
    /// back.
    Held,
    /// None queued up to the class asked.
    Empty,
}

impl Queue {
    /// [`Queue::pop`] with the guard ([`on`]): those asked for first, then by
    /// class up to `upto`, but in the drawn list's and the background's
    /// classes the first queued pipeline of the next `ahead` free of the
    /// stages in flight in `stages`. With none free in a class the next
    /// classes are looked at; with none free in any, the first held one of
    /// the first such class is taken if `anyway`, else [`Popped::Held`].
    /// Whatever is taken has its stages counted in flight.
    pub(super) fn pop_free(&mut self, upto: u8, stages: &mut Stages, ahead: usize, anyway: bool) -> Popped {
        // A requested entry can have been claimed by a title thread (`claim`).
        if let Some(p) =
            std::iter::from_fn(|| self.requested.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == REQUESTED)
        {
            return taken(p, true, C_SOON, stages, false, false);
        }
        let mut held_in = None;
        for class in 0..=upto.min(C_VARIANT) {
            if !guarded(class) {
                if let Some(p) = self.first_queued(class) {
                    return taken(p, false, class, stages, held_in.is_some(), false);
                }
                continue;
            }
            match self.free_in(class, stages, ahead) {
                Ok(p) => return taken(p.0, false, class, stages, p.1 > 0 || held_in.is_some(), false),
                Err(true) => {
                    held_in.get_or_insert(class);
                }
                Err(false) => {}
            }
        }
        match held_in {
            Some(class) if anyway => match self.first_queued(class) {
                Some(p) => taken(p, false, class, stages, false, true),
                None => Popped::Empty,
            },
            Some(_) => Popped::Held,
            None => Popped::Empty,
        }
    }

    /// The first queued pipeline of `class`, taken off the queue, as
    /// [`Queue::pop`] takes it (the entries passed over before it dropped).
    fn first_queued(&mut self, class: u8) -> Option<Arc<Pending>> {
        let queued = |p: &Arc<Pending>| p.queue_state.load(Ordering::Relaxed) == QUEUED;
        if class == C_DRAWN {
            std::iter::from_fn(|| self.drawn.pop().map(|r| r.p)).find(queued)
        } else if class == C_FIRST {
            std::iter::from_fn(|| self.first.pop().map(|r| r.p)).find(queued)
        } else {
            std::iter::from_fn(|| self.fifo[usize::from(class)].pop_front()).find(queued)
        }
    }

    /// The first queued pipeline of `class` among the next `ahead` free of
    /// the stages in flight ([`pick`]), taken off the queue, and how many
    /// held-back ones stood before it; else whether held-back ones were
    /// found. The others stay where they stood: a heap's are put back with
    /// their places (rank, sequence), and entries passed over (taken
    /// already) are dropped from the front as [`Queue::pop`] drops them.
    fn free_in(&mut self, class: u8, stages: &Stages, ahead: usize) -> Result<(Arc<Pending>, usize), bool> {
        let queued = |p: &Arc<Pending>| p.queue_state.load(Ordering::Relaxed) == QUEUED;
        // The last held-back one: the next with the same stages is held too
        // (a set's states stand next to each other).
        let mut last_held: Option<Arc<Pending>> = None;
        let mut held = |p: &Arc<Pending>| {
            if last_held.as_ref().is_some_and(|h| same_stages(h, p)) {
                return true;
            }
            let held = stages.held(keys(p));
            if held {
                last_held = Some(p.clone());
            }
            held
        };
        if class == C_DRAWN || class == C_FIRST {
            let heap = if class == C_DRAWN { &mut self.drawn } else { &mut self.first };
            let mut looked: Vec<Ranked> = Vec::new();
            let picked = pick(
                std::iter::from_fn(|| {
                    let r = heap.pop()?;
                    let p = r.p.clone();
                    looked.push(r);
                    Some(p)
                }),
                ahead,
                queued,
                &mut held,
            );
            let found = match picked {
                Pick::Free { at, passed } => Ok((looked.remove(at).p, passed)),
                Pick::Held => Err(true),
                Pick::Nothing => Err(false),
            };
            heap.extend(looked.into_iter().filter(|r| queued(&r.p)));
            found
        } else {
            let fifo = &mut self.fifo[usize::from(class)];
            while fifo.front().is_some_and(|p| !queued(p)) {
                fifo.pop_front();
            }
            match pick(fifo.iter().cloned(), ahead, queued, &mut held) {
                Pick::Free { at, passed } => fifo.remove(at).map(|p| (p, passed)).ok_or(false),
                Pick::Held => Err(true),
                Pick::Nothing => Err(false),
            }
        }
    }
}

/// `p` is taken by a worker: being made from now on, its stages counted in
/// flight (given back by [`Taken`]).
fn taken(p: Arc<Pending>, asked: bool, class: u8, stages: &mut Stages, deferred: bool, anyway: bool) -> Popped {
    p.queue_state.store(MAKING, Ordering::Relaxed);
    stages.take(keys(&p));
    Popped::Taken { p, asked, class, deferred, anyway }
}

/// Pops that took a pipeline past held-back ones, pops that took a
/// held-back one anyway ([`WAIT`]), the times a worker found only held-back
/// ones queued, and the milliseconds it waited then.
static DEFERRED: AtomicU64 = AtomicU64::new(0);
static ANYWAY: AtomicU64 = AtomicU64::new(0);
static WAITS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// One worker's search for its next pipeline (`super::next`).
#[derive(Default)]
pub(super) struct Looking {
    /// Since when it has found only held-back pipelines queued.
    since: Option<Instant>,
    /// Counted in [`WAITERS`] for the wait it is in.
    waiting: bool,
}

impl Looking {
    /// The next pipeline for the worker, whether a draw asks for it, and its
    /// class: off, exactly [`Queue::pop`]; on, [`Queue::pop_free`], with
    /// `None` both when nothing is queued and when all is held back (the
    /// worker then waits [`Looking::timeout`] and looks again).
    pub(super) fn pop(&mut self, queue: &mut Queue, upto: u8) -> Option<(Arc<Pending>, bool, u8)> {
        if !on() {
            return queue.pop(upto);
        }
        if std::mem::take(&mut self.waiting) {
            WAITERS.fetch_sub(1, Ordering::Relaxed);
        }
        let anyway = self.since.is_some_and(|t| t.elapsed() >= WAIT);
        let mut table = STAGES.lock().unwrap_or_else(|e| e.into_inner());
        let stages = table.get_or_insert_with(Stages::default);
        match queue.pop_free(upto, stages, ahead(), anyway) {
            Popped::Taken { p, asked, class, deferred, anyway } => {
                drop(table);
                DEFERRED.fetch_add(u64::from(deferred), Ordering::Relaxed);
                ANYWAY.fetch_add(u64::from(anyway), Ordering::Relaxed);
                self.waited();
                Some((p, asked, class))
            }
            Popped::Held => {
                // Counted under the stages' lock: a release after this look
                // finds it and wakes this worker ([`wake`]).
                WAITERS.fetch_add(1, Ordering::Relaxed);
                self.waiting = true;
                if self.since.is_none() {
                    self.since = Some(Instant::now());
                    WAITS[0].fetch_add(1, Ordering::Relaxed);
                }
                None
            }
            Popped::Empty => {
                drop(table);
                self.waited();
                None
            }
        }
    }

    /// A wait for held-back pipelines, if one was under way, is over.
    fn waited(&mut self) {
        if let Some(since) = self.since.take() {
            WAITS[1].fetch_add(since.elapsed().as_millis() as u64, Ordering::Relaxed);
        }
    }

    /// How long the worker waits before it looks again: `idle`, as with
    /// nothing queued, but no longer than until [`WAIT`] is up while it
    /// finds only held-back ones.
    pub(super) fn timeout(&self, idle: Duration) -> Duration {
        match self.since {
            Some(since) => wait_left(idle, since.elapsed()),
            None => idle,
        }
    }
}

/// What is left of [`WAIT`] after `waited`, at most `idle`, at least a
/// millisecond.
fn wait_left(idle: Duration, waited: Duration) -> Duration {
    idle.min(WAIT.saturating_sub(waited)).max(Duration::from_millis(1))
}

/// A worker's hold on the stages of the pipeline it took (counted by
/// [`Queue::pop_free`] under the queue's lock, so that the next worker's
/// look sees them), from then to the end of its turn with it: released
/// however that ends (made, released for its blob, put back, a panic).
/// Made right after every look (`super::work`); nothing with the guard off.
pub(super) struct Taken(Option<Arc<Pending>>);

impl Taken {
    pub(super) fn new(p: &Arc<Pending>) -> Taken {
        Taken(on().then(|| p.clone()))
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            release(p, false);
        }
    }
}

/// A maker's hold on the stages of the pipeline it creates
/// (`Pending::make`), by a worker or a title thread: counted in flight at
/// the start, done at the end, however it ends, but for a pipeline passed
/// over for its blob on disk (nothing compiled: given back only). Nothing
/// with the guard off, or for a compute pipeline.
pub(super) struct Creation<'a>(Option<&'a Pending>);

impl<'a> Creation<'a> {
    pub(super) fn begin(p: &'a Pending) -> Creation<'a> {
        if !on() || p.computes() {
            return Creation(None);
        }
        with_stages(|s| s.take(keys(p)));
        Creation(Some(p))
    }
}

impl Drop for Creation<'_> {
    fn drop(&mut self) {
        if let Some(p) = self.0 {
            use crate::pipeline::blobs::{HOW_PASSED, outcome};
            release(p, outcome().0 != HOW_PASSED);
        }
    }
}

/// The guard's info line, said `at` the end of a fill (with the "all made"
/// line), with it on.
pub(super) fn say(at: &str) {
    if !on() {
        return;
    }
    let (in_flight, done) = with_stages(|s| (s.in_flight.len(), s.done.len()));
    tracing::info!(
        at,
        deferred = DEFERRED.load(Ordering::Relaxed),
        taken_anyway = ANYWAY.load(Ordering::Relaxed),
        waits = WAITS[0].load(Ordering::Relaxed),
        wait_ms = WAITS[1].load(Ordering::Relaxed),
        stages_done = done,
        stages_in_flight = in_flight,
        look_ahead = ahead(),
        "LARP_PIPELINE_STAGE_ONCE: pops that took a pipeline past ones held back by a stage being compiled \
         (deferred), pops that took a held-back one after a worker waited with nothing else free (taken_anyway), \
         and those waits (counts since the start)"
    );
}

#[cfg(test)]
mod tests {
    use super::super::{C_BACKGROUND, C_COMPUTE, C_LIKELY, FROM_LIST, FROM_TITLE, LIKELY_FIRST, LIKELY_LASTING};
    use super::*;
    use crate::pipeline::Shader;

    fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
        crate::pipeline::shader(stage, bytes)
    }

    /// A listed pipeline of `shaders`: each call another pipeline, though
    /// the key is the same (no graphics state), as states of one set are.
    fn pipeline(shaders: &[&Arc<Shader>]) -> Arc<Pending> {
        let p = Pending::new(shaders.iter().map(|&s| s.clone()).collect(), None);
        p.origin.store(FROM_LIST, Ordering::Relaxed);
        Arc::new(p)
    }

    fn keys_of(p: &Pending) -> Vec<u64> {
        keys(p).collect()
    }

    /// The pipeline [`Queue::pop_free`] took, and whether it was deferred
    /// and taken anyway; `None` for [`Popped::Held`], panics on empty.
    fn took(popped: Popped) -> Option<(Arc<Pending>, bool, bool)> {
        match popped {
            Popped::Taken { p, deferred, anyway, .. } => Some((p, deferred, anyway)),
            Popped::Held => None,
            Popped::Empty => panic!("nothing queued"),
        }
    }

    #[test]
    fn a_pipeline_is_held_back_by_a_stage_in_flight_with_no_ended_creation() {
        let (mut in_flight, mut done) = (HashMap::new(), HashSet::new());
        // Nothing in flight: free.
        assert!(!held_back([1, 2], &in_flight, &done));
        // One of its stages in flight: held, whichever.
        in_flight.insert(2, 1);
        assert!(held_back([1, 2], &in_flight, &done));
        assert!(held_back([2], &in_flight, &done));
        // Other stages in flight: free.
        assert!(!held_back([1, 3], &in_flight, &done));
        // A stage with an ended creation holds nothing back, in flight or not.
        done.insert(2);
        assert!(!held_back([1, 2], &in_flight, &done));
        // A count of 0 is none; no stages, never held.
        in_flight.insert(1, 0);
        assert!(!held_back([1], &in_flight, &done));
        assert!(!held_back([], &in_flight, &done));
    }

    #[test]
    fn stages_are_counted_in_flight_until_released_and_done_when_a_creation_ends() {
        let mut s = Stages::default();
        s.take([1, 2]);
        s.take([2, 3]);
        assert!(s.held([2]) && s.held([1]) && s.held([3]) && !s.held([4]));
        // A hold given back without a creation (passed over, put back):
        // what another holds stays held, and nothing is done.
        assert!(s.release([2, 3], false));
        assert!(s.held([2]) && !s.held([3]));
        assert!(s.done.is_empty());
        // The last holder gives it back: free, not done; again: nothing.
        assert!(s.release([1, 2], false));
        assert!(!s.held([1, 2]));
        assert!(!s.release([1, 2], false));
        // A creation that ends (made, refused, failed) makes them done; a
        // hold counted before then gives back nothing of them.
        s.take([5, 6]);
        s.take([5]);
        assert!(s.release([5, 6], true));
        assert!(!s.held([5, 6]));
        assert!(!s.release([5], false));
        assert!(s.in_flight.is_empty());
        // A done stage is not counted again, and holds nothing back.
        s.take([5, 7]);
        assert_eq!(s.in_flight.len(), 1);
        assert!(!s.held([5]) && s.held([7]));
        assert!(s.release([5, 7], true));
        assert!(!s.release([5, 7], true));
    }

    #[test]
    fn the_look_ahead_takes_the_first_queued_one_not_held_within_its_bound() {
        // A fake queue: (stage, queued).
        let queue = [(1, false), (1, true), (1, true), (2, true), (3, true)];
        let queued = |e: &&(u64, bool)| e.1;
        let held_by = |stage: u64| move |e: &&(u64, bool)| e.0 == stage;
        // Nothing held: the first queued one (the one taken already is passed over).
        assert_eq!(pick(&queue, 8, queued, |_: &&(u64, bool)| false), Pick::Free { at: 1, passed: 0 });
        // The first ones held: the next free, past them.
        assert_eq!(pick(&queue, 8, queued, held_by(1)), Pick::Free { at: 3, passed: 2 });
        // Only held ones within the bound: held, though a free one stands past it.
        assert_eq!(pick(&queue, 3, queued, held_by(1)), Pick::Held);
        assert_eq!(pick(&queue, 4, queued, held_by(1)), Pick::Free { at: 3, passed: 2 });
        // All held.
        assert_eq!(pick(&queue, 8, queued, |_: &&(u64, bool)| true), Pick::Held);
        // Nothing queued, or nothing at all.
        assert_eq!(pick(&queue[..1], 8, queued, |_: &&(u64, bool)| true), Pick::Nothing);
        assert_eq!(pick(&[] as &[(u64, bool)], 8, queued, |_: &&(u64, bool)| true), Pick::Nothing);
    }

    #[test]
    fn a_quad_mask_variant_shares_its_first_stage_and_has_its_pixel_stage_as_the_variant() {
        let v = shader("vertex", b"stage once keys: vertex");
        let px = shader("pixel", b"stage once keys: pixel");
        let a = pipeline(&[&v, &px]);
        let b = pipeline(&[&v, &px]);
        let qa = Arc::new(Pending::quad_of(&a));
        let qb = Arc::new(Pending::quad_of(&b));
        // States of one set: the same stages.
        assert_eq!(keys_of(&a), keys_of(&b));
        assert!(same_stages(&a, &b) && !same_stages(&a, &qa) && same_stages(&qa, &qb));
        // The variant: the vertex stage in common, the pixel one another.
        assert_eq!(keys_of(&qa).len(), 2);
        assert_eq!(keys_of(&qa)[0], keys_of(&a)[0]);
        assert_ne!(keys_of(&qa)[1], keys_of(&a)[1]);
        assert_eq!(keys_of(&qa), keys_of(&qb));
        // Where the pipeline has no pixel stage the variant adds one, by the
        // first stage, which is its own stage too.
        let mesh = shader("mesh", b"stage once keys: mesh");
        let depth = pipeline(&[&mesh]);
        let qdepth = Arc::new(Pending::quad_of(&depth));
        assert_eq!(keys_of(&depth).len(), 1);
        assert_eq!(keys_of(&qdepth).len(), 2);
        assert_eq!(keys_of(&qdepth)[0], keys_of(&depth)[0]);
        assert_ne!(keys_of(&qdepth)[1], keys_of(&depth)[0]);
        // A compute pipeline has none: never held back, holding nothing.
        let cs = pipeline(&[&shader("compute", b"stage once keys: compute")]);
        assert!(keys_of(&cs).is_empty());
    }

    #[test]
    fn a_worker_takes_the_next_pipeline_free_of_stages_being_compiled() {
        let (va, pa) = (shader("vertex", b"stage once: a vertex"), shader("pixel", b"stage once: a pixel"));
        let (vb, pb) = (shader("vertex", b"stage once: b vertex"), shader("pixel", b"stage once: b pixel"));
        let (a1, a2, a3) = (pipeline(&[&va, &pa]), pipeline(&[&va, &pa]), pipeline(&[&va, &pa]));
        // Another set with one stage of the first: held by it too.
        let c1 = pipeline(&[&va, &pb]);
        let b1 = pipeline(&[&vb, &pb]);
        let mut q = Queue::new();
        for p in [&a1, &a2, &a3, &c1, &b1] {
            assert_eq!(q.push(p, QUEUED), Some(true));
        }
        let mut s = Stages::default();
        let pop = |q: &mut Queue, s: &mut Stages, anyway| took(q.pop_free(C_VARIANT, s, 256, anyway));
        // The list's first: nothing in flight.
        let (p, deferred, anyway) = pop(&mut q, &mut s, false).unwrap();
        assert!(Arc::ptr_eq(&p, &a1) && !deferred && !anyway);
        assert_eq!(p.queue_state.load(Ordering::Relaxed), MAKING);
        // a2, a3 and c1 have a1's vertex stage, being compiled: b1, past them.
        let (p, deferred, _) = pop(&mut q, &mut s, false).unwrap();
        assert!(Arc::ptr_eq(&p, &b1) && deferred);
        // Only held-back ones left (b1's pixel stage holds c1 too): the
        // worker waits, and they stay queued in their order.
        assert!(pop(&mut q, &mut s, false).is_none());
        assert_eq!(q.len(), 3);
        // b1's creation ends (made): c1 is still held by a1's vertex stage.
        s.release(keys(&b1), true);
        s.release(keys(&b1), false);
        assert!(pop(&mut q, &mut s, false).is_none());
        // Waited long enough: the first held one, anyway.
        let (p, deferred, anyway) = pop(&mut q, &mut s, true).unwrap();
        assert!(Arc::ptr_eq(&p, &a2) && !deferred && anyway);
        // a1's hold ends without a creation (passed over for its blob):
        // still held, by a2's now.
        s.release(keys(&a1), false);
        assert!(pop(&mut q, &mut s, false).is_none());
        // a2's creation ends: its stages are done, the rest is free, in order.
        s.release(keys(&a2), true);
        let (p, deferred, _) = pop(&mut q, &mut s, false).unwrap();
        assert!(Arc::ptr_eq(&p, &a3) && !deferred);
        let (p, ..) = pop(&mut q, &mut s, false).unwrap();
        assert!(Arc::ptr_eq(&p, &c1));
        assert!(matches!(q.pop_free(C_VARIANT, &mut s, 256, true), Popped::Empty));
    }

    #[test]
    fn the_look_ahead_is_bounded() {
        let (v, px) = (shader("vertex", b"stage once bound: vertex"), shader("pixel", b"stage once bound: pixel"));
        let other = shader("vertex", b"stage once bound: other vertex");
        let set: Vec<Arc<Pending>> = (0..5).map(|_| pipeline(&[&v, &px])).collect();
        let free = pipeline(&[&other]);
        let mut q = Queue::new();
        for p in set.iter().chain([&free]) {
            q.push(p, QUEUED);
        }
        let mut s = Stages::default();
        assert!(Arc::ptr_eq(&took(q.pop_free(C_VARIANT, &mut s, 4, false)).unwrap().0, &set[0]));
        // Four held ones fill a look-ahead of 4: the free one past them is not seen.
        assert!(took(q.pop_free(C_VARIANT, &mut s, 4, false)).is_none());
        // A look-ahead of 5 sees it.
        assert!(Arc::ptr_eq(&took(q.pop_free(C_VARIANT, &mut s, 5, false)).unwrap().0, &free));
    }

    #[test]
    fn what_a_draw_asks_for_and_the_classes_not_guarded_are_never_held_back() {
        let (v, px) = (shader("vertex", b"stage once never: vertex"), shader("pixel", b"stage once never: pixel"));
        let first = pipeline(&[&v, &px]);
        let asked = pipeline(&[&v, &px]);
        let likely = pipeline(&[&v, &px]);
        likely.likely.store(LIKELY_LASTING, Ordering::Relaxed);
        let listed = pipeline(&[&v, &px]);
        let mut q = Queue::new();
        for p in [&first, &asked, &likely, &listed] {
            q.push(p, QUEUED);
        }
        let mut s = Stages::default();
        // The likely class comes before the listed: the likely one is first.
        let (p, ..) = took(q.pop_free(C_VARIANT, &mut s, 256, false)).unwrap();
        assert!(Arc::ptr_eq(&p, &likely));
        // Asked for by a draw: taken, held back though its stages are.
        q.push(&asked, REQUESTED);
        match q.pop_free(C_VARIANT, &mut s, 256, false) {
            Popped::Taken { p, asked: true, class, deferred: false, anyway: false } => {
                assert!(Arc::ptr_eq(&p, &asked));
                assert_eq!(class, C_SOON);
            }
            _ => panic!("the asked one is taken"),
        }
        // The listed ones are held back by the stages the likely and the
        // asked hold; a worker held back from the background finds nothing.
        assert!(took(q.pop_free(C_VARIANT, &mut s, 256, false)).is_none());
        assert!(matches!(q.pop_free(C_BACKGROUND - 1, &mut s, 256, false), Popped::Empty));
        // An urgent worker: nothing asked for.
        assert!(matches!(q.pop_free(C_SOON, &mut s, 256, false), Popped::Empty));
        // The classes guarded: the drawn list's and the background's only.
        let guarded_classes: Vec<u8> = (C_SOON..=C_VARIANT).filter(|&c| guarded(c)).collect();
        assert_eq!(guarded_classes, vec![C_DRAWN, C_FIRST, C_FIRST + 1, C_FIRST + 2, C_VARIANT]);
        assert!(!guarded(C_COMPUTE) && !guarded(C_LIKELY) && !guarded(C_SOON));
    }

    #[test]
    fn a_class_all_held_back_gives_way_to_the_next_and_a_heap_keeps_its_order() {
        let (v, px) = (shader("vertex", b"stage once heap: vertex"), shader("pixel", b"stage once heap: pixel"));
        let w = shader("vertex", b"stage once heap: other vertex");
        // The first of the background work ([`C_FIRST`], a heap), and the title's.
        let firsts: Vec<Arc<Pending>> = (0..3).map(|_| pipeline(&[&v, &px])).collect();
        let free_first = pipeline(&[&w, &px]);
        for p in firsts.iter().chain([&free_first]) {
            p.fill.store(LIKELY_FIRST, Ordering::Relaxed);
        }
        let title = pipeline(&[&w]);
        title.origin.store(FROM_TITLE, Ordering::Relaxed);
        let mut q = Queue::new();
        for p in firsts.iter().chain([&free_first, &title]) {
            q.push(p, QUEUED);
        }
        assert_eq!(firsts[0].class.load(Ordering::Relaxed), C_FIRST);
        let mut s = Stages::default();
        let next = |q: &mut Queue, s: &mut Stages| took(q.pop_free(C_VARIANT, s, 256, false));
        assert!(Arc::ptr_eq(&next(&mut q, &mut s).unwrap().0, &firsts[0]));
        // Past two held ones of the heap: the free one, with the pixel stage
        // of theirs (in flight too: held).
        assert!(next(&mut q, &mut s).is_some_and(|(p, deferred, _)| Arc::ptr_eq(&p, &title) && deferred));
        // Every one of the heap held: none of the classes after it either.
        assert!(next(&mut q, &mut s).is_none());
        // The heap's order holds after the looks: the first held is firsts[1].
        let (p, _, anyway) = took(q.pop_free(C_VARIANT, &mut s, 256, true)).unwrap();
        assert!(Arc::ptr_eq(&p, &firsts[1]) && anyway);
        s.release(keys(&firsts[0]), true);
        s.release(keys(&title), true);
        s.release(keys(&firsts[1]), true);
        // The rest, free now, in the heap's order.
        assert!(Arc::ptr_eq(&next(&mut q, &mut s).unwrap().0, &firsts[2]));
        assert!(Arc::ptr_eq(&next(&mut q, &mut s).unwrap().0, &free_first));
        assert!(matches!(q.pop_free(C_VARIANT, &mut s, 256, false), Popped::Empty));
    }

    #[test]
    fn a_drawn_list_one_is_held_back_and_its_heap_keeps_its_ranks() {
        let (v, px) = (shader("vertex", b"stage once drawn: vertex"), shader("pixel", b"stage once drawn: pixel"));
        let w = shader("vertex", b"stage once drawn: other vertex");
        let ranked = |rank: u32, shaders: &[&Arc<Shader>]| {
            let mut p = Pending::new(shaders.iter().map(|&s| s.clone()).collect(), None);
            p.rank = Some(rank);
            p.origin.store(FROM_LIST, Ordering::Relaxed);
            Arc::new(p)
        };
        let (d0, d1, d2) = (ranked(0, &[&v, &px]), ranked(1, &[&v, &px]), ranked(2, &[&w]));
        let mut q = Queue::new();
        for p in [&d2, &d1, &d0] {
            q.push(p, QUEUED);
        }
        assert_eq!(d0.class.load(Ordering::Relaxed), C_DRAWN);
        let mut s = Stages::default();
        let next = |q: &mut Queue, s: &mut Stages| took(q.pop_free(C_VARIANT, s, 256, false)).map(|t| t.0);
        assert!(Arc::ptr_eq(&next(&mut q, &mut s).unwrap(), &d0));
        assert!(Arc::ptr_eq(&next(&mut q, &mut s).unwrap(), &d2));
        assert!(next(&mut q, &mut s).is_none());
        s.release(keys(&d0), true);
        assert!(Arc::ptr_eq(&next(&mut q, &mut s).unwrap(), &d1));
    }

    #[test]
    fn on_by_default_and_can_be_disabled_by_env() {
        assert!(parse_on(None));
        assert!(parse_on(Some("1")));
        assert!(parse_on(Some("on")));
        assert!(!parse_on(Some("0")));
        assert!(!parse_on(Some("off")));
        assert!(!parse_on(Some(" OFF ")));
        // The tests' environment does not disable the switch.
        assert!(on());
        let v = shader("vertex", b"stage once default on: vertex");
        let (a, b) = (pipeline(&[&v]), pipeline(&[&v]));
        let mut q = Queue::new();
        q.push(&a, QUEUED);
        q.push(&b, QUEUED);
        let mut looking = Looking::default();
        // First pipeline takes and holds stage `v`; second is held back until `a` finishes.
        let taken = looking.pop(&mut q, C_VARIANT).unwrap().0;
        assert!(Arc::ptr_eq(&taken, &a));
        let _guard = Taken::new(&a);
        assert!(looking.pop(&mut q, C_VARIANT).is_none());
        drop(_guard);
        // Once `a`'s hold ends, `b` can be taken.
        let taken_b = looking.pop(&mut q, C_VARIANT).unwrap().0;
        assert!(Arc::ptr_eq(&taken_b, &b));
        let _guard_b = Taken::new(&b);
        drop(_guard_b);
        assert!(looking.pop(&mut q, C_VARIANT).is_none());
    }

    #[test]
    fn workers_drain_the_queue_and_each_stage_is_compiled_by_one_creation() {
        use std::sync::Condvar;
        use std::sync::atomic::AtomicUsize;
        // 16 sets of 1 to 6 states in the list's order, four sets to a
        // vertex stage; every fifth pipeline is passed over (its blob on
        // disk): it compiles nothing and its stages are not done by it.
        let vertex: Vec<Arc<Shader>> =
            (0..4).map(|i| shader("vertex", format!("stage once drain: vertex {i}").as_bytes())).collect();
        let pixel: Vec<Arc<Shader>> =
            (0..16).map(|i| shader("pixel", format!("stage once drain: pixel {i}").as_bytes())).collect();
        let mut all = Vec::new();
        for set in 0..16 {
            for _ in 0..1 + set % 6 {
                all.push(pipeline(&[&vertex[set % 4], &pixel[set]]));
            }
        }
        let passed = |p: &Arc<Pending>| all.iter().position(|q| Arc::ptr_eq(q, p)).is_some_and(|i| i % 5 == 0);
        let shared = (Mutex::new((Queue::new(), Stages::default())), Condvar::new());
        for p in &all {
            shared.0.lock().unwrap().0.push(p, QUEUED);
        }
        // Per stage: the creations that began with it not done (compiled it).
        let compiled = Mutex::new(HashMap::<u64, u32>::new());
        let made = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| {
                    loop {
                        let p = {
                            let mut g = shared.0.lock().unwrap();
                            loop {
                                let (q, s) = &mut *g;
                                match q.pop_free(C_VARIANT, s, 256, false) {
                                    Popped::Taken { p, .. } => break Some(p),
                                    // A creation holds them: it ends, and wakes this one.
                                    Popped::Held => g = shared.1.wait_timeout(g, Duration::from_millis(10)).unwrap().0,
                                    Popped::Empty => break None,
                                }
                            }
                        };
                        let Some(p) = p else { break };
                        let create = !passed(&p);
                        if create {
                            let s = &shared.0.lock().unwrap().1;
                            let mut compiled = compiled.lock().unwrap();
                            for k in keys(&p).filter(|k| !s.done.contains(k)) {
                                *compiled.entry(k).or_default() += 1;
                            }
                        }
                        std::thread::sleep(Duration::from_millis(1));
                        {
                            let s = &mut shared.0.lock().unwrap().1;
                            // The creation's end, then the worker's hold.
                            s.release(keys(&p), create);
                            s.release(keys(&p), false);
                        }
                        shared.1.notify_all();
                        made.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        });
        // Every one taken once, the queue empty, nothing left in flight.
        assert_eq!(made.load(Ordering::Relaxed), all.len());
        let (q, s) = &mut *shared.0.lock().unwrap();
        assert!(matches!(q.pop_free(C_VARIANT, s, 256, true), Popped::Empty));
        assert!(s.in_flight.is_empty());
        // Each stage of a pipeline created was compiled by one creation alone.
        let created: HashSet<u64> = all.iter().filter(|p| !passed(p)).flat_map(|p| keys(p).collect::<Vec<_>>()).collect();
        let compiled = compiled.lock().unwrap();
        assert_eq!(compiled.len(), created.len());
        assert!(compiled.values().all(|&n| n == 1), "{compiled:?}");
    }

    #[test]
    fn a_wait_for_held_back_ones_ends_by_the_bound() {
        let idle = Duration::from_millis(500);
        assert_eq!(wait_left(idle, Duration::ZERO), idle);
        assert_eq!(wait_left(idle, WAIT - Duration::from_millis(200)), Duration::from_millis(200));
        assert_eq!(wait_left(idle, WAIT), Duration::from_millis(1));
        assert_eq!(wait_left(idle, WAIT * 2), Duration::from_millis(1));
    }
}
