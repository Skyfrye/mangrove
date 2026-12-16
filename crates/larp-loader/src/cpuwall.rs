//! `LARP_CPUWALL`: a sampled profile of every thread of the process inside a
//! bench stop's hold (the CPU wall study, 12-15). Off unless the switch is
//! set; nothing here runs otherwise.
//!
//! `LARP_CPUWALL=1` samples every stop, `LARP_CPUWALL=<part>[,<part>...]`
//! the stops whose name holds one of the parts. The bench opens a window
//! where a stop's hold begins ([`cpuwall_begin`]) and closes it where the
//! hold ends ([`cpuwall_end`]); the sampler thread lives only between.
//!
//! About every millisecond each thread's cycle count is read
//! (`QueryThreadCycleTime`). A thread that ran since the last look is
//! suspended for its unwind; one that did not keeps its last stack (it
//! waits where it waited) and is not touched. Each sample carries the
//! time since the last present in half-millisecond steps, so the
//! samples of a hold fold into one picture of a frame: which thread runs
//! what, and waits where, at each point between two presents.
//!
//! Written to `cpuwall-<stop>.txt` in the bench's folder:
//! `H` the window (seconds, rounds, cycles of the time stamp counter),
//! `T` a thread (id, cycles, kernel and user milliseconds, name, start),
//! `K` a stack (number, frames innermost first as `module+rva`),
//! `S` samples (thread, stack, step since the present, 1 if the thread
//! had run since its last sample, count, cycles since its last sample).
//! Threads of priority under 5 (background work) are counted, not sampled.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows_sys::Wdk::System::Threading::{NtQueryInformationThread, ThreadBasicInformation};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, GetThreadTimes, ResumeThread, SetThreadPriority, SuspendThread, THREAD_PRIORITY_HIGHEST, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};

use crate::crash::{MAX_FRAMES, locate, unwind_sampled};
use crate::stacks::{BasicInfo, QueryThreadCycleTime, name_of, start_of, threads_of_process_with};

/// The parts of `LARP_CPUWALL` (read once); `None`: off.
fn parts() -> Option<&'static [String]> {
    static PARTS: std::sync::OnceLock<Option<Vec<String>>> = std::sync::OnceLock::new();
    PARTS
        .get_or_init(|| {
            let v = std::env::var("LARP_CPUWALL").ok()?;
            let v = v.trim();
            if v.is_empty() || v == "0" {
                return None;
            }
            Some(v.split(',').map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()).collect())
        })
        .as_deref()
}

fn wanted(label: &str) -> bool {
    parts().is_some_and(|p| p.iter().any(|part| part == "1" || label.contains(part.as_str())))
}

static STOP: AtomicBool = AtomicBool::new(false);
static RUNNING: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

/// Opens the window of stop `label`, its file to be written into `dir`.
/// `since_present` gives the microseconds since the last present.
pub fn cpuwall_begin(label: &str, dir: &std::path::Path, since_present: fn() -> u64) {
    if !wanted(label) {
        return;
    }
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(old) = running.take() {
        STOP.store(true, Relaxed);
        let _ = old.join();
    }
    STOP.store(false, Relaxed);
    let out = dir.join(format!("cpuwall-{label}.txt"));
    *running = std::thread::Builder::new().name("larp-cpuwall".into()).spawn(move || sample(&out, since_present)).ok();
}

/// Closes the window; the sampler writes its file and ends by itself.
pub fn cpuwall_end() {
    if parts().is_some() {
        STOP.store(true, Relaxed);
    }
}

#[repr(C, align(16))]
struct Aligned(CONTEXT);

struct Thread {
    id: u32,
    handle: HANDLE,
    teb: *const usize,
    /// Cycles at the last sample taken.
    cycles: u64,
    cycles_first: u64,
    times_first: (u64, u64),
    stack: Option<u32>,
    /// Its priority (0 to 31, as the scheduler has it when the thread is
    /// first seen) is under 5, below every thread of the title's frame
    /// (its recording threads run at 6): not suspended, its cycles only. On a busy machine such a thread can wait
    /// seconds for a processor, and the read of its context waits with it
    /// (run w1, 12-15: one round in 16.7 s).
    low: bool,
}

fn filetime(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

/// The thread's kernel and user time in 100 ns units.
fn times(handle: HANDLE) -> (u64, u64) {
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut c, mut e, mut k, mut u) = (z, z, z, z);
    // SAFETY: a live handle with query rights and four out values.
    unsafe { GetThreadTimes(handle, &mut c, &mut e, &mut k, &mut u) };
    (filetime(k), filetime(u))
}

