// SPDX-License-Identifier: GPL-3.0-or-later
//! Ported from DropItLikeItsHot `crates/larp-gpu/src/pipeline/make/chunked.rs` (1.4.2),
//! by meaning: the maker's side of the pipeline chunks (`super::super::chunks`,
//! `LARP_CHUNKS=1`, off by default).
//!
//! The chunks plan the pipelines of the cells around the player ([`set_plan`]); two
//! threads of this module make them from their blobs, at the lowest priority, and they
//! are kept ([`Pending::make`]: [`keeps_here`]), so the first draw that asks finds them
//! made. Not through the workers' queue: none of these is counted in the loading
//! screen's wait, the needed ones or the watchdog's feeding.
//!
//! What differs from the source, and why:
//!
//! - Only a pipeline that stands as made for its blob and released
//!   ([`Pending::warmed`]) is made ahead: its blob is on disk, so nothing is compiled
//!   from scratch here. Never a compute pipeline (all kept already), one a draw has
//!   asked for, one queued or being made.
//! - A pipeline made here cannot be given back: this tree's `Pending` holds its host
//!   pipeline for the run once made (only the cap on live host pipelines,
//!   `LARP_PIPELINE_HEAP_CAP`, off by default, takes one back: `super::heapcap`, which
//!   leaves these counts high). So the source's release out of range and its
//!   dropping for room are not ported; in their place stand hard caps on the count
//!   (`LARP_CHUNKS_MAX`, 8,000) and on the blobs' bytes (`LARP_CHUNKS_MB`, 1,024), and
//!   a pause while the PC's memory is short ([`room`]).
//! - Not at the menu: only once the world is up.

use std::cell::Cell;
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use super::{
    IN_WORLD, InFlight, MY_HANDLE, NEEDED, NOT_QUEUED, MAKING, Pending, QUAD_LOW_COMMIT_HEADROOM_BYTES, QUEUE, SHARED,
    STOPPED, THREAD_LOWEST, commit_low, guarded, memory,
};
use crate::pipeline::chunks;

thread_local! {
    /// This thread is one of the chunks' ([`work`]) and is making a pipeline ahead.
    static HERE: Cell<bool> = const { Cell::new(false) };
}

/// Whether the calling thread makes a pipeline ahead for the chunks: `Pending::make`
/// keeps it then. Never true with `LARP_CHUNKS` off (no such thread).
pub(super) fn keeps_here() -> bool {
    HERE.get()
}

/// Pipelines made ahead and kept, and the bytes of their blobs.
static KEPT: AtomicU64 = AtomicU64::new(0);
static KEPT_BYTES: AtomicU64 = AtomicU64::new(0);
/// Makings ahead the host refused; at the eighth no more are made ahead ([`FULL`]).
static REFUSED: AtomicU64 = AtomicU64::new(0);
/// No more are made ahead: a cap was reached, or the host refused eight.
static FULL: AtomicBool = AtomicBool::new(false);
/// Passes of a thread that found the PC's memory short ([`room`]).
static HELD: AtomicU64 = AtomicU64::new(0);
/// Taken by a thread, and of those the ones that came out made.
static TAKEN: AtomicU64 = AtomicU64::new(0);
static MADE: AtomicU64 = AtomicU64::new(0);

/// `Pending::make` kept one made ahead, from a blob of `blob_bytes`: its counter (in
/// place of the drawn list's, whose cap these do not count against).
pub(super) fn kept(blob_bytes: u64) -> &'static AtomicU64 {
    KEPT_BYTES.fetch_add(blob_bytes, Ordering::Relaxed);
    &KEPT
}

/// The host refused a creation made ahead (out of room, it may be): the pipeline is left
/// to its first draw, and at the eighth no more are made ahead.
pub(super) fn refused() {
    if REFUSED.fetch_add(1, Ordering::Relaxed) + 1 >= 8 && !FULL.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            kept = KEPT.load(Ordering::Relaxed),
            "pipeline chunks: the host refused 8 creations made ahead, no more are made ahead in this run"
        );
    }
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

/// The caps: the most pipelines made ahead and kept (`LARP_CHUNKS_MAX`, 8,000), the
/// bytes of their blobs (`LARP_CHUNKS_MB`, MB of 10^6 bytes, 1,024: some 2 GB of
/// private bytes), and the physical memory the PC keeps available
/// (`LARP_CHUNKS_FREE_MB`, 4,096).
fn caps() -> (u64, u64, u64) {
    static CAPS: OnceLock<(u64, u64, u64)> = OnceLock::new();
    *CAPS.get_or_init(|| {
        (
            env_u64("LARP_CHUNKS_MAX", 8_000),
            env_u64("LARP_CHUNKS_MB", 1_024).saturating_mul(1_000_000),
            env_u64("LARP_CHUNKS_FREE_MB", 4_096).saturating_mul(1_000_000),
        )
    })
}

