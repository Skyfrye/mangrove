//! `LARP_PIPELINE_HEAP_CAP`: a cap on the host pipelines kept alive, so
//! that what they hold of NVIDIA's driver shader heap stays below that heap.
//! Off by default: unset (or `0`) nothing here runs, nothing is stamped and
//! no host pipeline is ever given back, as before.
//!
//! Why (BACKLOG 1r, 12-19/12-20): testers' NVIDIA cards were removed
//! (`DXGI_ERROR_DEVICE_REMOVED`, no page fault with DRED's faults on, no TDR)
//! after minutes to hours of play, often while driving. Every logged removal
//! on 12 GB cards with a 1 GiB heap had 923-948 MB of live pipeline blobs
//! (`super::super::host::alive`); a 6 GB GTX 1660 Ti whose launcher could
//! not raise the heap (the administrator prompt declined: the driver's
//! 512 MiB) had five removals and 468 MB of blobs three minutes into the
//! world. The blobs' bytes are a proxy for the heap's use, not a measure of
//! it (a 5080 here ran many sessions at ~830 MB on 512 MiB clean, one not).
//!
//! The switch:
//!
//! - unset, `0`, `off`: off.
//! - `1`, `auto`: the cap is 75% of the shader heap this process knows it
//!   has (`crate::nvprofile::heap_bytes`: the profile's value where it was
//!   set already, the value before a write made at this start, the driver's
//!   512 MiB where nothing was looked at or nothing could be written). Only
//!   on an NVIDIA card: elsewhere `auto` caps nothing (said once).
//! - `<n>%` (1 to 100): that share of the heap in place of 75%.
//! - a number of 2 or more: a cap of that many MB (10^6 bytes, as the
//!   minute's line counts them) of live blobs, on any card.
//!
//! What it does, once the world is up ([`start`]): a thread of its own looks
//! once a second at the live blobs' bytes (`super::super::host::alive_bytes`,
//! less those released and not yet dropped). Over the cap, it releases the
//! least recently used host pipelines ([`choose`]) until the bytes are 10%
//! under it: only pipelines no draw or dispatch has asked for in the last
//! [`IDLE_FRAMES`] frames (never-used ones first, graphics before compute at
//! the same age, the largest first), never one whose last use may still be
//! in a submission the card has not finished ([`Candidate::busy`]). Below the
//! cap it does nothing.
//!
//! Releasing one ([`release`]) takes its host pipeline out of its
//! `Pending` ([`Slot`]) and leaves the `Pending` as one made for its blob and
//! released ([`Pending::warmed`], not queued): the next draw or dispatch
//! that asks for it queues it ahead of the others and goes the way of any
//! pipeline being made (`super::ready`: a draw is skipped while an urgent
//! worker makes it again from its blob, with the brief wait of a first ask
//! in its first frame back; a dispatch, a lasting draw and a depth-only one
//! wait within their budgets). The blob is the one on disk
//! (`super::super::blobs`), so it is a creation from a blob, not a compile,
//! unless the driver's own cache lost it.
//!
//! What keeps a released one from being freed under the card or a recording
//! thread:
//!
//! - The card: every host list that binds a host pipeline holds its
//!   `ID3D12PipelineState` and root signature until the list is reset after
//!   its run (`crate::host::HostList::keep_pipeline`, from
//!   `crate::draw::State::bind`): the driver's object outlives every list
//!   that names it, whatever happens to the `HostPipeline`. On top of that a
//!   released one is dropped through `crate::host::retire` (once every
//!   submission running then has finished), and only pipelines whose last
//!   use's submissions have finished are chosen at all
//!   ([`submissions_done`]).
//! - The recording threads: a `HostPipeline` is lent out by reference
//!   (`super::ready`, `super::made`) for the draw or dispatch being recorded.
//!   Each lending stamps the frame first ([`stamp`], a full fence after the
//!   store), and a release re-reads the stamp after taking the pipeline out
//!   (a full fence after the swap): a thread that took it after the choice
//!   is seen, and the pipeline is put back. A released one is then kept
//!   [`GRACE_FRAMES`] frames and [`GRACE`] at the least before it goes to
//!   `crate::host::retire` ([`Grave`]).
//!
//! What it says: one line per batch of releases, at most one every
//! [`SAY_EVERY`] (batches in between are summed into it), and the cap and
//! what it did on the minute's pipeline line (`super::say_every_minute`)
//! with the switch on.
//!
//! Not with it: the pipeline chunks (`LARP_CHUNKS`, off by default) count
//! what they made ahead as kept for good; a release of one of those leaves
//! their counts high. Vertex-form variants (`LARP_MESHVS`) are never released.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering, fence};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use super::{HostPipeline, IN_WORLD, MAKING, NOT_QUEUED, Pending, QUEUE, SHARED, SKIPPED, STOPPED, THREAD_BELOW_NORMAL};

