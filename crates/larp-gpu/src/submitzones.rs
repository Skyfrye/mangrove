//! The submit path's zones in the profiler (builds that are its client,
//! `larp_tracy::ON`; nothing otherwise): the title's queue calls and
//! present, the frame event wait, the layer's places around a submission
//! ([`enter`]), the stages of a submission one after another inside it
//! ([`submission`], [`to`]), and the waits and host calls inside those
//! ([`within`], [`host`]).
//!
//! A place entered is a zone until its guard goes; a stage is a zone from
//! its [`to`] until the next one or the end of the place it is in. A place
//! entered inside a stage is a zone inside the stage's, its own stages end
//! with it, and the stage goes on after it: zones end in the order they
//! began.
//! A reader of the trace finds the frames by "the title's present".

use std::cell::RefCell;
use larp_tracy::Zone;

/// A place or stage that has a zone.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    // `Host::submit`, stage by stage.
    /// Waiting for the submission lock.
    Lock,
    /// `plan_card_order`.
    Plan,
    /// `late_blocked` and the settle or wait it asks for.
    Blocked,
    /// The sweep, with the settle made for it.
    Sweep,
    /// `make_waiting`, `shadow::preparing`.
    Begin,
    /// The one write-watch asking, its rechecks and the settles they ask for.
    AskOnce,
    /// `run_deferred` of each list (with its planned fills' wait).
    Steps,
    /// `prelude` of each list.
    Preludes,
    /// `Batch::flush`.
    Flush,
    /// `ask_once_end`, `take_snapshots`, the settle for card results.
    Snapshots,
    PiecesSend,
    TextureSend,
    SmallSend,
    CardBefore,
    /// The host's `ExecuteCommandLists` of the lists, its `Signal`, the
    /// card clock's signal.
    Execute,
    /// After the send: the ranges the flight declares, until the return.
    After,
    /// A submission that is waited for: from its execute to the return.
    Sync,
    // Outside `Host::submit`.
    /// The title's `ExecuteCommandLists`, outside what is below.
    Queue,
    /// `execute_late` around its submission: joining the line of flights.
    Join,
    /// `execute_late` after the join: the settle or wait it asks for
    /// (fewer than 256 lists in the air; bottom-of-pipe writes).
    Most,
    /// `land`: landed flights' lists reset and kept.
    Land,
    /// `queue::release_held`, outside the submissions it makes.
    Release,
    /// The title's present, outside the above.
    Present,
    /// The title's queue `Signal`.
    Signal,
    /// The title's queue `Wait`.
    Wait,
    /// The frame event wait (`frame::wait`, sleeping to the tick).
    FrameWait,
    /// `Host::submit`: the fed heap's copies sent (`crate::heapfeed::send`).
    HeapSend,
    /// `Host::submit`: the copy fence's early signal and tile mappings.
    SparseSend,
    /// Inside a stage, counted apart (`add`): `copy_runs` of `copy_send`.
    CopyPlan,
    /// Inside a stage, counted apart: `copy_send`'s recording and sends.
    CopyRecord,
    /// `execute_late`, counted apart: its `Host::submit` whole.
    JoinSubmit,
    /// `execute_late`, counted apart: the line's lock taken.
    JoinLock,
    /// `execute_late`, counted apart: the line's ranges joined, under its lock.
    JoinRanges,
    /// `execute_late`, counted apart: the wait for fewer lists.
    JoinMost,
    /// Inside `copy_send`'s recording, counted apart: the `CopyBufferRegion`
    /// calls.
    CopyCalls,
    /// Inside `copy_send`'s recording, counted apart: the lists' `Close`.
    CopyClose,
    /// Inside `copy_send`'s recording, counted apart: `ExecuteCommandLists`.
    CopyExecute,
    /// Inside `HeapSend`, counted apart: the fed heap's scatter whole
    /// (`LARP_FEED_SCATTER`, `Host::heap_scatter`).
    Scatter,
    /// Inside the scatter, counted apart: its queue calls (the splice into
    /// the copy queue's order).
    ScatterSplice,
}