/// Whether `kept` pipelines of `bytes` of blobs are at a cap (`max`, `max_bytes`).
fn capped(kept: u64, bytes: u64, max: u64, max_bytes: u64) -> bool {
    kept >= max || bytes >= max_bytes
}

/// Whether no more are made ahead in this run; said once when a cap is reached.
fn full() -> bool {
    if FULL.load(Ordering::Relaxed) {
        return true;
    }
    let (max, max_bytes, _) = caps();
    let (kept, bytes) = (KEPT.load(Ordering::Relaxed), KEPT_BYTES.load(Ordering::Relaxed));
    if !capped(kept, bytes, max, max_bytes) {
        return false;
    }
    if !FULL.swap(true, Ordering::Relaxed) {
        tracing::info!(
            kept,
            kept_blob_mb = bytes / 1_000_000,
            at_most = max,
            cap_mb = max_bytes / 1_000_000,
            "pipeline chunks: the cap on the pipelines made ahead is reached, no more are made ahead in this run \
             (LARP_CHUNKS_MAX, LARP_CHUNKS_MB)"
        );
    }
    true
}

/// Whether the PC has room for one more made ahead: more physical memory available
/// than the floor, and 4 GiB of commit headroom (as the quad mask variants' keeping).
fn room() -> bool {
    let now = memory();
    now.available >= caps().2 && !commit_low(now.commit_available, QUAD_LOW_COMMIT_HEADROOM_BYTES)
}

/// What the chunks hear of a key they planned ([`set_plan`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Ahead {
    /// Handed to the chunks' threads: kept once made.
    Queued,
    /// Made already, asked for, queued with the workers or being made, a compute
    /// pipeline, or not to be made (no shaders, skipped): not the chunks' to make.
    Made,
    /// Not known to have its blob on disk: left to the workers or its first draw.
    NoBlob,
}

/// Where `p` stands for the chunks: [`Ahead::Queued`] if it may be made ahead.
fn standing(p: &Pending) -> Ahead {
    if p.computes()
        || p.made.get().is_some()
        || p.asked.load(Ordering::Relaxed) != u64::MAX
        || p.queue_state.load(Ordering::Relaxed) != NOT_QUEUED
        || p.shaders.is_empty()
        || crate::pipeline::skipped_shader(&p.shaders).is_some()
    {
        return Ahead::Made;
    }
    if !p.warmed.load(Ordering::Relaxed) {
        return Ahead::NoBlob;
    }
    Ahead::Queued
}

/// The plan's pipelines the threads have still to make: the near ring's, the far ring's.
static WORK: Mutex<(VecDeque<Arc<Pending>>, VecDeque<Arc<Pending>>)> = Mutex::new((VecDeque::new(), VecDeque::new()));
static READY: Condvar = Condvar::new();
/// Keys a thread took to make ahead and no draw has asked for yet ([`first_ask`]).
static AHEAD: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// What a pass of the chunks handed over ([`set_plan`]).
#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct Planned {
    pub(crate) near: u32,
    pub(crate) far: u32,
    pub(crate) made: u32,
    pub(crate) unknown: u32,
    pub(crate) no_blob: u32,
    pub(crate) full: bool,
}

/// The chunks' plan for where the player stands now, in the order wanted (`true`: the
/// near ring): it takes the place of the plan before, so what the player left behind
/// unmade is dropped. At most `most` are handed over.
pub(crate) fn set_plan(plan: &[(bool, String)], most: usize) -> Planned {
    let mut out = Planned::default();
    // (One short hold of the title pipelines' table for the whole plan.)
    let found: Vec<(bool, Option<Arc<Pending>>)> = {
        let shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        plan.iter().map(|(near, key)| (*near, shared.as_ref().and_then(|m| m.get(key)).cloned())).collect()
    };
    out.full = full();
    let (mut near, mut far) = (VecDeque::new(), VecDeque::new());
    for (is_near, p) in found {
        let Some(p) = p else {
            out.unknown += 1;
            continue;
        };
        match standing(&p) {
            Ahead::Queued if !out.full && ((out.near + out.far) as usize) < most => {
                if is_near {
                    out.near += 1;
                    near.push_back(p);
                } else {
                    out.far += 1;
                    far.push_back(p);
                }
            }
            Ahead::Queued => {}
            Ahead::Made => out.made += 1,
            Ahead::NoBlob => out.no_blob += 1,
        }
    }
    *WORK.lock().unwrap_or_else(|e| e.into_inner()) = (near, far);
    READY.notify_all();
    out
}