/// Frames a host pipeline must have gone without a draw or dispatch asking
/// for it before it may be released.
pub(super) const IDLE_FRAMES: u64 = 300;
/// A released host pipeline is kept this many frames, and [`GRACE`], before
/// it goes to `crate::host::retire` ([`Grave`]).
const GRACE_FRAMES: u64 = 120;
const GRACE: Duration = Duration::from_secs(5);
/// A list recorded in frame F is taken to be submitted once frame F +
/// [`SUBMIT_LAG`] has begun ([`submissions_done`]).
const SUBMIT_LAG: u64 = 2;
/// The share of the heap `1`/`auto` caps at, in percent.
const AUTO_SHARE: u32 = 75;
/// The batch lines are said at most this often ([`Said`]).
const SAY_EVERY: Duration = Duration::from_secs(10);
/// A batch that could not get under its target is not tried again for this long.
const SHORT_BACKOFF: Duration = Duration::from_secs(10);
/// The samples of the submissions kept ([`submissions_done`]): 20 minutes at
/// one a second.
const SAMPLES_MOST: usize = 1200;

/// What `LARP_PIPELINE_HEAP_CAP` asks for ([`parse`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asked {
    Off,
    /// A share of the shader heap, in percent.
    Share(u32),
    /// A cap in MB (10^6 bytes) of live blobs.
    Mb(u64),
}

/// `LARP_PIPELINE_HEAP_CAP`'s value (`None` unset) as asked.
pub(super) fn parse(value: Option<&str>) -> Asked {
    let Some(v) = value.map(str::trim) else { return Asked::Off };
    match v.to_ascii_lowercase().as_str() {
        "" | "0" | "off" => return Asked::Off,
        "1" | "auto" => return Asked::Share(AUTO_SHARE),
        _ => {}
    }
    if let Some(share) = v.strip_suffix('%') {
        return match share.trim().parse::<u32>() {
            Ok(p) if (1..=100).contains(&p) => Asked::Share(p),
            _ => Asked::Off,
        };
    }
    match v.parse::<u64>() {
        Ok(mb) if mb >= 2 => Asked::Mb(mb),
        _ => Asked::Off,
    }
}

/// The cap in bytes of live blobs for `asked`, with the shader heap `heap`
/// (bytes, `crate::nvprofile::heap_bytes`) on an NVIDIA card or not: `None`
/// caps nothing (off, or a share with no NVIDIA heap to take it of).
pub(super) fn cap_bytes(asked: Asked, heap: Option<u64>, nvidia: bool) -> Option<u64> {
    match asked {
        Asked::Off => None,
        Asked::Mb(mb) => Some(mb.saturating_mul(1_000_000)),
        Asked::Share(p) if nvidia => heap.map(|h| h / 100 * u64::from(p)),
        Asked::Share(_) => None,
    }
}

/// What the releases aim for once over `cap`: 10% under it.
pub(super) fn target_of(cap: u64) -> u64 {
    cap - cap / 10
}

/// The switch as asked, read once.
fn asked() -> Asked {
    static ASKED: OnceLock<Asked> = OnceLock::new();
    *ASKED.get_or_init(|| parse(std::env::var("LARP_PIPELINE_HEAP_CAP").ok().as_deref()))
}

/// Whether the switch is on: the lendings are stamped ([`stamp`]) and the
/// thread starts with the world ([`start`]).
#[inline]
pub(super) fn on() -> bool {
    asked() != Asked::Off
}

/// The cap in bytes once [`start`] has worked it out (0: none).
static CAP: AtomicU64 = AtomicU64::new(0);

/// `Pending::made`: the host pipeline once made (`Some(None)`: it cannot be
/// made), as a `OnceLock` holds it, except that [`release`] can take it out
/// again. Boxed, so a reference lent out stays where it is when the box
/// leaves the slot (it is kept, [`Grave`]).
pub(crate) struct Slot<T> {
    ptr: AtomicPtr<T>,
}

impl<T> Slot<T> {
    pub(super) const fn new() -> Self {
        Self { ptr: AtomicPtr::new(std::ptr::null_mut()) }
    }

