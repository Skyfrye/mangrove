//! Where every thread is: `LARP_STACKS=<seconds>[,<seconds>...]` prints
//! each thread's unwound stack as `module+rva` that many seconds after
//! [`dump_stacks_on_schedule`], to find what a title waits on.

use std::ffi::c_void;

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationThread, ThreadBasicInformation, ThreadQuerySetWin32StartAddress,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetCurrentThreadId, THREAD_SET_INFORMATION, GetThreadDescription, GetThreadId, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};

use crate::crash::{MAX_FRAMES, locate, unwind_sampled};

/// Reads `LARP_STACKS` and, if set, starts a thread that prints every
/// thread's stack at each listed time (seconds from now). Also starts the
/// thread CPU sampler (`LARP_THREAD_CPU`, [`thread_cpu_on_schedule`]).
pub fn dump_stacks_on_schedule() {
    thread_cpu_on_schedule();
    profile_on_schedule();
    let Ok(list) = std::env::var("LARP_STACKS") else {
        return;
    };
    let mut times: Vec<f64> = list
        .split(',')
        .filter_map(|t| t.trim().parse().ok())
        .collect();
    times.sort_by(f64::total_cmp);
    let start = std::time::Instant::now();
    std::thread::spawn(move || {
        for t in times {
            let at = std::time::Duration::from_secs_f64(t.max(0.0));
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            dump_stacks();
        }
    });
}

/// `THREAD_BASIC_INFORMATION` (ntddk).
#[repr(C)]
pub(crate) struct BasicInfo {
    pub(crate) exit_status: i32,
    pub(crate) teb: *const usize,
    pub(crate) client_id: [usize; 2],
    pub(crate) affinity: usize,
    pub(crate) priority: i32,
    pub(crate) base_priority: i32,
}

/// `GetThreadContext` wants a 16-byte aligned context.
#[repr(C, align(16))]
struct Aligned(CONTEXT);

#[link(name = "kernel32")]
unsafe extern "system" {
    /// The CPU cycles `thread` has run (kernel32; nonzero on success).
    pub(crate) fn QueryThreadCycleTime(thread: HANDLE, cycles: *mut u64) -> i32;
    fn SetThreadAffinityMask(thread: HANDLE, mask: usize) -> usize;
    fn GetLogicalProcessorInformationEx(relation: u32, buffer: *mut u8, length: *mut u32) -> i32;
}

#[link(name = "ntdll")]
unsafe extern "system" {
    /// The next thread of `process` after `thread` (null: the first), opened
    /// with `access` into `next`: an NTSTATUS, nonzero once there is none.
    /// It walks the process's own thread list, not the system's: on
    /// 12-08 (sweep sw3) the system-wide list (`CreateToolhelp32Snapshot`,
    /// tasklist, Get-Process) hung while a game process could not be torn
    /// down, and the stall's dump printed nothing.
    fn NtGetNextThread(
        process: HANDLE,
        thread: HANDLE,
        access: u32,
        attributes: u32,
        flags: u32,
        next: *mut HANDLE,
    ) -> i32;
}

/// Prints every other thread's stack to stderr. Each thread is suspended
/// only while its context is read and unwound into a buffer allocated
/// beforehand (it may hold the heap lock).
pub fn dump_stacks() {
    stacks_lines(|l| eprintln!("{l}"));
}