/// Takes `p` for the calling thread to make ahead, if it still stands as one that may
/// be ([`standing`]), under the queue's lock as a worker's claim; whether it did.
fn claim(p: &Pending) -> bool {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if standing(p) != Ahead::Queued {
        return false;
    }
    p.queue_state.store(MAKING, Ordering::Relaxed);
    true
}

/// A thread of the chunks: `index` 0 takes the far ring's too, while nothing the title
/// needs is queued.
fn work(index: usize) {
    // This thread's real handle, so a draw that asks for the pipeline it makes raises it
    // (`super::boost`), as a worker.
    // SAFETY: plain calls on our own thread; the handle is kept for the process's life.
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
    loop {
        let p = {
            let mut work = WORK.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(p) = work.0.pop_front() {
                    break p;
                }
                if index == 0
                    && NEEDED.load(Ordering::Relaxed) == 0
                    && let Some(p) = work.1.pop_front()
                {
                    break p;
                }
                work = READY.wait_timeout(work, Duration::from_millis(500)).unwrap_or_else(|e| e.into_inner()).0;
            }
        };
        // The end (`super::stop_workers`): the process ends soon.
        while STOPPED.load(Ordering::Relaxed) {
            std::thread::park();
        }
        if !IN_WORLD.load(Ordering::Relaxed) || full() {
            continue;
        }
        if !room() {
            // Left to the next plan (every few seconds).
            HELD.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        // Every time: a boost may have raised it since.
        // SAFETY: a plain call on our own thread.
        unsafe {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
            SetThreadPriority(GetCurrentThread(), THREAD_LOWEST);
        }
        if !claim(&p) {
            continue;
        }
        AHEAD.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(p.key.clone());
        TAKEN.fetch_add(1, Ordering::Relaxed);
        let _in_flight = InFlight::new(&p);
        HERE.set(true);
        let _ = guarded(&p, || p.make());
        HERE.set(false);
        if p.made.get().is_some_and(Option::is_some) {
            MADE.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Starts the chunks' two threads (`chunks::install`); whether both run.
pub(crate) fn start() -> bool {
    (0..2).all(|index| {
        crate::pipeline::worker_builder()
            .name(format!("larp-chunks-make-{index}"))
            .spawn(move || work(index))
            .inspect_err(|e| tracing::warn!(error = %e, "pipeline chunks: no thread to make ahead"))
            .is_ok()
    })
}

/// Whether the title's world is up.
pub(crate) fn in_world() -> bool {
    IN_WORLD.load(Ordering::Relaxed)
}

/// Frames a pipeline must have gone unused before its use is written down again.
const AGAIN_FRAMES: u64 = 300;

/// A draw asked for `p` for the first time in this run (`super::ready`): told to the
/// chunks with whether it is made and whether they had it made ahead. Nothing with
/// `LARP_CHUNKS` off, and nothing for a compute pipeline.
pub(super) fn first_ask(p: &Pending) {
    if !chunks::on() || p.computes() {
        return;
    }
    let ahead = AHEAD.lock().unwrap_or_else(|e| e.into_inner()).as_mut().is_some_and(|a| a.remove(&p.key));
    chunks::note(&p.key, p.made.get().is_some_and(Option::is_some), ahead);
}

/// A draw asks for `p` in `frame` (`super::ready`, before it takes the frame down): one
/// last drawn [`AGAIN_FRAMES`] or more ago is told to the chunks, which learn every
/// place a pipeline is used in, not only its first. Nothing with `LARP_CHUNKS` off.
#[inline]
pub(super) fn used(p: &Pending, frame: u64) {
    if !chunks::on() {
        return;
    }
    let last = p.last_frame.load(Ordering::Relaxed);
    if again(last, frame) && !p.computes() {
        chunks::note_again(&p.key);
    }
}

/// Whether a use in `frame` of a pipeline last drawn in `last` (`u64::MAX`: never) is
/// one after a while idle.
fn again(last: u64, frame: u64) -> bool {
    last != u64::MAX && frame.saturating_sub(last) >= AGAIN_FRAMES
}

/// For the chunks' report: taken by a thread, made, kept, the MB of their blobs,
/// refused by the host, passes held for memory, whether no more are made, still planned.
pub(crate) fn counts() -> [u64; 8] {
    let planned = {
        let work = WORK.lock().unwrap_or_else(|e| e.into_inner());
        (work.0.len() + work.1.len()) as u64
    };
    [
        TAKEN.load(Ordering::Relaxed),
        MADE.load(Ordering::Relaxed),
        KEPT.load(Ordering::Relaxed),
        KEPT_BYTES.load(Ordering::Relaxed) / 1_000_000,
        REFUSED.load(Ordering::Relaxed),
        HELD.load(Ordering::Relaxed),
        u64::from(FULL.load(Ordering::Relaxed)),
        planned,
    ]
}

#[cfg(test)]
mod tests {
    use super::super::{FROM_LIST, REQUESTED, shared};
    use super::*;

    /// A pipeline of one shader of `stage`, in the title pipelines' table.
    fn listed(stage: &'static str, bytes: &[u8]) -> Arc<Pending> {
        let p = shared(Pending::new(vec![crate::pipeline::shader(stage, bytes)], None));
        p.origin.store(FROM_LIST, Ordering::Relaxed);
        p
    }

    /// Only a graphics pipeline made for its blob and released, that nothing asked for
    /// and no worker holds, is made ahead.
    #[test]
    fn only_a_released_unasked_graphics_pipeline_is_made_ahead() {
        let p = listed("pixel", b"chunks: standing");
        assert_eq!(standing(&p), Ahead::NoBlob, "its blob is not known to be on disk");
        p.warmed.store(true, Ordering::Relaxed);
        assert_eq!(standing(&p), Ahead::Queued);
        p.queue_state.store(REQUESTED, Ordering::Relaxed);
        assert_eq!(standing(&p), Ahead::Made, "the workers have it");
        p.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        p.asked.store(7, Ordering::Relaxed);
        assert_eq!(standing(&p), Ahead::Made, "a draw asked for it: the title's");
        let c = listed("compute", b"chunks: a compute");
        c.warmed.store(true, Ordering::Relaxed);
        assert_eq!(standing(&c), Ahead::Made, "compute pipelines are kept already");
    }

    /// A plan hands over what may be made ahead, the near ring's apart from the far
    /// ring's, at most `most`; a thread's claim takes one once, and a new plan takes the
    /// place of the old.
    #[test]
    fn a_plan_hands_over_the_released_ones_and_a_claim_takes_each_once() {
        // (The one test that uses `WORK`.)
        let a = listed("pixel", b"chunks: plan a");
        let b = listed("pixel", b"chunks: plan b");
        let c = listed("pixel", b"chunks: plan c");
        let d = listed("pixel", b"chunks: plan d");
        for p in [&a, &b, &d] {
            p.warmed.store(true, Ordering::Relaxed);
        }
        let plan = vec![
            (true, a.key.clone()),
            (false, b.key.clone()),
            (true, c.key.clone()),
            (true, "no such key".to_owned()),
            (false, d.key.clone()),
        ];
        let got = set_plan(&plan, 2);
        assert_eq!(got, Planned { near: 1, far: 1, made: 0, unknown: 1, no_blob: 1, full: false });
        {
            let work = WORK.lock().unwrap();
            assert!(work.0.len() == 1 && Arc::ptr_eq(&work.0[0], &a));
            assert!(work.1.len() == 1 && Arc::ptr_eq(&work.1[0], &b));
        }
        assert!(claim(&a));
        assert_eq!(a.queue_state.load(Ordering::Relaxed), MAKING);
        assert!(!claim(&a), "taken once");
        assert!(!claim(&c), "no blob: not taken");
        // The player moved on: the next plan drops what was not made.
        let got = set_plan(&[(true, d.key.clone()), (true, a.key.clone())], 10);
        assert_eq!(got, Planned { near: 1, far: 0, made: 1, unknown: 0, no_blob: 0, full: false });
        let work = WORK.lock().unwrap();
        assert!(work.0.len() == 1 && Arc::ptr_eq(&work.0[0], &d) && work.1.is_empty());
    }

    /// With `LARP_CHUNKS` off (as in every test: nothing installed) no thread keeps for
    /// the chunks, and a first ask or a use tells them nothing.
    #[test]
    fn nothing_is_kept_or_told_with_the_chunks_off() {
        assert!(!chunks::on());
        assert!(!keeps_here());
        let p = listed("pixel", b"chunks: off");
        p.last_frame.store(0, Ordering::Relaxed);
        first_ask(&p);
        used(&p, 10_000);
        assert_eq!(chunks::told(), (0, 0));
    }

    #[test]
    fn the_caps_and_the_idle_rule() {
        assert!(!capped(0, 0, 8_000, 1_024_000_000));
        assert!(capped(8_000, 0, 8_000, 1_024_000_000));
        assert!(capped(10, 1_024_000_000, 8_000, 1_024_000_000));
        assert!(capped(0, 0, 0, 1), "a cap of 0 makes none ahead");
        assert!(!again(u64::MAX, 5_000), "never drawn before: a first ask, not a use again");
        assert!(!again(100, 399));
        assert!(again(100, 400));
        assert!(!again(500, 400), "a frame counter read late");
    }
}