fn sample(out: &std::path::Path, since_present: fn() -> u64) {
    const STEP_US: u64 = 500;
    const STEPS: u64 = 160;
    let access = THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION;
    let mut threads: Vec<Thread> = Vec::new();
    let mut stacks: HashMap<Vec<u64>, u32> = HashMap::new();
    // (thread, stack, step, ran) -> (count, cycles)
    let mut counts: HashMap<(u32, u32, u16, bool), (u32, u64)> = HashMap::new();
    let mut frames: Vec<u64> = Vec::with_capacity(MAX_FRAMES + 1);
    let started = Instant::now();
    // SAFETY: reads the time stamp counter.
    let tsc0 = unsafe { core::arch::x86_64::_rdtsc() };
    let mut refreshed: Option<Instant> = None;
    let mut rounds = 0u64;
    let (mut longest, mut dropped) = ((Duration::ZERO, 0u32), 0u32);
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    // Above the title's threads, so a round is not held up behind them.
    // SAFETY: the calling thread's pseudo handle.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    while !STOP.load(Relaxed) && started.elapsed() < Duration::from_secs(120) {
        let round = Instant::now();
        if refreshed.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            for (id, handle) in threads_of_process_with(access) {
                if threads.iter().any(|t| t.id == id) {
                    // SAFETY: a handle just opened and not kept.
                    unsafe { CloseHandle(handle) };
                    continue;
                }
                let mut info = BasicInfo { exit_status: 0, teb: std::ptr::null(), client_id: [0; 2], affinity: 0, priority: 0, base_priority: 0 };
                // SAFETY: writes `info`, whose layout and size are the system's.
                let status = unsafe {
                    NtQueryInformationThread(handle, ThreadBasicInformation, (&raw mut info).cast(), size_of::<BasicInfo>() as u32, std::ptr::null_mut())
                };
                let mut cycles = 0u64;
                // SAFETY: a live handle with query rights.
                if status != 0 || info.teb.is_null() || unsafe { QueryThreadCycleTime(handle, &mut cycles) } == 0 {
                    // SAFETY: as above.
                    unsafe { CloseHandle(handle) };
                    continue;
                }
                threads.push(Thread { id, handle, teb: info.teb, cycles, cycles_first: cycles, times_first: times(handle), stack: None, low: info.priority < 5 });
            }
            refreshed = Some(Instant::now());
        }
        for t in &mut threads {
            if t.low {
                continue;
            }
            let mut cycles = 0u64;
            // SAFETY: a live handle with query rights.
            if unsafe { QueryThreadCycleTime(t.handle, &mut cycles) } == 0 {
                continue;
            }
            let ran = cycles != t.cycles || t.stack.is_none();
            if ran {
                frames.clear();
                context.0.ContextFlags = CONTEXT_FULL_AMD64;
                let taken = Instant::now();
                // SAFETY: suspends, reads and resumes a thread that is not
                // this one; nothing between allocates (`frames` has its
                // capacity); the TEB's NT_TIB holds the stack base at +8
                // and the limit at +0x10.
                unsafe {
                    if SuspendThread(t.handle) == u32::MAX {
                        continue;
                    }
                    if GetThreadContext(t.handle, &mut context.0) != 0 {
                        let (high, low) = (t.teb.add(1).read(), t.teb.add(2).read());
                        unwind_sampled(context.0, low, high, &mut frames);
                    }
                    ResumeThread(t.handle);
                }
                let took = taken.elapsed();
                if took > longest.0 {
                    longest = (took, t.id);
                }
                // A thread whose read holds the round up is left alone from here on.
                if took > Duration::from_millis(5) {
                    t.low = true;
                    dropped += 1;
                }
                if frames.is_empty() {
                    continue;
                }
                let next = stacks.len() as u32;
                t.stack = Some(*stacks.entry(frames.clone()).or_insert(next));
            }
            let Some(stack) = t.stack else { continue };
            let step = (since_present() / STEP_US).min(STEPS - 1) as u16;
            let e = counts.entry((t.id, stack, step, ran)).or_insert((0, 0));
            e.0 += 1;
            e.1 += cycles.saturating_sub(t.cycles);
            t.cycles = cycles;
        }
        rounds += 1;
        std::thread::sleep(Duration::from_micros(1000).saturating_sub(round.elapsed()).max(Duration::from_micros(200)));
    }
    let secs = started.elapsed().as_secs_f64();
    // SAFETY: reads the time stamp counter.
    let tsc = unsafe { core::arch::x86_64::_rdtsc() }.saturating_sub(tsc0);
    let mut text = format!(
        "H {secs:.3} s, {rounds} rounds, {tsc} tsc, step {STEP_US} us, longest read {} us (thread {}), {dropped} threads left alone after a read over 5 ms\n",
        longest.0.as_micros(),
        longest.1
    );
    for t in &threads {
        let (k, u) = times(t.handle);
        let mut cycles = t.cycles;
        // SAFETY: a live handle with query rights.
        unsafe { QueryThreadCycleTime(t.handle, &mut cycles) };
        text.push_str(&format!(
            "T {} {} {:.1} {:.1} \"{}{}\" {}\n",
            t.id,
            cycles.saturating_sub(t.cycles_first),
            k.saturating_sub(t.times_first.0) as f64 / 1e4,
            u.saturating_sub(t.times_first.1) as f64 / 1e4,
            name_of(t.handle),
            if t.low { " (low priority, not sampled)" } else { "" },
            locate(start_of(t.handle))
        ));
        // SAFETY: opened above and kept until here.
        unsafe { CloseHandle(t.handle) };
    }
    let mut names: HashMap<u64, String> = HashMap::new();
    let mut by_number: Vec<(&Vec<u64>, u32)> = stacks.iter().map(|(k, v)| (k, *v)).collect();
    by_number.sort_by_key(|s| s.1);
    for (frames, number) in by_number {
        let line: Vec<String> = frames.iter().map(|&pc| names.entry(pc).or_insert_with(|| locate(pc as usize)).clone()).collect();
        text.push_str(&format!("K {number} {}\n", line.join(";")));
    }
    for ((thread, stack, step, ran), (count, cycles)) in &counts {
        text.push_str(&format!("S {thread} {stack} {step} {} {count} {cycles}\n", u8::from(*ran)));
    }
    let wrote = std::fs::write(out, text).is_ok();
    eprintln!(
        "larp: LARP_CPUWALL: {} threads, {rounds} rounds over {secs:.1} s, {} stacks, {} ({})",
        threads.len(),
        stacks.len(),
        out.display(),
        if wrote { "written" } else { "NOT written" }
    );
}