    /// The value, if one is set.
    #[inline]
    pub(super) fn get(&self) -> Option<&T> {
        let p = self.ptr.load(Ordering::Acquire);
        // SAFETY: a value set ([`Slot::set`]) is a leaked box, freed only by
        // the slot's drop or after [`Slot::take`] by its taker, which keeps
        // it until no reference lent out can be in use ([`Grave`]).
        (!p.is_null()).then(|| unsafe { &*p })
    }

    /// Sets the value if none is set; else gives it back, as
    /// `OnceLock::set`.
    pub(super) fn set(&self, value: T) -> Result<(), T> {
        let new = Box::into_raw(Box::new(value));
        match self.ptr.compare_exchange(std::ptr::null_mut(), new, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => Ok(()),
            // SAFETY: `new` was never shared.
            Err(_) => Err(*unsafe { Box::from_raw(new) }),
        }
    }

    /// Takes the value out ([`release`]); the slot stands as never set.
    fn take(&self) -> Option<Box<T>> {
        let p = self.ptr.swap(std::ptr::null_mut(), Ordering::SeqCst);
        // SAFETY: as in [`Slot::get`]; the swap made this the one owner.
        (!p.is_null()).then(|| unsafe { Box::from_raw(p) })
    }

    /// Puts a value [`Slot::take`] took back, if none was set since (else
    /// it is given back).
    fn put_back(&self, value: Box<T>) -> Result<(), Box<T>> {
        let raw = Box::into_raw(value);
        match self.ptr.compare_exchange(std::ptr::null_mut(), raw, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => Ok(()),
            // SAFETY: `raw` was not stored.
            Err(_) => Err(unsafe { Box::from_raw(raw) }),
        }
    }
}

impl<T> Drop for Slot<T> {
    fn drop(&mut self) {
        drop(self.take());
    }
}

/// A draw or dispatch is lent `p`'s host pipeline in `frame`
/// (`super::ready`, `super::made`; only with the switch on): the frame is
/// stamped before the slot is read, with a full fence after the store,
/// which [`release`]'s fence after its swap pairs with.
#[inline]
pub(super) fn stamp(p: &Pending, frame: u64) {
    if p.used.load(Ordering::Relaxed) != frame {
        p.used.store(frame, Ordering::Relaxed);
        fence(Ordering::SeqCst);
    }
}

/// A draw or dispatch asks for `p` with no host pipeline made (`super::ready`,
/// with the switch on): if the cap released it, this frame stands as its
/// first ask's for the waits (`Pending::back`), and the time is taken for
/// [`made_again`].
pub(super) fn asked_again(p: &Pending, frame: u64) {
    if p.released.load(Ordering::Relaxed) && p.released.swap(false, Ordering::AcqRel) {
        p.back_ms.store(crate::host::now_ms().max(1), Ordering::Relaxed);
        p.back.store(frame, Ordering::Relaxed);
        STATS.asked_again.fetch_add(1, Ordering::Relaxed);
    }
}

/// `p`'s host pipeline was made (`Pending::make`): one the cap released and
/// a draw asked for again is counted with the ms from that ask.
pub(super) fn made_again(p: &Pending) {
    if p.back_ms.load(Ordering::Relaxed) == 0 {
        return;
    }
    let asked = p.back_ms.swap(0, Ordering::Relaxed);
    if asked == 0 {
        return;
    }
    let ms = crate::host::now_ms().saturating_sub(asked);
    STATS.made_again.fetch_add(1, Ordering::Relaxed);
    STATS.made_again_ms.fetch_add(ms, Ordering::Relaxed);
    STATS.made_again_most_ms.fetch_max(ms, Ordering::Relaxed);
}

/// What the cap did since the start, for the minute's line ([`note`]).
struct Stats {
    released: AtomicU64,
    released_bytes: AtomicU64,
    batches: AtomicU64,
    asked_again: AtomicU64,
    made_again: AtomicU64,
    made_again_ms: AtomicU64,
    made_again_most_ms: AtomicU64,
}

static STATS: Stats = Stats {
    released: AtomicU64::new(0),
    released_bytes: AtomicU64::new(0),
    batches: AtomicU64::new(0),
    asked_again: AtomicU64::new(0),
    made_again: AtomicU64::new(0),
    made_again_ms: AtomicU64::new(0),
    made_again_most_ms: AtomicU64::new(0),
};