/// [`dump_stacks`]'s lines, one at a time to `line` (so a fault part way
/// loses none before it): for a caller that also keeps them, as the crash
/// report does after a crash's record (`crash.rs`, `stacks_after`).
pub(crate) fn stacks_lines(mut line: impl FnMut(String)) {
    // SAFETY: plain queries.
    let (me, process) = unsafe { (GetCurrentThreadId(), GetCurrentProcess()) };
    line("larp: stacks of this process's threads follow".to_owned());
    let mut threads = Vec::new();
    let mut last: HANDLE = std::ptr::null_mut();
    loop {
        let mut next: HANDLE = std::ptr::null_mut();
        // SAFETY: our own process's pseudo handle, the handle the last call
        // gave (or null for the first), and an out pointer.
        let status = unsafe {
            NtGetNextThread(
                process,
                last,
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                0,
                &mut next,
            )
        };
        if !last.is_null() && !threads.iter().any(|&(_, h)| h == last) {
            // SAFETY: a handle the last call opened and nothing keeps.
            unsafe { CloseHandle(last) };
        }
        if status != 0 || next.is_null() {
            break;
        }
        // SAFETY: a thread handle just opened.
        let id = unsafe { GetThreadId(next) };
        if id != me {
            threads.push((id, next));
        }
        last = next;
    }
    line(format!("larp: stacks of {} threads", threads.len()));
    for (id, thread) in threads {
        let (frames, (priority, base)) = frames_of(thread);
        line(format!(
            "  thread {id} \"{}\" start {} priority {priority} (base {base})",
            name_of(thread),
            locate(start_of(thread))
        ));
        for (i, pc) in frames.into_iter().enumerate() {
            line(format!("    #{i:<2} {}", locate(pc as usize)));
        }
        // SAFETY: opened by `NtGetNextThread` above, kept until here.
        unsafe { CloseHandle(thread) };
    }
}