/// A wait or host call inside a place ([`within`]).
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Waiting for flights to land, or for the card.
    Landings,
    /// Waiting for the submission lock outside a submission.
    Lock,
    /// A host call of the layer's own: list resets and closes,
    /// `ExecuteCommandLists`, `UpdateTileMappings`, signals.
    Host,
}

thread_local! {
    /// The zone of the stage this thread is in.
    static STAGE: RefCell<Option<Zone>> = const { RefCell::new(None) };
    /// `LARP_SUBMIT_TIMES`: the stage of `Host::submit` this thread is in
    /// and since when.
    static TIMED: std::cell::Cell<Option<(usize, std::time::Instant)>> = const { std::cell::Cell::new(None) };
}

/// `LARP_SUBMIT_TIMES=1` (off by default; fps-loop t1): the time of each
/// stage of `Host::submit` summed, said per frame at the frame line
/// ([`line`]). Places entered inside a stage count as that stage.
pub(crate) fn timed() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_SUBMIT_TIMES").is_ok_and(|v| v.trim() == "1"))
}

const STAGES: usize = 40;
static STAGE_US: [std::sync::atomic::AtomicU64; STAGES] = [const { std::sync::atomic::AtomicU64::new(0) }; STAGES];
static SUBMISSIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// With `LARP_SUBMIT_TIMES=1`: places entered ([`enter`]), summed whole, and their entries.
static PLACE_US: [std::sync::atomic::AtomicU64; STAGES] = [const { std::sync::atomic::AtomicU64::new(0) }; STAGES];
static PLACE_N: [std::sync::atomic::AtomicU64; STAGES] = [const { std::sync::atomic::AtomicU64::new(0) }; STAGES];
static PLACE_MAX: [std::sync::atomic::AtomicU64; STAGES] = [const { std::sync::atomic::AtomicU64::new(0) }; STAGES];
/// With `LARP_SUBMIT_TIMES=1`: `copy_send` runs by size (<64, <256, <1024, more) and calls.
static RUN_SIZES: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// With `LARP_SUBMIT_TIMES=1`: a `copy_send` call's runs, counted by size.
pub(crate) fn runs_of(sizes: impl Iterator<Item = usize>) {
    if !timed() {
        return;
    }
    use std::sync::atomic::Ordering::Relaxed;
    RUN_SIZES[4].fetch_add(1, Relaxed);
    for n in sizes {
        let at = if n < 64 { 0 } else if n < 256 { 1 } else if n < 1024 { 2 } else { 3 };
        RUN_SIZES[at].fetch_add(1, Relaxed);
    }
}

