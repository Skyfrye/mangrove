//! `LARP_JOB_PRIORITY=<p>` (off unless set; `auto`: 1 on PCs with 8 logical processors or fewer): the title's threads that ask for `HIGHEST` (its
//! fourteen job threads), except its render thread and its update thread, run at priority `p`
//! instead (1: above normal, 0: normal).
//!
//! Why: the frame on the processor is a chain (cpupath agent, 12-17): the render thread's
//! frame (its own phases, then the recording threads', then its last submits), the update
//! thread's flip and the job graph after it, then the next render frame. The game's next update
//! runs on the job threads beside the recording and ends some milliseconds before the render
//! thread lets the update thread go: it has slack, the recording has none. The title puts both at
//! `HIGHEST` (the layer raises the recording threads to it, `list::recording_priority`), so on a
//! processor with fewer hardware threads than the title keeps busy the scheduler shares the cores
//! evenly between work with slack and work on the chain. One step under the recording threads the
//! job threads run on what the recording leaves.
//!
//! Measured (12-17, 1280x720, render one third, street stop at night, one start each, base and
//! `jobprio3` stops in turn, medians): the processor-bound frame (`probe idle=all`) 18.9 / 20.2 /
//! 20.3 -> 17.5 / 17.0 / 15.7 ms on the owner PC kept to one thread a core (`LARP_CORES=physical`,
//! 8 threads), 16.3 / 16.1 / 15.8 -> 15.0 / 14.6 / 14.5 on the 8-thread second bench, 16.0 / 16.3 /
//! 16.6 -> 15.7 / 15.6 / 15.6 on the owner PC as it is; the real street frame 17.6 / 17.6 -> 16.2 /
//! 16.0 (physical), 16.3 / 16.6 -> 15.2 / 15.2 (second bench), 16.9 / 17.9 -> 17.4 / 17.3 (owner
//! PC). Normal (`jobprio2`) was no better than above normal and worse on 8 threads. Same stills.
//!
//! Out of the tester profile since 12-23: recording has become faster, and with the fixed rule the
//! street frame is longer now (`jobprio3` by turns, 5 pairs in one run, owner PC kept to 8 threads:
//! +0.57 +- 0.07 ms, to 6 threads: +0.71 +- 0.05): the title's logic often ends the frame there.
//!
//! Study word `jobprio<p+2>` (`jobprio3`: above normal) does the same for one bench probe; with
//! neither the threads have what they asked. Applied at each present ([`at_present`]), so a
//! thread that asks again, or starts later, is caught at the next frame.

use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering::Relaxed};

/// `THREAD_PRIORITY_HIGHEST`.
const HIGHEST: i32 = 2;
/// Nothing applied.
const NONE: i32 = i32::MIN;
/// `LARP_JOB_PRIORITY=auto` lowers the job threads on PCs with this many logical processors or fewer.
const AUTO_MOST_THREADS: usize = 8;

/// The title's priority asks: (thread id, priority asked).
static ASKED: Mutex<Vec<(u32, i32)>> = Mutex::new(Vec::new());
/// Bumped at each ask, so a change is applied again.
static ASKS: AtomicU64 = AtomicU64::new(0);
static APPLIED_ASKS: AtomicU64 = AtomicU64::new(u64::MAX);
static APPLIED: AtomicI32 = AtomicI32::new(NONE);
static RENDER_TID: AtomicU32 = AtomicU32::new(0);
static UPDATE_TID: AtomicU32 = AtomicU32::new(0);