/// The thread's frames and its current and base scheduling priority (0-31).
fn frames_of(thread: HANDLE) -> (Vec<u64>, (i32, i32)) {
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    let mut info: BasicInfo = BasicInfo {
        exit_status: 0,
        teb: std::ptr::null(),
        client_id: [0; 2],
        affinity: 0,
        priority: 0,
        base_priority: 0,
    };
    // SAFETY: writes `info`, whose layout and size are the system's.
    let status = unsafe {
        NtQueryInformationThread(
            thread,
            ThreadBasicInformation,
            (&raw mut info).cast(),
            size_of::<BasicInfo>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status != 0 || info.teb.is_null() {
        return (frames, (0, 0));
    }
    // SAFETY: the TEB of a live thread of this process: its NT_TIB holds
    // the stack base at +8 and the stack limit at +0x10.
    let (high, low) = unsafe { (info.teb.add(1).read(), info.teb.add(2).read()) };
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = CONTEXT_FULL_AMD64;
    // SAFETY: suspends, reads and resumes a thread that is not this one;
    // nothing between suspend and resume allocates or takes a lock the
    // thread could hold besides the unwinder's own.
    unsafe {
        if SuspendThread(thread) == u32::MAX {
            return (frames, (info.priority, info.base_priority));
        }
        if GetThreadContext(thread, &mut context.0) != 0 {
            unwind_sampled(context.0, low, high, &mut frames);
        }
        ResumeThread(thread);
    }
    (frames, (info.priority, info.base_priority))
}

pub(crate) fn start_of(thread: HANDLE) -> usize {
    let mut start = 0usize;
    // SAFETY: writes one pointer-sized start address.
    unsafe {
        NtQueryInformationThread(
            thread,
            ThreadQuerySetWin32StartAddress,
            (&raw mut start).cast(),
            size_of::<usize>() as u32,
            std::ptr::null_mut(),
        )
    };
    start
}

pub(crate) fn name_of(thread: HANDLE) -> String {
    let mut name = std::ptr::null_mut();
    // SAFETY: the system allocates the string; we free it with LocalFree.
    unsafe {
        if GetThreadDescription(thread, &mut name) < 0 || name.is_null() {
            return String::new();
        }
        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
        LocalFree(name.cast::<c_void>());
        text
    }
}

/// `LARP_THREAD_CPU=<seconds>`: every that many seconds, the threads that
/// used the most CPU since the last line, as the share of one core each
/// (cycles counted by `QueryThreadCycleTime` over the time stamp counter's
/// cycles), with their name, start and current priority: whether the
/// thread that sets the frame is saturated (near 100%) or mostly waits.
/// Nothing is suspended.
fn thread_cpu_on_schedule() {
    let Some(every) = std::env::var("LARP_THREAD_CPU")
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|s| *s >= 0.5)
    else {
        return;
    };
    let _ = std::thread::Builder::new().name("larp-thread-cpu".into()).spawn(move || {
        // thread id -> (handle, cycles at the last look)
        let mut known: std::collections::HashMap<u32, (HANDLE, u64)> = std::collections::HashMap::new();
        // SAFETY: reads the time stamp counter.
        let mut tsc_then = unsafe { core::arch::x86_64::_rdtsc() };
        loop {
            std::thread::sleep(std::time::Duration::from_secs_f64(every));
            // SAFETY: as above.
            let tsc_now = unsafe { core::arch::x86_64::_rdtsc() };
            let span = tsc_now.saturating_sub(tsc_then).max(1) as f64;
            tsc_then = tsc_now;
            let mut rows = Vec::new();
            let mut seen = Vec::new();
            let mut total = 0.0;
            for (id, thread) in threads_of_process() {
                let mut cycles = 0u64;
                // SAFETY: a live handle with query rights.
                if unsafe { QueryThreadCycleTime(thread, &mut cycles) } == 0 {
                    // SAFETY: opened by `threads_of_process`.
                    unsafe { CloseHandle(thread) };
                    continue;
                }
                seen.push(id);
                let before = match known.get_mut(&id) {
                    Some(entry) => {
                        // SAFETY: the new handle is not kept; the old one is.
                        unsafe { CloseHandle(thread) };
                        let before = entry.1;
                        entry.1 = cycles;
                        before
                    }
                    None => {
                        known.insert(id, (thread, cycles));
                        // A thread seen for the first time: counted from its start.
                        0
                    }
                };
                let share = cycles.saturating_sub(before) as f64 / span;
                total += share;
                rows.push((share, id));
            }
            known.retain(|id, (h, _)| {
                let keep = seen.contains(id);
                if !keep {
                    // SAFETY: a handle we kept for a thread that is gone.
                    unsafe { CloseHandle(*h) };
                }
                keep
            });
            rows.sort_by(|a, b| b.0.total_cmp(&a.0));
            let busy = rows.iter().filter(|r| r.0 >= 0.05).count();
            let text: Vec<String> = rows
                .iter()
                .take(16)
                .map(|&(share, id)| {
                    let h = known[&id].0;
                    let mut info: BasicInfo = BasicInfo {
                        exit_status: 0,
                        teb: std::ptr::null(),
                        client_id: [0; 2],
                        affinity: 0,
                        priority: 0,
                        base_priority: 0,
                    };
                    // SAFETY: writes `info`, whose layout and size are the system's.
                    unsafe {
                        NtQueryInformationThread(
                            h,
                            ThreadBasicInformation,
                            (&raw mut info).cast(),
                            size_of::<BasicInfo>() as u32,
                            std::ptr::null_mut(),
                        )
                    };
                    format!(
                        "{:.0}% {id} \"{}\" {} p{}",
                        share * 100.0,
                        name_of(h),
                        locate(start_of(h)),
                        info.priority
                    )
                })
                .collect();
            eprintln!(
                "larp: thread CPU (LARP_THREAD_CPU) over {every} s: {:.2} cores in all, {busy} threads at 5% or more; {}",
                total,
                text.join("; ")
            );
        }
    });
}

/// Every thread of this process but the calling one, opened for queries.
fn threads_of_process() -> Vec<(u32, HANDLE)> {
    threads_of_process_with(THREAD_QUERY_INFORMATION)
}

/// Every thread of this process but the calling one, opened with `access`.
pub(crate) fn threads_of_process_with(access: u32) -> Vec<(u32, HANDLE)> {
    // SAFETY: plain queries.
    let (me, process) = unsafe { (GetCurrentThreadId(), GetCurrentProcess()) };
    let mut threads = Vec::new();
    let mut last: HANDLE = std::ptr::null_mut();
    loop {
        let mut next: HANDLE = std::ptr::null_mut();
        // SAFETY: as in `dump_stacks`.
        let status = unsafe { NtGetNextThread(process, last, access, 0, 0, &mut next) };
        if !last.is_null() && !threads.iter().any(|&(_, h)| h == last) {
            // SAFETY: a handle the last call opened and nothing keeps.
            unsafe { CloseHandle(last) };
        }
        if status != 0 || next.is_null() {
            break;
        }
        // SAFETY: a thread handle just opened.
        let id = unsafe { GetThreadId(next) };
        if id != me {
            threads.push((id, next));
        }
        last = next;
    }
    threads
}

/// The physical cores of processor group 0 as their logical-processor masks
/// (`GetLogicalProcessorInformationEx`, `RelationProcessorCore`), in the
/// system's order; empty if it cannot say.
pub fn core_masks() -> Vec<usize> {
    const RELATION_PROCESSOR_CORE: u32 = 0;
    let mut len = 0u32;
    // SAFETY: asks the length only.
    unsafe { GetLogicalProcessorInformationEx(RELATION_PROCESSOR_CORE, std::ptr::null_mut(), &mut len) };
    let mut buf = vec![0u8; len as usize];
    // SAFETY: a buffer of the length asked for.
    if len == 0 || unsafe { GetLogicalProcessorInformationEx(RELATION_PROCESSOR_CORE, buf.as_mut_ptr(), &mut len) } == 0 {
        return Vec::new();
    }
    core_masks_in(&buf[..len as usize])
}

/// [`core_masks`] from the system's records: each is `Relationship` (u32),
/// `Size` (u32), then `PROCESSOR_RELATIONSHIP`: flags, efficiency class,
/// 20 reserved bytes, `GroupCount` (u16 at +30) and the group masks
/// (`GROUP_AFFINITY`: mask at +32, group at +40).
fn core_masks_in(buf: &[u8]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 48 <= buf.len() {
        let rel = u32::from_le_bytes(buf[at..at + 4].try_into().unwrap_or_default());
        let size = u32::from_le_bytes(buf[at + 4..at + 8].try_into().unwrap_or_default()) as usize;
        if size == 0 {
            break;
        }
        let groups = u16::from_le_bytes(buf[at + 30..at + 32].try_into().unwrap_or_default());
        let mask = usize::from_le_bytes(buf[at + 32..at + 40].try_into().unwrap_or_default());
        let group = u16::from_le_bytes(buf[at + 40..at + 42].try_into().unwrap_or_default());
        if rel == 0 && groups >= 1 && group == 0 && mask != 0 {
            out.push(mask);
        }
        at += size;
    }
    out
}

/// Sets the affinity of every thread of this process (the caller's too)
/// whose id is not in `except` to `mask`; how many took it.
pub fn pin_others(except: &[u32], mask: usize) -> usize {
    let mut n = 0;
    let me = unsafe { GetCurrentThreadId() };
    let mut all = threads_of_process_with(THREAD_QUERY_INFORMATION | THREAD_SET_INFORMATION);
    // SAFETY: the pseudo handle of the calling thread.
    if !except.contains(&me) && unsafe { SetThreadAffinityMask(GetCurrentThread(), mask) } != 0 {
        n += 1;
    }
    for (id, h) in all.drain(..) {
        // SAFETY: a handle opened with set rights.
        if !except.contains(&id) && unsafe { SetThreadAffinityMask(h, mask) } != 0 {
            n += 1;
        }
        // SAFETY: opened by `threads_of_process_with`.
        unsafe { CloseHandle(h) };
    }
    n
}

/// Sets the calling thread's affinity to `mask` (nonzero: it took it).
pub fn pin_me(mask: usize) -> bool {
    // SAFETY: the pseudo handle of the calling thread.
    unsafe { SetThreadAffinityMask(GetCurrentThread(), mask) != 0 }
}

#[cfg(test)]
mod pin_tests {
    #[test]
    fn core_masks_read_from_records() {
        // Two core records (relationship 0) and a cache record (2) between.
        let mut buf = Vec::new();
        for (rel, mask) in [(0u32, 0b11usize), (2, 0xFF), (0, 0b1100)] {
            let mut r = vec![0u8; 48];
            r[0..4].copy_from_slice(&rel.to_le_bytes());
            r[4..8].copy_from_slice(&48u32.to_le_bytes());
            r[30..32].copy_from_slice(&1u16.to_le_bytes());
            r[32..40].copy_from_slice(&mask.to_le_bytes());
            buf.extend(r);
        }
        assert_eq!(super::core_masks_in(&buf), vec![0b11, 0b1100]);
    }
}

/// Threads that record the title's render phases (each registers itself
/// on its first phase, [`profile_thread`]), for the sampler of
/// `LARP_PROFILE`.
static PROFILED: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());
/// Whether `LARP_PROFILE` is set (read once).
static PROFILE_ON: std::sync::OnceLock<Option<(f64, f64)>> = std::sync::OnceLock::new();

