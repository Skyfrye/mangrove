//! Processor-time patches in the title's own code, found by reading it
//! (`larp_game::gamecode` has the places). Each has its own switch, off by
//! default, and each compares the title's bytes before it writes.
//!
//! - `LARP_GC_TIMED_SPIN=1` (or `2`): the job loops' timed wait between
//!   looks at their item rings yields the core (`2`: a few pauses) and no
//!   longer burns the time reading the performance counter.
//! - `LARP_GC_WORKER_SPIN=1`: a job worker with no job watches its rings
//!   for a short time before it sleeps on its event (`LARP_GC_WORKER_SPIN_US`,
//!   default 50; at most `LARP_GC_WORKER_SPINNERS` at once, default 4). It
//!   counts as awake meanwhile, so whoever queues a job makes no kernel
//!   wake for it and the job starts without a thread wake's delay.
//! - `LARP_GC_FLOAT_READ=1`: a getter that took a global reader lock around
//!   the load of one float loads it plainly.
//! - `LARP_GC_DRAWBUILD_COUNT=1`: no patch, a count: what the draw record
//!   build is called with and where its time goes (`drawbuild_count.rs`).

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use larp_game::gamecode::{GameCode, WorkerSleep};

/// A switch's value: `None` when unset, empty or `0`.
fn switch(name: &str) -> Option<u32> {
    let v = std::env::var(name).ok()?;
    v.trim().parse::<u32>().ok().filter(|&n| n != 0)
}

/// Installs the patches whose switches are on. `base` is the mapped image
/// of the build `blake3_hex` names, before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    let Some(g) = larp_game::gamecode::gamecode(blake3_hex) else {
        return;
    };
    timed_spin(g, base);
    worker_spin(g, base);
    float_read(g, base);
    if switch("LARP_GC_DRAWBUILD_COUNT").is_some() {
        crate::drawbuild_count::install(g.draw_build, base);
        larp_gpu::heapfeed::time_announcements();
    }
}

/// How the timed wait passes its time: 1 yields, 2 pauses.
static TIMED_SPIN_MODE: AtomicUsize = AtomicUsize::new(0);

fn timed_spin(g: &GameCode, base: usize) {
    let Some(mode) = switch("LARP_GC_TIMED_SPIN") else {
        return;
    };
    TIMED_SPIN_MODE.store(mode as usize, Ordering::Relaxed);
    let f = g.timed_spin;
    // SAFETY: this build's function, its first bytes compared by `replace`;
    // the title has not started. The replacement keeps the counter and the
    // result; what it drops is the wait's length, which no caller reads.
    match unsafe { larp_loader::replace(base + f.rva, f.entry, timed_spin_advance as *const () as usize) } {
        Ok(()) => tracing::info!(mode, "gamecode: the job loops' timed wait no longer spins (LARP_GC_TIMED_SPIN)"),
        Err(error) => tracing::warn!(%error, "gamecode: could not replace the timed wait"),
    }
}

/// The title's `timed_spin_advance`: the counter moves on by `step`, and
/// the answer is whether it is still under `limit`. The title waited `step`
/// microseconds on the performance counter when it was; this lets another
/// thread have the core for a moment.
unsafe extern "C" fn timed_spin_advance(counter: *mut u32, step: u32, limit: u32) -> bool {
    // SAFETY: the caller's counter, as the title's function read and wrote it.
    let now = unsafe {
        let now = counter.read().wrapping_add(step);
        counter.write(now);
        now
    };
    if now < limit {
        if TIMED_SPIN_MODE.load(Ordering::Relaxed) == 2 {
            for _ in 0..16 {
                std::hint::spin_loop();
            }
        } else {
            std::thread::yield_now();
        }
    }
    now < limit
}

/// What the worker's sleep needs: the image, the places, the watch's length
/// and how many workers may watch at once. Written once, before the title
/// runs.
struct WorkerSpin {
    base: usize,
    at: WorkerSleep,
    watch: Duration,
    most: u32,
}

static WORKER_SPIN: std::sync::OnceLock<WorkerSpin> = std::sync::OnceLock::new();
static WATCHING: AtomicU32 = AtomicU32::new(0);

fn worker_spin(g: &GameCode, base: usize) {
    if switch("LARP_GC_WORKER_SPIN").is_none() {
        return;
    }
    let s = g.worker_sleep;
    let micros = switch("LARP_GC_WORKER_SPIN_US").unwrap_or(50).min(5_000);
    let most = switch("LARP_GC_WORKER_SPINNERS").unwrap_or(4);
    // SAFETY: this build's image; `wait_infinite`'s first bytes.
    if unsafe { std::slice::from_raw_parts((base + s.wait) as *const u8, s.wait_entry.len()) } != s.wait_entry {
        tracing::warn!("gamecode: the worker's wait is other code, its sleep is left alone");
        return;
    }
    if WORKER_SPIN.set(WorkerSpin { base, at: s, watch: Duration::from_micros(micros.into()), most }).is_err() {
        return;
    }
    // SAFETY: this build's call, compared by `call_site`, then the load
    // before it, compared by `patch`; the title has not started. With the
    // call aimed first, a failure of the second write leaves the hook
    // called with the event, so the call goes back.
    let placed = unsafe {
        let hook = worker_sleep as *const () as usize;
        larp_loader::call_site(base + s.call, &s.call_old, hook).and_then(|()| {
            larp_loader::patch(base + s.load, s.load_old, s.load_new).inspect_err(|_| {
                let mut ours = [0u8; 5];
                ours.copy_from_slice(std::slice::from_raw_parts((base + s.call) as *const u8, 5));
                let _ = larp_loader::patch(base + s.call, &ours, &s.call_old);
            })
        })
    };
    match placed {
        Ok(()) => tracing::info!(micros, most, "gamecode: job workers watch their rings before they sleep (LARP_GC_WORKER_SPIN)"),
        Err(error) => tracing::warn!(%error, "gamecode: could not place the worker's watch"),
    }
}