/// The cap and what it did, for the minute's pipeline line: `None` with the
/// switch off (the line is as before).
pub(super) fn note() -> Option<String> {
    if !on() {
        return None;
    }
    let cap = CAP.load(Ordering::Relaxed);
    if cap == 0 {
        return Some(format!("pipeline heap cap: none ({})", CAP_WHY.get().map_or("the world is not up yet", String::as_str)));
    }
    let n = |a: &AtomicU64| a.load(Ordering::Relaxed);
    let again = n(&STATS.made_again);
    Some(format!(
        "pipeline heap cap: {:.0} MB of blobs ({}); released since the start {} ({:.0} MB, {} batches), {:.0} MB released \
         and not dropped yet; asked for again {}, made again {} (mean {} ms, longest {} ms)",
        cap as f64 / 1e6,
        CAP_WHY.get().map_or("", String::as_str),
        n(&STATS.released),
        n(&STATS.released_bytes) as f64 / 1e6,
        n(&STATS.batches),
        GRAVE_BYTES.load(Ordering::Relaxed) as f64 / 1e6,
        n(&STATS.asked_again),
        again,
        n(&STATS.made_again_ms) / again.max(1),
        n(&STATS.made_again_most_ms),
    ))
}

/// How the cap was worked out ([`start`]), or why there is none.
static CAP_WHY: OnceLock<String> = OnceLock::new();

/// One host pipeline as [`choose`] sees it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Candidate {
    /// Its blob's bytes as counted among the live ones.
    pub(super) bytes: u64,
    /// The frame a draw or dispatch last asked for it in; `None`: none since
    /// the start (made and kept with nothing asking).
    pub(super) used: Option<u64>,
    pub(super) compute: bool,
    /// A submission that may run a list recorded with it has not finished
    /// ([`submissions_done`]).
    pub(super) busy: bool,
}

/// Whether `c` may be released in frame `now`: not busy, with bytes to give,
/// and not asked for in the last `idle` frames.
fn eligible(c: &Candidate, now: u64, idle: u64) -> bool {
    !c.busy && c.bytes > 0 && c.used.is_none_or(|f| now.saturating_sub(f) >= idle)
}

/// The host pipelines to release, by index into `c`, with `live` bytes of
/// blobs alive against `cap` in frame `now`: none at or under the cap; else
/// the least recently used of the eligible ones ([`eligible`]; never used
/// first, then graphics before compute, then the largest), until the bytes
/// are at [`target_of`] the cap or none is left.
pub(super) fn choose(c: &[Candidate], live: u64, cap: u64, now: u64, idle: u64) -> Vec<usize> {
    if live <= cap {
        return Vec::new();
    }
    let need = live - target_of(cap);
    let mut order: Vec<usize> = (0..c.len()).filter(|&i| eligible(&c[i], now, idle)).collect();
    order.sort_by_key(|&i| (c[i].used.map_or(0, |f| f.saturating_add(1)), c[i].compute, std::cmp::Reverse(c[i].bytes)));
    let mut freed = 0u64;
    let mut chosen = Vec::new();
    for i in order {
        if freed >= need {
            break;
        }
        freed += c[i].bytes;
        chosen.push(i);
    }
    chosen
}

/// Whether every submission that can run a list recorded in `frame` has
/// finished: `samples` are (frame, host submissions started) as the thread
/// took them, oldest first; a list recorded in frame F is submitted by the
/// time frame F + [`SUBMIT_LAG`] has begun, so the submissions started at the
/// first sample from then on hold it, and they are done once `finished`
/// (`crate::host::submissions`) has reached that count. Not known yet (no
/// such sample): not done.
pub(super) fn submissions_done(samples: &VecDeque<(u64, u64)>, frame: u64, finished: u64) -> bool {
    samples
        .iter()
        .find(|(f, _)| *f >= frame.saturating_add(SUBMIT_LAG))
        .is_some_and(|&(_, started)| finished >= started)
}

/// Whether a host pipeline taken out of its slot must go back: a draw or
/// dispatch stamped it (`used`) after the frame it was chosen as idle at
/// (`idle_upto`, the newest frame of use that still counts as idle).
pub(super) fn used_since(used: u64, idle_upto: u64) -> bool {
    used != u64::MAX && used > idle_upto
}

/// Bytes of released host pipelines not dropped yet ([`Grave`]).
static GRAVE_BYTES: AtomicU64 = AtomicU64::new(0);