fn profile_window() -> Option<(f64, f64)> {
    *PROFILE_ON.get_or_init(|| {
        let v = std::env::var("LARP_PROFILE").ok()?;
        let mut it = v.split(',').map(|t| t.trim().parse::<f64>());
        let start = it.next()?.ok()?;
        let secs = it.next()?.ok()?;
        Some((start, secs))
    })
}

/// Called on the title's render-phase threads at each phase: registers the
/// calling thread once for `LARP_PROFILE`'s sampler. Free when it is off.
pub fn profile_thread() {
    thread_local!(static SEEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if profile_window().is_none() || SEEN.with(|s| s.replace(true)) {
        return;
    }
    // SAFETY: plain query.
    let me = unsafe { GetCurrentThreadId() };
    PROFILED.lock().unwrap_or_else(|e| e.into_inner()).push(me);
}

/// `LARP_PROFILE=<start s>,<seconds>`: from `start` seconds after the
/// process starts, for `seconds`, the render-phase threads' stacks are
/// sampled about every millisecond (each thread suspended for its unwind),
/// and the distinct stacks with their counts are written to
/// `LARP_PROFILE_OUT` (default `larp-profile.txt` in the temp folder): one
/// line `<count> <thread id> <frame>;<frame>;...`, innermost first, each
/// frame `module+rva`. A statistical profile of the recording threads,
/// title and layer code together (12-10, per-draw cost).
fn profile_on_schedule() {
    let Some((start_s, secs)) = profile_window() else { return };
    let started = std::time::Instant::now();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs_f64(start_s.max(0.0)));
        let until = std::time::Instant::now() + std::time::Duration::from_secs_f64(secs.max(0.1));
        let mut counts: std::collections::HashMap<(u32, Vec<u64>), u32> = std::collections::HashMap::new();
        let mut handles: Vec<(u32, HANDLE)> = Vec::new();
        let mut refreshed = std::time::Instant::now() - std::time::Duration::from_secs(10);
        let (mut rounds, mut samples) = (0u64, 0u64);
        let access = THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION;
        while std::time::Instant::now() < until {
            if refreshed.elapsed() > std::time::Duration::from_secs(1) {
                let want = PROFILED.lock().unwrap_or_else(|e| e.into_inner()).clone();
                for (id, h) in threads_of_process_with(access) {
                    if want.contains(&id) && !handles.iter().any(|&(i, _)| i == id) {
                        handles.push((id, h));
                    } else {
                        // SAFETY: a handle just opened and not kept.
                        unsafe { CloseHandle(h) };
                    }
                }
                refreshed = std::time::Instant::now();
            }
            for &(id, h) in &handles {
                let (mut frames, _) = frames_of(h);
                if frames.is_empty() {
                    continue;
                }
                frames.truncate(28);
                *counts.entry((id, frames)).or_insert(0) += 1;
                samples += 1;
            }
            rounds += 1;
            std::thread::sleep(std::time::Duration::from_micros(500));
        }
        let out = std::env::var("LARP_PROFILE_OUT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir().join("larp-profile.txt"));
        let mut text = String::new();
        let mut names: std::collections::HashMap<u64, String> = std::collections::HashMap::new();
        for ((id, frames), n) in &counts {
            let line: Vec<String> = frames
                .iter()
                .map(|&pc| names.entry(pc).or_insert_with(|| locate(pc as usize)).clone())
                .collect();
            text.push_str(&format!("{n} {id} {}\n", line.join(";")));
        }
        let wrote = std::fs::write(&out, text).is_ok();
        let took = started.elapsed().as_secs_f64() - start_s;
        eprintln!(
            "larp: LARP_PROFILE: {samples} samples of {} threads in {rounds} rounds over {took:.1} s, {} distinct stacks, written to {} ({})",
            handles.len(),
            counts.len(),
            out.display(),
            if wrote { "ok" } else { "FAILED" }
        );
        for (_, h) in handles {
            // SAFETY: handles opened above and kept until here.
            unsafe { CloseHandle(h) };
        }
    });
}