fn timed_to(next: Option<usize>) {
    let now = std::time::Instant::now();
    if let Some((place, since)) = TIMED.with(|t| t.replace(next.map(|p| (p, now)))) {
        STAGE_US[place.min(STAGES - 1)]
            .fetch_add(now.duration_since(since).as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

/// With `LARP_SUBMIT_TIMES=1`: the time since `since` counted for `place`
/// apart from the stage it falls in (the stage keeps it too).
pub(crate) fn add(place: Place, since: Option<std::time::Instant>) {
    if let Some(since) = since {
        STAGE_US[(place as usize).min(STAGES - 1)]
            .fetch_add(since.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

/// `Some(now)` with `LARP_SUBMIT_TIMES=1`, for [`add`].
pub(crate) fn mark() -> Option<std::time::Instant> {
    timed().then(std::time::Instant::now)
}

/// With `LARP_SUBMIT_TIMES=1`: one line of the stages' ms per frame since
/// the last, the heaviest first.
pub(crate) fn line(frames: f64) {
    if !timed() || frames <= 0.0 {
        return;
    }
    // The title's table fills (carried, built, in place), beside the stages.
    crate::tablefill::report(frames);
    use std::sync::atomic::Ordering::Relaxed;
    let us: Vec<u64> = STAGE_US.iter().map(|c| c.swap(0, Relaxed)).collect();
    let n = SUBMISSIONS.swap(0, Relaxed) as f64 / frames;
    const NAMES: [&str; 39] = [
        "lock", "plan", "blocked", "sweep", "begin", "ask_once", "steps", "preludes", "flush", "snapshots",
        "pieces_send", "texture_send", "small_send", "card_before", "execute", "after", "sync", "queue", "join",
        "most", "land", "release", "present", "signal", "wait", "frame_wait", "heap_send", "sparse_send", "(of them) copy_runs", "(of them) copy recording",
        "[join] submit", "[join] line lock", "[join] ranges", "[join] most",
        "(of recording) copy calls", "(of recording) close", "(of recording) execute",
        "(of heap_send) scatter", "(of scatter) splice",
    ];
    let mut parts: Vec<(f64, &str)> =
        us.iter().enumerate().filter(|(_, v)| **v > 0).map(|(i, v)| (*v as f64 / 1000.0 / frames, *NAMES.get(i).unwrap_or(&"?"))).collect();
    parts.sort_by(|a, b| b.0.total_cmp(&a.0));
    let total: f64 = parts.iter().map(|p| p.0).sum();
    let text: Vec<String> = parts.iter().map(|(ms, name)| format!("{name} {ms:.2}")).collect();
    let r: Vec<f64> = RUN_SIZES.iter().map(|c| c.swap(0, Relaxed) as f64 / frames).collect();
    let mut places: Vec<(f64, String)> = (0..STAGES)
        .filter_map(|i| {
            let us = PLACE_US[i].swap(0, Relaxed);
            let n = PLACE_N[i].swap(0, Relaxed);
            let max = PLACE_MAX[i].swap(0, Relaxed);
            (n > 0).then(|| {
                let ms = us as f64 / 1000.0 / frames;
                (ms, format!("{} {ms:.2} ({:.1} a frame, longest {:.2})", NAMES.get(i).unwrap_or(&"?"), n as f64 / frames, max as f64 / 1000.0))
            })
        })
        .collect();
    places.sort_by(|a, b| b.0.total_cmp(&a.0));
    if !places.is_empty() {
        tracing::info!(
            "places of the submit path (LARP_SUBMIT_TIMES), whole, ms per frame: {}",
            places.iter().map(|p| p.1.as_str()).collect::<Vec<_>>().join("; ")
        );
    }
    tracing::info!(
        "submit stages (LARP_SUBMIT_TIMES), ms per frame: {total:.2} in {n:.1} submissions: {}; copy_send calls {:.1}, runs <64 {:.1}, <256 {:.1}, <1024 {:.1}, more {:.1}",
        text.join(", "),
        r[4],
        r[0],
        r[1],
        r[2],
        r[3]
    );
}

fn of(place: Place) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match place {
        Place::Lock => at!("submit: the submission lock"),
        Place::Plan => at!("submit: plan_card_order"),
        Place::Blocked => at!("submit: late_blocked"),
        Place::Sweep => at!("submit: sweep"),
        Place::Begin => at!("submit: make_waiting"),
        Place::AskOnce => at!("submit: the write-watch asking"),
        Place::Steps => at!("submit: steps (copies, refreshes, fills)"),
        Place::Preludes => at!("submit: preludes"),
        Place::Flush => at!("submit: flushes"),
        Place::Snapshots => at!("submit: snapshots"),
        Place::PiecesSend => at!("submit: pieces_send"),
        Place::TextureSend => at!("submit: texture_send"),
        Place::SmallSend => at!("submit: small_send"),
        Place::CardBefore => at!("submit: card_before"),
        Place::Execute => at!("submit: execute and signal"),
        Place::After => at!("submit: after the send"),
        Place::Sync => at!("submit: waited-for submission"),
        Place::Queue => at!("the title's ExecuteCommandLists"),
        Place::Join => at!("execute_late: join the line"),
        Place::Most => at!("execute_late: the wait under 256 lists"),
        Place::Land => at!("land: lists reset"),
        Place::Release => at!("release_held"),
        Place::Present => at!("the title's present"),
        Place::Signal => at!("the title's queue Signal"),
        Place::Wait => at!("the title's queue Wait"),
        Place::FrameWait => at!("frame event wait"),
        Place::HeapSend => at!("submit: the fed heap's copies"),
        Place::SparseSend => at!("submit: copy fence and tile mappings"),
        Place::CopyPlan => at!("copy_send: copy_runs"),
        Place::CopyRecord => at!("copy_send: recording"),
        Place::JoinSubmit => at!("execute_late: submit"),
        Place::JoinLock => at!("execute_late: line lock"),
        Place::JoinRanges => at!("execute_late: ranges"),
        Place::JoinMost => at!("execute_late: most"),
        Place::CopyCalls => at!("copy_send: copy calls"),
        Place::CopyClose => at!("copy_send: close"),
        Place::CopyExecute => at!("copy_send: execute"),
        Place::Scatter => at!("heap_scatter"),
        Place::ScatterSplice => at!("heap_scatter: splice"),
    })
}

/// A place's zone and the stage it interrupts, until the guard goes.
#[must_use]
pub(crate) struct Opened {
    zone: Option<Zone>,
    outer: Option<Zone>,
    /// A submission timed ([`timed`]): its last stage ends with it.
    timed: bool,
    /// A place timed whole ([`timed`]), inclusive of what runs inside: which and since when.
    place: Option<(usize, std::time::Instant)>,
}


/// In `place` until the guard goes.
pub(crate) fn enter(place: Place) -> Opened {
    if timed() {
        return Opened { zone: None, outer: None, timed: false, place: Some((place as usize, std::time::Instant::now())) };
    }
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, timed: false, place: None };
    }
    let zone = of(place);
    let outer = STAGE.with(|s| s.take());
    Opened { zone: Some(zone), outer, timed: false, place: None }
}

/// `Host::submit` until the guard goes: its first stage is the lock.
pub(crate) fn submission() -> Opened {
    if timed() {
        SUBMISSIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        timed_to(Some(Place::Lock as usize));
        return Opened { zone: None, outer: None, timed: true, place: None };
    }
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, timed: false, place: None };
    }
    let zone = larp_tracy::zone!("submission");
    let outer = STAGE.with(|s| s.replace(Some(of(Place::Lock))));
    Opened { zone: Some(zone), outer, timed: false, place: None }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.timed {
            timed_to(None);
            return;
        }
        if let Some((place, since)) = self.place.take() {
            use std::sync::atomic::Ordering::Relaxed;
            let us = since.elapsed().as_micros() as u64;
            let at = place.min(STAGES - 1);
            PLACE_US[at].fetch_add(us, Relaxed);
            PLACE_N[at].fetch_add(1, Relaxed);
            PLACE_MAX[at].fetch_max(us, Relaxed);
            return;
        }
        if !larp_tracy::ON {
            return;
        }
        // Its last stage, then itself, then the stage it interrupted
        // goes on: zones end in the order they began.
        drop(STAGE.with(|s| s.take()));
        drop(self.zone.take());
        let outer = self.outer.take();
        STAGE.with(|s| *s.borrow_mut() = outer);
    }
}

