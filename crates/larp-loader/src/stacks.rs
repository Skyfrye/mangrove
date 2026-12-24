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
    GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};

use crate::crash::{MAX_FRAMES, locate, unwind_sampled};

/// `GetThreadPriority`'s answer when it fails (winbase).
const THREAD_PRIORITY_ERROR_RETURN: i32 = i32::MAX;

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
    if std::env::var("LARP_STALL_LIGHT").is_ok_and(|v| v.trim() == "1") {
        return dump_stacks_light();
    }
    stacks_lines(|l| eprintln!("{l}"));
}

/// `LARP_STALL_LIGHT=1`: every thread's stack is read first and written after, instead of a thread at
/// a time. The plain way writes a line for each frame between two threads, at an ordinary priority:
/// with the processors full it can lose its own while a thread of the title's is still stopped, and
/// a report took 0.25 to 2 s beside the frame it was about (owner's log, 12-23). Here the reader is
/// time-critical and so is each thread for the moment of its read (`lift`), so none stays stopped
/// longer than its own read; nothing is looked up or written before the last thread runs again.
fn dump_stacks_light() {
    let begun = std::time::Instant::now();
    let threads = threads_of_process_with(
        THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION | THREAD_SET_INFORMATION,
    );
    let mut taken = Vec::with_capacity(threads.len());
    // SAFETY: this thread's own priority, read, raised and put back.
    let (me, was) = unsafe { (GetCurrentThread(), GetThreadPriority(GetCurrentThread())) };
    if was != THREAD_PRIORITY_ERROR_RETURN {
        // SAFETY: as above.
        unsafe { SetThreadPriority(me, THREAD_PRIORITY_TIME_CRITICAL) };
    }
    let mut longest = std::time::Duration::ZERO;
    for &(_, thread) in &threads {
        let one = std::time::Instant::now();
        taken.push(frames_and_registers(thread, &mut [0; 15], true));
        longest = longest.max(one.elapsed());
    }
    if was != THREAD_PRIORITY_ERROR_RETURN {
        // SAFETY: as above.
        unsafe { SetThreadPriority(me, was) };
    }
    let took = begun.elapsed();
    eprintln!("larp: stacks of this process's threads follow");
    eprintln!(
        "larp: stacks of {} threads, read in {:.1} ms (the longest {:.2} ms)",
        threads.len(),
        took.as_secs_f64() * 1000.0,
        longest.as_secs_f64() * 1000.0
    );
    for ((id, thread), (frames, (priority, base))) in threads.into_iter().zip(taken) {
        let mut text = format!(
            "  thread {id} \"{}\" start {} priority {priority} (base {base})\n",
            name_of(thread),
            locate(start_of(thread))
        );
        for (i, pc) in frames.into_iter().enumerate() {
            text.push_str(&format!("    #{i:<2} {}\n", locate(pc as usize)));
        }
        // One write a thread, not one a line.
        eprint!("{text}");
        // SAFETY: opened by `threads_of_process_with`, kept until here.
        unsafe { CloseHandle(thread) };
    }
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
pub(crate) fn frames_of(thread: HANDLE) -> (Vec<u64>, (i32, i32)) {
    frames_and_registers(thread, &mut [0; 15], false)
}

/// [`frames_of`], and the general registers but the stack pointer at the
/// top frame (left as they are if the thread cannot be read).
///
/// `lift`: for a thread that is ready but gets no processor. A context is
/// read by the thread itself on its way out of the kernel, so the read waits
/// until it runs (985 ms once). Once it is told to stop, its priority is set
/// to time-critical for the read and then back: it runs only as far as that
/// stop, none of its own code. `thread` needs `THREAD_SET_INFORMATION`.
pub(crate) fn frames_and_registers(thread: HANDLE, registers: &mut [u64; 15], lift: bool) -> (Vec<u64>, (i32, i32)) {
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
    // One reader lifts at a time: a second one would take the first one's
    // lift for the thread's own priority and leave it time-critical for good.
    // (Held only while the thread read is stopped, by a reader that takes it
    // before it stops one, so no thread is stopped holding it by another.)
    static LIFTING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = lift.then(|| LIFTING.lock().unwrap_or_else(|e| e.into_inner()));
    // SAFETY: suspends, reads and resumes a thread that is not this one;
    // nothing between suspend and resume allocates or takes a lock the
    // thread could hold besides the unwinder's own.
    unsafe {
        if SuspendThread(thread) == u32::MAX {
            return (frames, (info.priority, info.base_priority));
        }
        let was = if lift { GetThreadPriority(thread) } else { THREAD_PRIORITY_ERROR_RETURN };
        if was != THREAD_PRIORITY_ERROR_RETURN {
            SetThreadPriority(thread, THREAD_PRIORITY_TIME_CRITICAL);
        }
        if GetThreadContext(thread, &mut context.0) != 0 {
            let c = &context.0;
            *registers = [c.Rax, c.Rcx, c.Rdx, c.Rbx, c.Rbp, c.Rsi, c.Rdi, c.R8, c.R9, c.R10, c.R11, c.R12, c.R13, c.R14, c.R15];
            unwind_sampled(context.0, low, high, &mut frames);
        }
        if was != THREAD_PRIORITY_ERROR_RETURN {
            SetThreadPriority(thread, was);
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
    /// Several readers that lift the same thread's priority leave it as it was.
    #[test]
    fn readers_at_once_leave_a_thread_its_priority() {
        use super::{GetCurrentThread, GetThreadPriority, HANDLE, SetThreadPriority, frames_and_registers};
        use std::os::windows::io::AsRawHandle;
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        use windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL;
        static STOP: AtomicBool = AtomicBool::new(false);
        let read = std::thread::spawn(|| {
            // SAFETY: the calling thread's own handle.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            while !STOP.load(Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(30));
        let handle = read.as_raw_handle() as usize;
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(move || {
                    for _ in 0..500 {
                        frames_and_registers(handle as HANDLE, &mut [0; 15], true);
                    }
                });
            }
        });
        // SAFETY: a live thread's handle.
        let priority = unsafe { GetThreadPriority(handle as HANDLE) };
        STOP.store(true, Relaxed);
        read.join().unwrap();
        assert_eq!(priority, THREAD_PRIORITY_BELOW_NORMAL);
    }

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

/// `LARP_PROFILE_ALL`: a thread stays sampled while it is new (under 10 s) or once a sample
/// of it showed a frame of the title's image.
fn want_kept(
    id: u32,
    with_game: &std::collections::HashSet<u32>,
    added: &std::collections::HashMap<u32, std::time::Instant>,
) -> bool {
    with_game.contains(&id) || added.get(&id).is_none_or(|t| t.elapsed() < std::time::Duration::from_secs(10))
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

/// The update thread's game tick for `LARP_PROFILE`: the thread (0 before its first tick) and
/// when its current tick began, microseconds after [`tick_epoch`] plus one (0: not in a tick).
static TICK_THREAD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static TICK_START_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn tick_epoch() -> std::time::Instant {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *EPOCH.get_or_init(std::time::Instant::now)
}

/// `LARP_PROFILE_TICK_LATE_MS` (default 25): a sample of the update thread taken this long or
/// more into its game tick is tagged `tick:late` (a long tick's time past where an ordinary one
/// ends), before it `tick:early`, outside a tick `tick:outside` (the Reflex sleep, the frame
/// pacer): the outermost frame of the stack.
fn tick_late_us() -> u64 {
    static LATE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *LATE.get_or_init(|| {
        std::env::var("LARP_PROFILE_TICK_LATE_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(25) * 1000
    })
}

const TAG_OUTSIDE: u64 = u64::MAX - 2;
const TAG_EARLY: u64 = u64::MAX - 1;
const TAG_LATE: u64 = u64::MAX;
/// The same three for every other thread's sample: where the update thread's tick stood when it
/// was taken (`at:late` is a job worker's or render thread's time during a long tick).
const AT_OUTSIDE: u64 = u64::MAX - 5;
const AT_EARLY: u64 = u64::MAX - 4;
const AT_LATE: u64 = u64::MAX - 3;

/// Called by the update thread as its game tick begins (`begin`) and ends: puts that thread in
/// `LARP_PROFILE`'s sampler and tags its samples by how far into the tick they fall. Free when
/// the profile is off.
pub fn profile_tick(begin: bool) {
    if profile_window().is_none() {
        return;
    }
    if begin {
        profile_thread();
        // SAFETY: plain query.
        TICK_THREAD.store(unsafe { GetCurrentThreadId() }, std::sync::atomic::Ordering::Relaxed);
        let now = tick_epoch().elapsed().as_micros() as u64 + 1;
        TICK_START_US.store(now, std::sync::atomic::Ordering::Relaxed);
    } else {
        TICK_START_US.store(0, std::sync::atomic::Ordering::Relaxed);
    }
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
        let out = std::env::var("LARP_PROFILE_OUT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir().join("larp-profile.txt"));
        let mut names: std::collections::HashMap<u64, String> = std::collections::HashMap::new();
        // The file is written again every 15 s as well as at the end: a process that ends inside the
        // window (a benchmark closing the title) still leaves what was sampled (12-19).
        let write = |counts: &std::collections::HashMap<(u32, Vec<u64>), u32>, names: &mut std::collections::HashMap<u64, String>| {
            let mut text = String::new();
            for ((id, frames), n) in counts {
                let line: Vec<String> = frames
                    .iter()
                    .map(|&pc| {
                        names
                            .entry(pc)
                            .or_insert_with(|| match pc {
                                TAG_OUTSIDE => "tick:outside".to_owned(),
                                TAG_EARLY => "tick:early".to_owned(),
                                TAG_LATE => "tick:late".to_owned(),
                                AT_OUTSIDE => "at:outside".to_owned(),
                                AT_EARLY => "at:early".to_owned(),
                                AT_LATE => "at:late".to_owned(),
                                _ => locate(pc as usize),
                            })
                            .clone()
                    })
                    .collect();
                text.push_str(&format!("{n} {id} {}\n", line.join(";")));
            }
            let tmp = out.with_extension("tmp");
            std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, &out).is_ok()
        };
        let mut written = std::time::Instant::now();
        let mut handles: Vec<(u32, HANDLE)> = Vec::new();
        let mut refreshed = std::time::Instant::now() - std::time::Duration::from_secs(10);
        let (mut rounds, mut samples) = (0u64, 0u64);
        let access = THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION;
        // `LARP_PROFILE_ALL=1`: every thread of the process but the sampler's own, the title's job
        // workers among them (a game tick that waits for its job graph shows only the wait).
        let all = std::env::var("LARP_PROFILE_ALL").is_ok_and(|v| v.trim() == "1");
        // SAFETY: plain query.
        let sampler = unsafe { GetCurrentThreadId() };
        // With ALL, a thread whose first 10 s of samples never show a frame of the title's image
        // is dropped (the driver's, the host's and our own pools): 177 threads sampled about twice
        // a second each (12-19 fd5); the title's ~25 alone, several times as often.
        let mut game_pc: std::collections::HashMap<u64, bool> = std::collections::HashMap::new();
        let mut with_game: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let mut added: std::collections::HashMap<u32, std::time::Instant> = std::collections::HashMap::new();
        let mut dropped: std::collections::HashSet<u32> = std::collections::HashSet::new();
        while std::time::Instant::now() < until {
            if refreshed.elapsed() > std::time::Duration::from_secs(1) {
                let want = PROFILED.lock().unwrap_or_else(|e| e.into_inner()).clone();
                for (id, h) in threads_of_process_with(access) {
                    if (want.contains(&id) || (all && id != sampler && !dropped.contains(&id)))
                        && !handles.iter().any(|&(i, _)| i == id)
                    {
                        handles.push((id, h));
                        added.insert(id, std::time::Instant::now());
                    } else {
                        // SAFETY: a handle just opened and not kept.
                        unsafe { CloseHandle(h) };
                    }
                }
                refreshed = std::time::Instant::now();
            }
            let tick_thread = TICK_THREAD.load(std::sync::atomic::Ordering::Relaxed);
            let tick_at = {
                let start = TICK_START_US.load(std::sync::atomic::Ordering::Relaxed);
                let now = tick_epoch().elapsed().as_micros() as u64 + 1;
                match start {
                    0 => 0,
                    s if now.saturating_sub(s) >= tick_late_us() => 2,
                    _ => 1,
                }
            };
            for &(id, h) in &handles {
                let (mut frames, _) = frames_of(h);
                if frames.is_empty() {
                    continue;
                }
                frames.truncate(28);
                if all
                    && !with_game.contains(&id)
                    && frames.iter().any(|&pc| *game_pc.entry(pc).or_insert_with(|| locate(pc as usize).starts_with("larp-image-")))
                {
                    with_game.insert(id);
                }
                if tick_thread != 0 {
                    let base = if id == tick_thread { TAG_OUTSIDE } else { AT_OUTSIDE };
                    frames.push(base + tick_at);
                }
                *counts.entry((id, frames)).or_insert(0) += 1;
                samples += 1;
            }
            rounds += 1;
            if all {
                handles.retain(|&(id, h)| {
                    let keep = want_kept(id, &with_game, &added) || id == tick_thread;
                    if !keep {
                        dropped.insert(id);
                        // SAFETY: a handle opened above, dropped from the list here.
                        unsafe { CloseHandle(h) };
                    }
                    keep
                });
            }
            if written.elapsed() > std::time::Duration::from_secs(15) {
                write(&counts, &mut names);
                written = std::time::Instant::now();
            }
            std::thread::sleep(std::time::Duration::from_micros(500));
        }
        let wrote = write(&counts, &mut names);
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