/// Whether a pool has a job in any of its priority rings.
///
/// # Safety
/// `pool` is a live job pool of the title's, or null.
unsafe fn pending(at: &WorkerSleep, pool: usize) -> bool {
    if pool == 0 {
        return false;
    }
    // SAFETY: the pool's fields, read as the title's own pop reads them.
    unsafe {
        let top = ((pool + at.pool_top_at) as *const i32).read_volatile();
        let rings = ((pool + at.pool_rings_at) as *const usize).read_volatile();
        if rings == 0 {
            return false;
        }
        (0..=top).rev().any(|i| {
            let ring = (rings + at.ring_size * i as usize) as *const u32;
            ring.read_volatile() != ring.add(1).read_volatile()
        })
    }
}

/// Stands where the worker loop called `wait_infinite(event)`, with the
/// worker's record for an argument. The loop has just zeroed the record's
/// awake flag and found no job. Returning is always allowed: the loop looks
/// for a job again and comes back here when there is none.
unsafe extern "C" fn worker_sleep(record: usize) -> u32 {
    let Some(spin) = WORKER_SPIN.get() else {
        return 0;
    };
    let at = &spin.at;
    // SAFETY: the worker's own record and its pool, alive while the worker
    // runs; the flag is the dword the title reads and writes atomically.
    unsafe {
        let pool = ((record + at.record_pool_at) as *const usize).read();
        let second = ((pool + at.pool_second_at) as *const usize).read();
        let awake = &*((record + at.record_awake_at) as *const AtomicU32);
        let running = (pool + at.pool_running_at) as *const u32;
        let job = || pending(at, pool) || pending(at, second);
        if WATCHING.fetch_add(1, Ordering::Relaxed) < spin.most {
            // Awake to the waker, which then makes no wake for this worker:
            // the watch below is what finds the job.
            awake.store(1, Ordering::SeqCst);
            let since = Instant::now();
            loop {
                if job() || running.read_volatile() == 0 {
                    WATCHING.fetch_sub(1, Ordering::Relaxed);
                    return 0;
                }
                for _ in 0..24 {
                    std::hint::spin_loop();
                }
                if since.elapsed() >= spin.watch {
                    break;
                }
            }
            // As the loop does before it sleeps: asleep to the waker first,
            // then one more look, so a job queued in between is not missed.
            awake.store(0, Ordering::SeqCst);
            if job() {
                awake.store(1, Ordering::SeqCst);
                WATCHING.fetch_sub(1, Ordering::Relaxed);
                return 0;
            }
        }
        WATCHING.fetch_sub(1, Ordering::Relaxed);
        let event = ((record + at.record_event_at) as *const usize).read();
        let wait: unsafe extern "C" fn(usize) -> u32 = std::mem::transmute(spin.base + at.wait);
        wait(event)
    }
}

/// The float the title's locked getter returns.
static FLOAT_READ_VALUE: AtomicUsize = AtomicUsize::new(0);

fn float_read(g: &GameCode, base: usize) {
    if switch("LARP_GC_FLOAT_READ").is_none() {
        return;
    }
    FLOAT_READ_VALUE.store(base + g.float_read_value, Ordering::Relaxed);
    let f = g.float_read;
    // SAFETY: this build's function, its first bytes compared by `replace`;
    // the title has not started. The function's whole effect is the lock
    // taken, one aligned 32-bit load and the lock dropped: an aligned
    // 32-bit load cannot see half a store, so without the lock the caller
    // gets the old value or the new one, as it did with it.
    match unsafe { larp_loader::replace(base + f.rva, f.entry, global_float_read as *const () as usize) } {
        Ok(()) => tracing::info!("gamecode: the locked float getter reads without its lock (LARP_GC_FLOAT_READ)"),
        Err(error) => tracing::warn!(%error, "gamecode: could not replace the locked float getter"),
    }
}

unsafe extern "C" fn global_float_read() -> f32 {
    // SAFETY: the title's global, set before the replacement was placed.
    let bits = unsafe { &*(FLOAT_READ_VALUE.load(Ordering::Relaxed) as *const AtomicU32) };
    f32::from_bits(bits.load(Ordering::Relaxed))
}