/// The next stage of a submission (or the next part of a place).
pub(crate) fn to(place: Place) {
    if timed() {
        if TIMED.with(|t| t.get()).is_some() {
            timed_to(Some(place as usize));
        }
        return;
    }
    if !larp_tracy::ON {
        return;
    }
    drop(STAGE.with(|s| s.take()));
    let next = of(place);
    STAGE.with(|s| *s.borrow_mut() = Some(next));
}

/// A wait or host call, a zone until it goes.
pub(crate) fn within(kind: Kind) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match kind {
        Kind::Landings => at!("wait: landings or the card"),
        Kind::Lock => at!("wait: the submission lock"),
        Kind::Host => at!("host call"),
    })
}

/// `f`, a host call of the layer's own ([`Kind::Host`]).
pub(crate) fn host<R>(f: impl FnOnce() -> R) -> R {
    let _host = within(Kind::Host);
    f()
}

/// `LARP_RECORD_TIMES=1`: the time the title's threads spend inside its
/// draw, dispatch and ExecuteIndirect calls (our recording), summed over
/// threads, per frame.
pub(crate) fn record_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_RECORD_TIMES").is_some_and(|v| v == "1"))
}
static RECORD_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static RECORD_N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Times one recording call while alive (`LARP_RECORD_TIMES`).
pub(crate) struct Recording(Option<std::time::Instant>);
pub(crate) fn recording() -> Recording {
    Recording(record_on().then(std::time::Instant::now))
}
impl Drop for Recording {
    fn drop(&mut self) {
        if let Some(at) = self.0 {
            RECORD_NS.fetch_add(at.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
            RECORD_N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
}
/// The recording line (`LARP_RECORD_TIMES`).
pub(crate) fn record_line(frames: f64) {
    if !record_on() || frames <= 0.0 {
        return;
    }
    let ns = RECORD_NS.swap(0, std::sync::atomic::Ordering::Relaxed) as f64;
    let n = RECORD_N.swap(0, std::sync::atomic::Ordering::Relaxed) as f64;
    tracing::info!(
        "recording (LARP_RECORD_TIMES): {:.2} ms a frame inside the title's draws, dispatches and ExecuteIndirect, threads added up, in {:.0} calls ({:.2} us each)",
        ns / 1e6 / frames,
        n / frames,
        if n > 0.0 { ns / 1e3 / n } else { 0.0 }
    );
    let binds = BINDS.swap(0, std::sync::atomic::Ordering::Relaxed) as f64;
    let same = BINDS_SAME.swap(0, std::sync::atomic::Ordering::Relaxed) as f64;
    tracing::info!(
        "binds (LARP_RECORD_TIMES): {:.0} a frame, {:.1}% with the pipeline, heaps and roots of the bind before on the same state",
        binds / frames,
        if binds > 0.0 { same * 100.0 / binds } else { 0.0 }
    );
}

static BINDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static BINDS_SAME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A bind counted, and whether its pipeline, heaps and roots were the
/// previous bind's on the same state (`LARP_RECORD_TIMES`).
pub(crate) fn bind_seen(same: bool) {
    BINDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if same {
        BINDS_SAME.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// `LARP_SLOW_MS=<ms>` (0 or unset: off): every title call into the layer
/// that a [`Slow`] guard covers and that takes at least that long is said,
/// with what it was and where (to find what one long frame's thread did).
fn slow_ns() -> u64 {
    static NS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *NS.get_or_init(|| {
        std::env::var("LARP_SLOW_MS").ok().and_then(|v| v.trim().parse::<f64>().ok()).map_or(0, |ms| (ms * 1e6) as u64)
    })
}

pub(crate) struct Slow {
    at: Option<std::time::Instant>,
    what: &'static str,
    place: &'static std::panic::Location<'static>,
}

/// A guard over one title call: said when it drops if it took `LARP_SLOW_MS`.
#[track_caller]
pub(crate) fn slow(what: &'static str) -> Slow {
    Slow { at: (slow_ns() != 0).then(std::time::Instant::now), what, place: std::panic::Location::caller() }
}

impl Drop for Slow {
    fn drop(&mut self) {
        let Some(at) = self.at else { return };
        let ns = at.elapsed().as_nanos() as u64;
        if ns < slow_ns() {
            return;
        }
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 5000 {
            return;
        }
        tracing::info!(
            what = self.what,
            at = %self.place,
            frame = crate::frame::current(),
            "slow call (LARP_SLOW_MS): {:.2} ms",
            ns as f64 / 1e6
        );
    }
}
