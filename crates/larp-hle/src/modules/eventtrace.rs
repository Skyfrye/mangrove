//! Diagnostic `LARP_EVENT_TRACE=<start s>,<seconds>` with
//! `LARP_EVENT_TRACE_OUT=<file>`: the title's event and semaphore signals
//! and its waits on objects, each with the time, thread, handle and the
//! place in the title that called, for that window; written as CSV when it
//! ends. Off (one load) unless set. To find the chain of waits between the
//! title's threads that paces its frame.
#![allow(non_snake_case)]

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use crate::runtime;

#[derive(Clone, Copy, Default)]
struct Rec {
    ns: u64,
    handle: u64,
    tid: u32,
    place: u32,
    frame: u32,
    /// 0 set, 1 release semaphore, 2 wait begins, 3 wait ends, 4 multiple wait begins, 5 multiple wait ends, 6 reset
    kind: u8,
    /// wait result, or count of handles
    extra: u32,
}

struct Trace {
    start: Instant,
    from_ns: u64,
    to_ns: u64,
    out: String,
    ring: Box<[std::cell::UnsafeCell<Rec>]>,
    next: AtomicUsize,
    written: AtomicBool,
}
// SAFETY: each slot is written by the one thread that took its index.
unsafe impl Sync for Trace {}

const SLOTS: usize = 1 << 21;

fn trace() -> Option<&'static Trace> {
    static T: OnceLock<Option<Trace>> = OnceLock::new();
    T.get_or_init(|| {
        let spec = std::env::var("LARP_EVENT_TRACE").ok()?;
        let mut it = spec.split(',').filter_map(|v| v.trim().parse::<f64>().ok());
        let from = it.next()?;
        let secs = it.next().unwrap_or(2.0);
        let out = std::env::var("LARP_EVENT_TRACE_OUT").unwrap_or_else(|_| "larp-event-trace.csv".into());
        tracing::info!(from, secs, out, "event trace (LARP_EVENT_TRACE): the title's signals and waits, written at the window's end");
        Some(Trace {
            start: Instant::now(),
            from_ns: (from * 1e9) as u64,
            to_ns: ((from + secs) * 1e9) as u64,
            out,
            ring: (0..SLOTS).map(|_| std::cell::UnsafeCell::new(Rec::default())).collect(),
            next: AtomicUsize::new(0),
            written: AtomicBool::new(false),
        })
    })
    .as_ref()
}

fn place_of(caller: usize) -> u32 {
    runtime::main_image().and_then(|b| caller.checked_sub(b)).unwrap_or(0) as u32
}

fn note(kind: u8, handle: usize, caller: usize, extra: u32) {
    let Some(t) = trace() else { return };
    let ns = t.start.elapsed().as_nanos() as u64;
    if ns < t.from_ns {
        return;
    }
    if ns > t.to_ns {
        if !t.written.swap(true, Ordering::AcqRel) {
            write(t);
        }
        return;
    }
    let i = t.next.fetch_add(1, Ordering::Relaxed);
    if i >= SLOTS {
        return;
    }
    // SAFETY: slot `i` is this call's alone.
    unsafe {
        *t.ring[i].get() = Rec {
            ns: ns - t.from_ns,
            handle: handle as u64,
            tid: windows_sys::Win32::System::Threading::GetCurrentThreadId(),
            place: place_of(caller),
            frame: larp_gpu::frame::current() as u32,
            kind,
            extra,
        };
    }
}

fn write(t: &Trace) {
    use std::io::Write;
    let n = t.next.load(Ordering::Acquire).min(SLOTS);
    // Let calls that took an index finish writing their slot.
    std::thread::sleep(std::time::Duration::from_millis(5));
    let Ok(f) = std::fs::File::create(&t.out) else { return };
    let mut f = std::io::BufWriter::new(f);
    let _ = writeln!(f, "ns,tid,kind,handle,place,frame,extra");
    for slot in &t.ring[..n] {
        // SAFETY: the window has closed; slots are no longer written.
        let r = unsafe { *slot.get() };
        let _ = writeln!(f, "{},{},{},{:#x},{:#x},{},{}", r.ns, r.tid, r.kind, r.handle, r.place, r.frame, r.extra);
    }
    tracing::info!(records = n, out = t.out, "event trace written");
}

type H = *mut core::ffi::c_void;
use windows_sys::Win32::System::Threading as th;

#[unsafe(naked)]
pub(crate) extern "system" fn SetEvent(_h: H) -> i32 {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {f}", f = sym set_event)
}
extern "system" fn set_event(h: H, caller: usize) -> i32 {
    note(0, h as usize, caller, 0);
    // SAFETY: the title's handle.
    unsafe { th::SetEvent(h) }
}
#[unsafe(naked)]
pub(crate) extern "system" fn ResetEvent(_h: H) -> i32 {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {f}", f = sym reset_event)
}
extern "system" fn reset_event(h: H, caller: usize) -> i32 {
    note(6, h as usize, caller, 0);
    // SAFETY: the title's handle.
    unsafe { th::ResetEvent(h) }
}
#[unsafe(naked)]
pub(crate) extern "system" fn ReleaseSemaphore(_h: H, _n: i32, _prev: *mut i32) -> i32 {
    core::arch::naked_asm!("mov r9, [rsp]", "jmp {f}", f = sym release_semaphore)
}
extern "system" fn release_semaphore(h: H, n: i32, prev: *mut i32, caller: usize) -> i32 {
    note(1, h as usize, caller, n as u32);
    // SAFETY: the title's arguments.
    unsafe { th::ReleaseSemaphore(h, n, prev) }
}
#[unsafe(naked)]
pub(crate) extern "system" fn WaitForSingleObject(_h: H, _ms: u32) -> u32 {
    core::arch::naked_asm!("mov r8, [rsp]", "jmp {f}", f = sym wait_one)
}
extern "system" fn wait_one(h: H, ms: u32, caller: usize) -> u32 {
    note(2, h as usize, caller, ms);
    // SAFETY: the title's arguments.
    let r = unsafe { th::WaitForSingleObject(h, ms) };
    note(3, h as usize, caller, r);
    r
}
#[unsafe(naked)]
pub(crate) extern "system" fn WaitForSingleObjectEx(_h: H, _ms: u32, _alertable: i32) -> u32 {
    core::arch::naked_asm!("mov r9, [rsp]", "jmp {f}", f = sym wait_one_ex)
}
extern "system" fn wait_one_ex(h: H, ms: u32, alertable: i32, caller: usize) -> u32 {
    note(2, h as usize, caller, ms);
    // SAFETY: the title's arguments.
    let r = unsafe { th::WaitForSingleObjectEx(h, ms, alertable) };
    note(3, h as usize, caller, r);
    r
}
pub(crate) extern "system" fn WaitForMultipleObjects(n: u32, hs: *const H, all: i32, ms: u32) -> u32 {
    // SAFETY: the title passes `n` handles.
    let first = if n > 0 && !hs.is_null() { (unsafe { *hs }) as usize } else { 0 };
    note(4, first, 0, n);
    // SAFETY: the title's arguments.
    let r = unsafe { th::WaitForMultipleObjects(n, hs, all, ms) };
    let woke = if (r as usize) < n as usize && !hs.is_null() { (unsafe { *hs.add(r as usize) }) as usize } else { first };
    note(5, woke, 0, r);
    r
}

/// Whether the trace is asked for (the exports go in only then).
pub(crate) fn on() -> bool {
    std::env::var_os("LARP_EVENT_TRACE").is_some()
}