/// A released host pipeline, kept until no lent reference can be in use
/// ([`GRACE_FRAMES`], [`GRACE`]) and then given to `crate::host::retire`;
/// counted in [`GRAVE_BYTES`] until dropped.
struct Grave {
    made: Option<Box<Option<HostPipeline>>>,
    bytes: u64,
    frame: u64,
    at: Instant,
}

impl Drop for Grave {
    fn drop(&mut self) {
        // The host pipeline first (its bytes leave the live ones), then the count.
        drop(self.made.take());
        GRAVE_BYTES.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// Releases `p`'s host pipeline if it is still made, not queued nor being
/// made, and not asked for after frame `idle_upto`; the box taken out, or
/// `None`. Under the queue's lock, where a draw's ask queues it
/// (`super::start`): `p` stands as one made for its blob and released, not
/// queued, so the next ask queues it ahead of the others.
fn release(p: &Pending, idle_upto: u64) -> Option<Box<Option<HostPipeline>>> {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.queue_state.load(Ordering::Relaxed) != MAKING || !matches!(p.made.get(), Some(Some(_))) {
        return None;
    }
    if used_since(p.used.load(Ordering::Relaxed), idle_upto) {
        return None;
    }
    let made = p.made.take()?;
    // Pairs with [`stamp`]'s: a lending after this fence finds the slot empty,
    // one before it is seen in the stamp read below.
    fence(Ordering::SeqCst);
    if used_since(p.used.load(Ordering::Relaxed), idle_upto) {
        // Lent out since it was chosen: back, as it was. (A slot set meanwhile
        // cannot be, nothing makes a pipeline that is not queued; were it so,
        // the one taken would go to the graves all the same, never dropped here.)
        return p.made.put_back(made).err();
    }
    p.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
    p.warmed.store(true, Ordering::Relaxed);
    // (its first ask's skips were counted when it was first made)
    p.flags.fetch_and(!SKIPPED, Ordering::Relaxed);
    p.released.store(true, Ordering::Release);
    Some(made)
}

/// Starts the cap's thread when the world is up (`super::wait_until_all_made`)
/// with the switch on, and says the cap, or why there is none.
pub(super) fn start() {
    let asked = asked();
    if asked == Asked::Off {
        return;
    }
    let heap = crate::nvprofile::heap_bytes();
    let nvidia = larp_shader::emit::host_nvidia();
    let cap = cap_bytes(asked, heap, nvidia);
    let why = match (asked, cap) {
        (Asked::Mb(mb), _) => format!("LARP_PIPELINE_HEAP_CAP={mb}: {mb} MB asked"),
        (Asked::Share(p), Some(_)) => format!(
            "{p}% of the shader heap, {} MiB: {}",
            heap.unwrap_or(0) >> 20,
            crate::nvprofile::heap_state()
        ),
        (Asked::Share(_), None) if !nvidia => "not an NVIDIA card: no driver shader heap to take a share of".to_owned(),
        (Asked::Share(_), None) => format!("the shader heap is not known: {}", crate::nvprofile::heap_state()),
        (Asked::Off, _) => return,
    };
    let _ = CAP_WHY.set(why.clone());
    let Some(cap) = cap.filter(|&c| c > 0) else {
        tracing::info!("pipeline heap cap: none ({why}); LARP_PIPELINE_HEAP_CAP=<MB> caps on any card");
        return;
    };
    CAP.store(cap, Ordering::Relaxed);
    tracing::info!(
        cap_mb = cap / 1_000_000,
        target_mb = target_of(cap) / 1_000_000,
        idle_frames = IDLE_FRAMES,
        live_mb = super::super::host::alive_bytes() / 1_000_000,
        "pipeline heap cap: on ({why}); over the cap, the host pipelines unused for the longest (none drawn or \
         dispatched in the last idle_frames frames, none in a submission still running) are released down to \
         target_mb, each made again from its blob at its next use"
    );
    let spawned = std::thread::Builder::new().name("larp-heapcap".into()).spawn(move || run(cap));
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipeline heap cap: no thread for it, nothing is released");
    }
}

/// What the batch lines sum between two of them ([`SAY_EVERY`]).
#[derive(Default)]
struct Said {
    at: Option<Instant>,
    batches: u64,
    released: u64,
    graphics: u64,
    compute: u64,
    bytes: u64,
    /// The live bytes before the first batch summed.
    before: Option<u64>,
    short: bool,
}

/// The cap's thread: once a second, the submissions sampled, the released
/// pipelines past their grace given to `crate::host::retire`, and a batch of
/// releases when the live blobs are over the cap.
fn run(cap: u64) {
    // SAFETY: a plain call on our own thread.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
        SetThreadPriority(GetCurrentThread(), THREAD_BELOW_NORMAL);
    }
    let mut samples: VecDeque<(u64, u64)> = VecDeque::new();
    let mut graves: VecDeque<Grave> = VecDeque::new();
    let mut said = Said::default();
    let mut next_try = Instant::now();
    loop {
        std::thread::sleep(Duration::from_secs(1));
        if STOPPED.load(Ordering::Relaxed) {
            // The process ends: what is held is let go with it.
            std::mem::forget(graves);
            return;
        }
        let now = crate::frame::current();
        let (started, finished) = crate::host::submissions();
        samples.push_back((now, started));
        while samples.len() > SAMPLES_MOST {
            samples.pop_front();
        }
        while graves.front().is_some_and(|g| now.saturating_sub(g.frame) >= GRACE_FRAMES && g.at.elapsed() >= GRACE) {
            if let Some(grave) = graves.pop_front() {
                crate::host::retire(grave);
            }
        }
        let live = super::super::host::alive_bytes().saturating_sub(GRAVE_BYTES.load(Ordering::Relaxed));
        if live > cap && IN_WORLD.load(Ordering::Relaxed) && Instant::now() >= next_try && healthy() {
            let (released, short) = batch(cap, live, now, finished, &samples, &mut graves);
            if short {
                next_try = Instant::now() + SHORT_BACKOFF;
            }
            if !released.is_empty() || short {
                said.before.get_or_insert(live);
                said.batches += 1;
                said.short |= short;
                for (bytes, compute) in released {
                    said.released += 1;
                    said.bytes += bytes;
                    if compute {
                        said.compute += 1;
                    } else {
                        said.graphics += 1;
                    }
                }
            }
        }
        // (batches since the last line, said once SAY_EVERY has passed since it)
        if said.batches > 0 && said.at.is_none_or(|at| at.elapsed() >= SAY_EVERY) {
            say(&mut said, cap);
        }
    }
}