fn switch() -> Option<i32> {
    static P: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    *P.get_or_init(|| {
        let v = std::env::var("LARP_JOB_PRIORITY").ok()?;
        if v.trim().eq_ignore_ascii_case("auto") {
            // 12-17 (jp57 / jp57r / jp57c, night street, degrees view): on the 8-thread second
            // bench the processor's part of the frame fell 13.8 / 15.5 -> 11.6 / 11.2 ms (frame
            // the same, card bound there); on the owner's 16-thread PC the frame rose about 1 ms in
            // every pair (21.7 -> 22.8, 17.2 -> 18.2). So: above normal on 8 logical processors or
            // fewer, the title's own priorities above that.
            // The processors the process may run on: `LARP_CPU_EMULATE` stands in for a small PC here too
            // (until 12-23 this counted the whole PC, so no such test ever had a small PC's priorities).
            let n = crate::cpus::logical();
            return if n > 0 && n <= AUTO_MOST_THREADS {
                tracing::info!("LARP_JOB_PRIORITY=auto: {n} logical processors (at most {AUTO_MOST_THREADS}): the title's job threads run at 1, one step under its recording threads");
                Some(1)
            } else {
                tracing::info!("LARP_JOB_PRIORITY=auto: {n} logical processors (more than {AUTO_MOST_THREADS}, or unknown): the title's threads keep their priorities");
                None
            };
        }
        match v.trim().parse::<i32>() {
            Ok(p) if (-2..=1).contains(&p) => {
                tracing::info!("LARP_JOB_PRIORITY={p}: the title's job threads run at {p}, one step or more under its recording threads");
                Some(p)
            }
            _ => {
                tracing::warn!("LARP_JOB_PRIORITY={v} is not -2 to 1; the title's threads keep their priorities");
                None
            }
        }
    })
}

fn current_tid() -> u32 {
    // SAFETY: no arguments.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

/// The title asked `priority` for the thread `tid` (the layer's `SetThreadPriority`).
pub fn asked(tid: u32, priority: i32) {
    if tid == 0 {
        return;
    }
    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    match asked.iter_mut().find(|a| a.0 == tid) {
        Some(a) => a.1 = priority,
        None => asked.push((tid, priority)),
    }
    ASKS.fetch_add(1, Relaxed);
}

/// The calling thread is the title's render thread (it posts a frame's token).
#[inline]
pub fn render_thread() {
    if RENDER_TID.load(Relaxed) == 0 {
        RENDER_TID.store(current_tid(), Relaxed);
        ASKS.fetch_add(1, Relaxed);
    }
}

/// The calling thread is the title's update thread (it runs the game tick).
#[inline]
pub fn update_thread() {
    if UPDATE_TID.load(Relaxed) == 0 {
        UPDATE_TID.store(current_tid(), Relaxed);
        ASKS.fetch_add(1, Relaxed);
    }
}

/// The title's render and update threads (0: not seen yet).
pub fn roles() -> [u32; 2] {
    [RENDER_TID.load(Relaxed), UPDATE_TID.load(Relaxed)]
}

/// At each present: the priority wanted (switch or study word), given to the job threads if it
/// changed or a thread asked since.
pub(crate) fn at_present() {
    let want = crate::perfprobe::word_num("jobprio").map(|n| n as i32 - 2).filter(|p| (-2..=1).contains(p)).or_else(switch);
    let want = want.unwrap_or(NONE);
    let asks = ASKS.load(Relaxed);
    if want == APPLIED.load(Relaxed) && asks == APPLIED_ASKS.load(Relaxed) {
        return;
    }
    if want == NONE && APPLIED.load(Relaxed) == NONE {
        APPLIED_ASKS.store(asks, Relaxed);
        return;
    }
    let (render, update) = (RENDER_TID.load(Relaxed), UPDATE_TID.load(Relaxed));
    let asked: Vec<(u32, i32)> = ASKED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut set = 0;
    for &(tid, priority) in asked.iter().filter(|a| a.1 == HIGHEST && a.0 != render && a.0 != update) {
        use windows_sys::Win32::System::Threading::{OpenThread, SetThreadPriority, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_LIMITED_INFORMATION};
        // SAFETY: a thread id the title named; a handle of ours, closed below.
        unsafe {
            let h = OpenThread(THREAD_SET_LIMITED_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION, 0, tid);
            if h.is_null() {
                continue;
            }
            if SetThreadPriority(h, if want == NONE { priority } else { want }) != 0 {
                set += 1;
            }
            windows_sys::Win32::Foundation::CloseHandle(h);
        }
    }
    if APPLIED.swap(want, Relaxed) != want {
        tracing::info!(
            set,
            render,
            update,
            asks = asked.len(),
            "job priority: the title's HIGHEST threads set to {}",
            if want == NONE { "what they asked".to_owned() } else { want.to_string() }
        );
    }
    APPLIED_ASKS.store(asks, Relaxed);
}
