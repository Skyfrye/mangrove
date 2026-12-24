//! The vertex-form variants of the title's mesh pipelines (`LARP_MESHVS=1`).
//!
//! A mesh pipeline whose program has a vertex form gets a second host pipeline that runs the
//! form in the vertex stage (`host::HostPipeline::new_vertex`). The mesh pipeline is made as
//! without the switch, by the makers of `super::make`, and in every list they keep. The
//! variant is made here, apart: asked for by the first mesh draw that could take it, which
//! by then has its mesh pipeline, and made by [`WORKERS`] threads of this module's own,
//! one after the other in the order asked. A draw never waits for one: it takes the mesh
//! form until the variant is there ([`State::Making`]), and for good if there is none
//! ([`State::Refused`]).
//!
//! The variants are in none of the lists a run writes for the next one (`super::created`,
//! `super::drawn`): the next run asks for them again, and finds the forms in the shader
//! cache and the compiled states among the blobs (`super::blobs`, by a name of their own).
//!
//! With the switch off nothing here is reached: [`of`] and [`ready`] are called by
//! `super::vertex_pipeline` alone.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use super::host::HostPipeline;
use super::make::Pending;

/// The threads that make variants.
const WORKERS: usize = 2;

/// One title pipeline's vertex-form variant, or its quad mask variant's.
pub(crate) struct Variant {
    /// What the title's pipeline is made from: the variant's shaders and graphics state.
    base: Arc<Pending>,
    quad: bool,
    queued: AtomicBool,
    /// The variant, or why there is none.
    made: OnceLock<Result<HostPipeline, String>>,
}

impl Variant {
    /// The variant if it is made: nothing is queued ([`ready`] does).
    pub(super) fn made(&self) -> Option<&HostPipeline> {
        self.made.get()?.as_ref().ok()
    }
}

// SAFETY: as `Pending`: the host's objects are free-threaded, and the rest is read only
// once made.
unsafe impl Send for Variant {}
// SAFETY: as above.
unsafe impl Sync for Variant {}

/// What a draw is told of a variant.
pub(crate) enum State<'a> {
    Ready(&'a HostPipeline),
    /// Queued or being made: the mesh form for now.
    Making,
    /// There is none: the mesh form for good.
    Refused,
}

/// Variants by the key of their title pipeline: title pipelines of the same shaders and
/// state share one, as they share their host pipeline (`make::shared`).
static SHARED: Mutex<Option<HashMap<(String, bool), Arc<Variant>>>> = Mutex::new(None);

/// The variant of the title pipeline `base` is made from (with `quad`, of its quad mask
/// variant).
pub(crate) fn of(base: &Arc<Pending>, quad: bool) -> Arc<Variant> {
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    shared
        .get_or_insert_with(HashMap::new)
        .entry((base.key().to_owned(), quad))
        .or_insert_with(|| Arc::new(Variant { base: base.clone(), quad, queued: AtomicBool::new(false), made: OnceLock::new() }))
        .clone()
}

/// The variant if it is made; queues it at the first ask.
pub(crate) fn ready(v: &Arc<Variant>) -> State<'_> {
    match v.made.get() {
        Some(Ok(made)) => State::Ready(made),
        Some(Err(_)) => State::Refused,
        None => {
            if !v.queued.load(Relaxed) && !v.queued.swap(true, Relaxed) {
                queue(v.clone());
            }
            State::Making
        }
    }
}

static QUEUE: (Mutex<VecDeque<Arc<Variant>>>, Condvar) = (Mutex::new(VecDeque::new()), Condvar::new());

fn queue(v: Arc<Variant>) {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        for i in 0..WORKERS {
            let spawned = super::worker_builder().name(format!("larp-pipelines-meshvs-{i}")).spawn(work);
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "meshvs: no thread for the vertex forms' pipelines");
            }
        }
    });
    QUEUE.0.lock().unwrap_or_else(|e| e.into_inner()).push_back(v);
    QUEUE.1.notify_one();
}

/// `LARP_MESHVS_YIELD=1` (off by default): the variants' threads run below normal
/// priority, and each waits to take its next variant while a title thread waits for a pipeline
/// ([`super::make::behind`]). A variant compiles the same mesh program a second time (in
/// vertex form), so on a PC of few cores it took compile time from the pipelines draws were
/// waiting for (a 6-core tester: mesh pipelines 234 s of the first 383 s of slow compiles,
/// cl-1221). Draws take the mesh form until their variant is made, as they do now while it
/// is queued.
fn yields() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_MESHVS_YIELD").is_ok_and(|v| v.trim() == "1"))
}

/// Variants held back by [`yields`] (times a thread found the makers behind before its next).
static YIELDED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn work() {
    if yields() {
        // SAFETY: plain call on our own thread.
        unsafe {
            use windows::Win32::System::Threading::*;
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
    }
    loop {
        if yields() && super::make::behind() {
            let n = YIELDED.fetch_add(1, Relaxed);
            if n == 0 {
                tracing::info!("meshvs: the vertex forms' variants wait while draws wait for pipelines (LARP_MESHVS_YIELD=1)");
            }
            while super::make::behind() {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
        let v = {
            let mut queue = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                match queue.pop_front() {
                    Some(v) => break v,
                    None => queue = QUEUE.1.wait(queue).unwrap_or_else(|e| e.into_inner()),
                }
            }
        };
        make(&v);
    }
}

/// Makes `v`'s host pipeline and counts it (`crate::meshvs::made`). A panic in the making
/// leaves it as one there is none of.
fn make(v: &Variant) {
    let began = std::time::Instant::now();
    let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        HostPipeline::new_vertex(v.base.shaders(), v.base.graphics.as_deref(), v.quad)
    }))
    .unwrap_or_else(|_| Err("its making panicked".to_owned()));
    let ms = began.elapsed().as_secs_f64() * 1e3;
    crate::meshvs::made(ms, made.as_ref().map(|_| ()).map_err(String::as_str));
    match &made {
        Ok(p) => tracing::debug!(pipeline = %p.name, quad = v.quad, ms, "meshvs: vertex form's pipeline made"),
        Err(why) => tracing::debug!(shaders = ?v.base.shaders(), quad = v.quad, why, "meshvs: no vertex form's pipeline"),
    }
    let _ = v.made.set(made);
}