/// Whether the host device is there and not removed: a removed one is not
/// worked on.
fn healthy() -> bool {
    // SAFETY: a plain query of the live device.
    crate::host::host().is_some_and(|h| unsafe { h.device.GetDeviceRemovedReason() }.is_ok())
}

/// One batch: the candidates looked up, chosen ([`choose`]) and released
/// ([`release`]) into `graves`. What was released (bytes, compute), and
/// whether the batch fell short of its target.
fn batch(
    cap: u64,
    live: u64,
    now: u64,
    finished: u64,
    samples: &VecDeque<(u64, u64)>,
    graves: &mut VecDeque<Grave>,
) -> (Vec<(u64, bool)>, bool) {
    let idle_upto = now.saturating_sub(IDLE_FRAMES);
    let (pendings, candidates): (Vec<Arc<Pending>>, Vec<Candidate>) = {
        let shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        shared
            .iter()
            .flat_map(|m| m.values())
            .filter_map(|p| {
                let Some(Some(h)) = p.made.get() else { return None };
                let used = p.used.load(Ordering::Relaxed);
                let used = (used != u64::MAX).then_some(used);
                // (the recently used are passed over here already: no clone of them)
                if used.is_some_and(|f| f > idle_upto) || p.queue_state.load(Ordering::Relaxed) != MAKING {
                    return None;
                }
                let candidate = Candidate {
                    bytes: h.alive.bytes(),
                    used,
                    compute: p.computes(),
                    busy: used.is_some_and(|f| !submissions_done(samples, f, finished)),
                };
                Some((p.clone(), candidate))
            })
            .unzip()
    };
    let chosen = choose(&candidates, live, cap, now, IDLE_FRAMES);
    let mut released = Vec::with_capacity(chosen.len());
    let mut freed = 0u64;
    for i in chosen {
        let (p, c) = (&pendings[i], candidates[i]);
        if let Some(made) = release(p, idle_upto) {
            let bytes = made.as_ref().as_ref().map_or(0, |h| h.alive.bytes());
            GRAVE_BYTES.fetch_add(bytes, Ordering::Relaxed);
            graves.push_back(Grave { made: Some(made), bytes, frame: now, at: Instant::now() });
            freed += bytes;
            released.push((bytes, c.compute));
        }
    }
    STATS.released.fetch_add(released.len() as u64, Ordering::Relaxed);
    STATS.released_bytes.fetch_add(freed, Ordering::Relaxed);
    STATS.batches.fetch_add(u64::from(!released.is_empty()), Ordering::Relaxed);
    let short = live.saturating_sub(freed) > target_of(cap);
    (released, short)
}

/// The line of the batches summed in `said`, which starts again.
fn say(said: &mut Said, cap: u64) {
    let before = said.before.unwrap_or(0);
    let after = super::super::host::alive_bytes().saturating_sub(GRAVE_BYTES.load(Ordering::Relaxed));
    tracing::info!(
        "pipeline heap cap: released {} host pipelines ({} graphics, {} compute) in {} batches, {:.0} MB of blobs; live \
         blobs {:.0} MB before, {:.0} MB after (counting those released as gone; the driver frees them once every \
         list that ran them has been reset); cap {:.0} MB, target {:.0} MB{}",
        said.released,
        said.graphics,
        said.compute,
        said.batches,
        said.bytes as f64 / 1e6,
        before as f64 / 1e6,
        after as f64 / 1e6,
        cap as f64 / 1e6,
        target_of(cap) as f64 / 1e6,
        if said.short {
            format!(
                "; short of the target: the rest were drawn or dispatched in the last {IDLE_FRAMES} frames or in \
                 submissions still running (tried again in {} s)",
                SHORT_BACKOFF.as_secs()
            )
        } else {
            String::new()
        },
    );
    *said = Said { at: Some(Instant::now()), ..Said::default() };
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1_000_000;

    fn c(bytes_mb: u64, used: Option<u64>, compute: bool, busy: bool) -> Candidate {
        Candidate { bytes: bytes_mb * MB, used, compute, busy }
    }

    /// The switch: off unless set; `1`/`auto` a 75% share; `n%` a share; 2
    /// and more MB.
    #[test]
    fn the_switch_reads_off_auto_share_and_mb() {
        for off in [None, Some(""), Some("0"), Some(" off "), Some("x"), Some("0%"), Some("101%"), Some("-5")] {
            assert_eq!(parse(off), Asked::Off, "{off:?}");
        }
        assert_eq!(parse(Some("1")), Asked::Share(75));
        assert_eq!(parse(Some(" AUTO ")), Asked::Share(75));
        assert_eq!(parse(Some("60%")), Asked::Share(60));
        assert_eq!(parse(Some("2")), Asked::Mb(2));
        assert_eq!(parse(Some("700")), Asked::Mb(700));
    }

    /// The cap: a share only of an NVIDIA heap; MB on any card.
    #[test]
    fn the_cap_is_a_share_of_the_known_heap_or_the_mb_asked() {
        let mib512 = 512u64 << 20;
        assert_eq!(cap_bytes(Asked::Share(75), Some(mib512), true), Some(mib512 / 100 * 75));
        assert_eq!(cap_bytes(Asked::Share(75), Some(2 << 30), true), Some((2u64 << 30) / 100 * 75));
        assert_eq!(cap_bytes(Asked::Share(75), Some(mib512), false), None, "no NVIDIA heap");
        assert_eq!(cap_bytes(Asked::Share(75), None, true), None, "heap not known");
        assert_eq!(cap_bytes(Asked::Mb(600), None, false), Some(600 * MB));
        assert_eq!(cap_bytes(Asked::Off, Some(mib512), true), None);
        assert_eq!(target_of(1000 * MB), 900 * MB);
    }

    /// At or under the cap nothing goes.
    #[test]
    fn nothing_is_released_under_the_cap() {
        let all = [c(100, None, false, false), c(100, Some(0), true, false)];
        assert!(choose(&all, 400 * MB, 400 * MB, 10_000, IDLE_FRAMES).is_empty());
        assert!(choose(&all, 100 * MB, 400 * MB, 10_000, IDLE_FRAMES).is_empty());
    }

    /// Over the cap: the least recently used first, until 10% under it; the
    /// recently used never.
    #[test]
    fn the_least_recently_used_go_first_until_ten_percent_under() {
        let now = 10_000;
        let all = [
            c(50, Some(now - 1), false, false),   // drawn just now: never
            c(50, Some(now - 299), false, false), // inside the idle frames: never
            c(50, Some(now - 5_000), false, false),
            c(50, Some(now - 9_000), false, false),
            c(50, Some(now - 300), false, false),
        ];
        // 450 live, cap 400, target 360: 90 to free, two of 50.
        let chosen = choose(&all, 450 * MB, 400 * MB, now, IDLE_FRAMES);
        assert_eq!(chosen, vec![3, 2]);
        // Everything eligible goes when it is all needed, and only that.
        let chosen = choose(&all, 2_000 * MB, 400 * MB, now, IDLE_FRAMES);
        assert_eq!(chosen, vec![3, 2, 4]);
    }

    /// Never-used first, graphics before compute at the same age, the largest
    /// first.
    #[test]
    fn never_used_then_graphics_then_largest() {
        let now = 10_000;
        let all = [
            c(10, Some(100), false, false),
            c(10, None, true, false),
            c(30, None, false, false),
            c(20, None, false, false),
            c(5, Some(0), false, false),
        ];
        let chosen = choose(&all, 1_000 * MB, 100 * MB, now, IDLE_FRAMES);
        assert_eq!(chosen, vec![2, 3, 1, 4, 0]);
    }

    /// A host pipeline whose last use may be in a submission not finished is
    /// never chosen, however old, large or needed.
    #[test]
    fn a_pipeline_in_an_unfinished_submission_is_never_chosen() {
        let now = 10_000;
        let all = [c(500, Some(1), false, true), c(1, Some(2), false, false), c(500, None, true, true)];
        let chosen = choose(&all, 2_000 * MB, 100 * MB, now, IDLE_FRAMES);
        assert_eq!(chosen, vec![1]);
        let only_busy = [c(500, Some(1), false, true)];
        assert!(choose(&only_busy, 2_000 * MB, 100 * MB, now, IDLE_FRAMES).is_empty());
        // Busy as the thread works it out: a use in frame 500 is in the
        // submissions started by the first sample from frame 502 on (40).
        let samples: VecDeque<(u64, u64)> = [(400, 10), (501, 30), (520, 40), (900, 70)].into_iter().collect();
        assert!(!submissions_done(&samples, 500, 39), "submission 40 may still run it");
        assert!(submissions_done(&samples, 500, 40));
        assert!(!submissions_done(&samples, 899, 1_000), "no sample from frame 901 yet: not known, not done");
        assert!(submissions_done(&samples, 100, 10), "older than the samples: the oldest sample's count, at least");
        let busy = |frame: u64, finished: u64| c(500, Some(frame), false, !submissions_done(&samples, frame, finished));
        assert!(choose(&[busy(500, 39)], 2_000 * MB, 100 * MB, now, IDLE_FRAMES).is_empty());
        assert_eq!(choose(&[busy(500, 40)], 2_000 * MB, 100 * MB, now, IDLE_FRAMES), vec![0]);
    }

    /// A pipeline with no blob bytes frees nothing: not chosen.
    #[test]
    fn a_pipeline_with_no_bytes_is_not_chosen() {
        let all = [c(0, None, false, false), c(10, None, false, false)];
        assert_eq!(choose(&all, 1_000 * MB, 100 * MB, 10_000, IDLE_FRAMES), vec![1]);
    }

    /// One stamped after its choice goes back; never-used and idle ones go.
    #[test]
    fn a_pipeline_lent_out_after_its_choice_goes_back() {
        assert!(!used_since(u64::MAX, 700));
        assert!(!used_since(700, 700));
        assert!(!used_since(10, 700));
        assert!(used_since(701, 700));
    }

    /// The slot: set once as a `OnceLock`; taken out and put back; a value
    /// lent out stays where it is when it is taken out.
    #[test]
    fn the_slot_sets_once_takes_and_puts_back() {
        let slot: Slot<Option<u32>> = Slot::new();
        assert!(slot.get().is_none());
        assert_eq!(slot.set(Some(7)), Ok(()));
        assert_eq!(slot.set(Some(8)), Err(Some(8)), "set once");
        let lent: *const Option<u32> = slot.get().unwrap();
        let taken = slot.take().unwrap();
        assert!(slot.get().is_none(), "stands as never set");
        assert!(std::ptr::eq(lent, &*taken), "the value did not move");
        assert_eq!(*taken, Some(7));
        assert!(slot.put_back(taken).is_ok());
        assert_eq!(slot.get(), Some(&Some(7)));
        let taken = slot.take().unwrap();
        assert_eq!(slot.set(None), Ok(()), "made again meanwhile");
        assert_eq!(slot.put_back(taken).map_err(|b| *b), Err(Some(7)), "given back: the new one stays");
        assert_eq!(slot.get(), Some(&None));
        assert!(slot.take().is_some());
        assert!(slot.take().is_none());
    }
}
