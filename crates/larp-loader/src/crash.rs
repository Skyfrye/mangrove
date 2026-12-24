//! Names the faulting code when title code crashes.
//!
//! A vectored handler sees every exception first, so it only prints the
//! kinds that end a process (access violations and the like, and
//! breakpoints: titles assert with `int3`, fatal without a debugger) as
//! first-chance, since a handler may still take them (ntdll's loader does
//! with its own probes). What nobody handles, of any kind (an uncaught C++
//! exception too), is reported from the unhandled-exception filter
//! (`report_unhandled`, which the runtime calls ahead of the title's own)
//! and appended to the crash log, with the title's last debug output, which
//! often states the reason. Panics of ours go to the crash log too.

use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{
    EXCEPTION_ACCESS_VIOLATION, EXCEPTION_BREAKPOINT, EXCEPTION_ILLEGAL_INSTRUCTION,
    EXCEPTION_INT_DIVIDE_BY_ZERO, EXCEPTION_PRIV_INSTRUCTION, EXCEPTION_STACK_OVERFLOW, HMODULE,
};

use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, EXCEPTION_POINTERS, M128A, RtlLookupFunctionEntry,
    RtlVirtualUnwind, SetUnhandledExceptionFilter, UNW_FLAG_NHANDLER,
};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits;

const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
/// Frames listed per report.
pub(crate) const MAX_FRAMES: usize = 40;

/// The file crash reports are appended to, besides being printed.
static LOG: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Also appends every unhandled-exception report and panic to `file`, so a
/// crash can be read after the console is gone.
pub fn log_crashes_to(file: std::path::PathBuf) {
    if LOG.set(file).is_ok() {
        let print = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            print(info);
            append_to_log(&format!(
                "larp: panic on thread {:?}: {info}\n{}",
                std::thread::current().name().unwrap_or("?"),
                title_output()
            ));
        }));
    }
}

/// Appends a failure that is not an exception (the host GPU's) to the crash
/// log, with the title's last debug output, and prints it.
pub fn log_crash(text: &str) {
    let text = format!("{text}
{}", title_output());
    eprint!("{text}");
    append_to_log(&text);
}

fn append_to_log(text: &str) {
    use std::io::Write;
    let Some(file) = LOG.get() else { return };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let opened = std::fs::OpenOptions::new().create(true).append(true).open(file);
    if let Ok(mut f) = opened {
        let _ = write!(f, "unix time {now}, process {}\n{text}\n", std::process::id());
    }
}

/// The title's last lines of debug output, kept for crash reports.
static SAID: std::sync::Mutex<std::collections::VecDeque<String>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
const SAID_LINES: usize = 8;

/// Keeps a line of the title's debug output for the next crash report.
pub fn note_title_output(line: &str) {
    if line.is_empty() {
        return;
    }
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.len() == SAID_LINES {
        said.pop_front();
    }
    said.push_back(line.to_owned());
}

/// The kept lines, one per report line; nothing if another thread holds
/// them (it may be the one that faulted).
fn title_output() -> String {
    let Ok(said) = SAID.try_lock() else {
        return String::new();
    };
    said.iter().map(|l| format!("  title said: {l}\n")).collect()
}

/// Installs the handlers; call once before running title code.
/// A line the crash report adds after the stack, made on the faulting thread
/// ([`add_crash_lines`]).
static NOTE: std::sync::OnceLock<fn() -> String> = std::sync::OnceLock::new();

/// Has each crash report add `note()`'s line (empty: none), made on the
/// faulting thread, e.g. what the host graphics layer last asked of the
/// driver there.
pub fn add_crash_lines(note: fn() -> String) {
    let _ = NOTE.set(note);
}

/// What each layer knows of an address an access violation named ([`add_address_lines`]).
static ADDRESS_NOTE: std::sync::OnceLock<fn(usize) -> String> = std::sync::OnceLock::new();

/// Has each access violation's report add `note(address)`'s lines: who handed the address out
/// and what has become of it. Made on the faulting thread, so it takes no lock it would wait for.
pub fn add_address_lines(note: fn(usize) -> String) {
    let _ = ADDRESS_NOTE.set(note);
}

/// The address space's own record of `address` (its region and the allocation that region is
/// part of) and how much memory Windows has left, for an access violation there.
fn region_line(address: usize) -> String {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    use windows_sys::Win32::System::ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};
    // SAFETY: a zeroed MEMORY_BASIC_INFORMATION is valid.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: reads the address space's bookkeeping, not `address` itself.
    let n = unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) };
    let region = if n == 0 {
        "outside the address space".to_owned()
    } else {
        format!(
            "region {:#x}+{:#x}, allocation from {:#x}, state {:#x}, type {:#x}, protect {:#x} (made with {:#x})",
            info.BaseAddress as usize,
            info.RegionSize,
            info.AllocationBase as usize,
            info.State,
            info.Type,
            info.Protect,
            info.AllocationProtect
        )
    };
    // SAFETY: zeroed is valid for the figures.
    let mut p: PERFORMANCE_INFORMATION = unsafe { std::mem::zeroed() };
    p.cb = size_of::<PERFORMANCE_INFORMATION>() as u32;
    // SAFETY: a structure of that size, ours.
    let memory = if unsafe { K32GetPerformanceInfo(&mut p, p.cb) } != 0 {
        let mb = |pages: usize| (pages as u64 * p.PageSize as u64) >> 20;
        format!("{} MB free, {} MB left to commit", mb(p.PhysicalAvailable), mb(p.CommitLimit.saturating_sub(p.CommitTotal)))
    } else {
        "not read".to_owned()
    };
    format!("  the address: {region}; Windows' memory: {memory}")
}

pub fn report_crashes() {
    unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        unsafe { report_unhandled(info) };
        EXCEPTION_CONTINUE_SEARCH
    }
    if std::env::var_os("LARP_FAULT_REPEATS").is_some_and(|v| v == "1") {
        REPEATS.all.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    // SAFETY: registers handlers that only read the exception they are
    // given; the title's own filter, once it sets one, takes the place of
    // ours and calls `report_unhandled` first.
    unsafe {
        AddVectoredExceptionHandler(0, Some(handler));
        SetUnhandledExceptionFilter(Some(filter));
    }
    #[cfg(feature = "diagnostics")]
    crate::tls_watch::install();
}

/// What the vectored handler reports as it happens.
const FATAL: [i32; 6] = [
    EXCEPTION_ACCESS_VIOLATION,
    EXCEPTION_ILLEGAL_INSTRUCTION,
    EXCEPTION_PRIV_INSTRUCTION,
    EXCEPTION_INT_DIVIDE_BY_ZERO,
    EXCEPTION_STACK_OVERFLOW,
    EXCEPTION_BREAKPOINT,
];

/// Console CPUs are Zen 2: titles use AMD-only instructions Intel CPUs
/// lack. Does their job instead: `clzero` (`0f 01 fc`) zeroes the 64-byte
/// line at `rax`; `monitorx`/`mwaitx` (`0f 01 fa`/`fb`) are wait hints, so
/// a spin loop around them works with mwaitx as a yield.
unsafe fn emulate_amd_only(info: *mut EXCEPTION_POINTERS) -> bool {
    // SAFETY: the system passes valid exception pointers; the faulting
    // instruction's bytes are readable, as the CPU just fetched them.
    unsafe {
        let record = &*(*info).ExceptionRecord;
        let context = &mut *(*info).ContextRecord;
        if record.ExceptionCode != EXCEPTION_ILLEGAL_INSTRUCTION {
            return false;
        }
        let code = context.Rip as *const u8;
        match code.cast::<[u8; 3]>().read_unaligned() {
            [0x0f, 0x01, 0xfc] => ((context.Rax & !63) as *mut u8).write_bytes(0, 64),
            [0x0f, 0x01, 0xfa] => {}
            [0x0f, 0x01, 0xfb] => std::thread::yield_now(),
            _ => {
                // Only bytes inside the faulting instruction's page are read: the next page may
                // not be mapped.
                let room = 0x1000 - (context.Rip as usize & 0xfff);
                let mut bytes = [0u8; 32];
                let n = room.min(bytes.len());
                std::ptr::copy_nonoverlapping(code, bytes.as_mut_ptr(), n);
                if let Some(pass) = clwb_loop(&bytes[..n]) {
                    // A whole write-back loop in one exception (see `clwb_loop`).
                    let limit = *gpr(context, pass.limit);
                    let base = gpr(context, pass.base);
                    *base = if *base <= limit {
                        base.wrapping_add(((limit - *base) / 64 + 1) * 64)
                    } else {
                        base.wrapping_add(64)
                    };
                    let flags = cmp_flags(*base, limit);
                    context.EFlags = context.EFlags & !CMP_FLAGS | flags;
                    context.Rip += pass.len as u64;
                    return true;
                }
                if n >= 15
                    && let Some(len) = clwb_len(bytes[..15].try_into().unwrap_or([0; 15]))
                {
                    // A write-back hint: the PC's memory is coherent, so it has nothing to do.
                    context.Rip += len as u64;
                    return true;
                }
                let Some(len) = sse4a(code, &mut context.Anonymous.FltSave.XmmRegisters) else {
                    return false;
                };
                context.Rip += len as u64;
                return true;
            }
        }
        context.Rip += 3;
    }
    true
}

/// `clwb m8` (`66 [rex] 0f ae /6`, a memory operand), which Intel CPUs before
/// Ice Lake lack: its length, or `None` for any other instruction.
fn clwb_len(code: [u8; 15]) -> Option<usize> {
    let at = if code[1] & 0xf0 == 0x40 { 2 } else { 1 };
    if code[0] != 0x66 || code[at] != 0x0f || code[at + 1] != 0xae {
        return None;
    }
    let modrm = code[at + 2];
    let (mode, rm) = (modrm >> 6, modrm & 7);
    if mode == 3 || (modrm >> 3) & 7 != 6 {
        return None;
    }
    let mut len = at + 3;
    let mut base = rm;
    if rm == 4 {
        base = code[len] & 7;
        len += 1;
    }
    len += match mode {
        0 if rm == 5 || (rm == 4 && base == 5) => 4,
        1 => 1,
        2 => 4,
        _ => 0,
    };
    Some(len)
}

/// A `clwb` write-back loop as the title's compilers build it, one cache line a
/// pass (`base` and `limit` any registers):
///
/// ```text
/// top: clwb [base]
///      add  base, 0x40
///      cmp  base, limit
///      jbe  top
/// ```
///
/// An exception costs about a microsecond and the title writes back whole
/// buffers this way while it loads, so the loop is done in one: `clwb` has
/// nothing to do on the PC, `base` ends past `limit` as the last pass leaves it.
struct ClwbLoop {
    base: u8,
    limit: u8,
    /// Bytes from `clwb` to the instruction after `jbe`.
    len: usize,
}

fn clwb_loop(code: &[u8]) -> Option<ClwbLoop> {
    // clwb [base]: 66 [40|41] 0f ae, ModRM mod 00, reg 6, no SIB or displacement.
    let (rex, at) = match code.get(1)? {
        0x40 | 0x41 => (code[1], 2),
        _ => (0, 1),
    };
    if *code.first()? != 0x66 || code.get(at..at + 2)? != [0x0f, 0xae] {
        return None;
    }
    let modrm = *code.get(at + 2)?;
    let rm = modrm & 7;
    if modrm >> 6 != 0 || (modrm >> 3) & 7 != 6 || rm == 4 || rm == 5 {
        return None;
    }
    let base = rm | (rex & 1) << 3;
    // add base, 0x40: REX.W(+B) 83 /0 ib.
    let add = at + 3;
    if *code.get(add..add + 4)? != [0x48 | base >> 3, 0x83, 0xc0 | (base & 7), 0x40] {
        return None;
    }
    // cmp base, limit: REX.W 39 /r with base in r/m.
    let cmp = add + 4;
    let &[cmp_rex @ 0x48..=0x4f, 0x39, cmp_modrm] = code.get(cmp..cmp + 3)? else {
        return None;
    };
    if cmp_modrm >> 6 != 3 || (cmp_modrm & 7 | (cmp_rex & 1) << 3) != base {
        return None;
    }
    let limit = (cmp_modrm >> 3) & 7 | (cmp_rex & 4) << 1;
    // jbe top.
    let jump = cmp + 3;
    let len = jump + 2;
    if *code.get(jump)? != 0x76 || i64::from(*code.get(jump + 1)? as i8) != -(len as i64) {
        return None;
    }
    (limit != base).then_some(ClwbLoop { base, limit, len })
}

/// The general register numbered `n` as instructions encode it.
fn gpr(context: &mut CONTEXT, n: u8) -> &mut u64 {
    match n & 15 {
        0 => &mut context.Rax,
        1 => &mut context.Rcx,
        2 => &mut context.Rdx,
        3 => &mut context.Rbx,
        4 => &mut context.Rsp,
        5 => &mut context.Rbp,
        6 => &mut context.Rsi,
        7 => &mut context.Rdi,
        8 => &mut context.R8,
        9 => &mut context.R9,
        10 => &mut context.R10,
        11 => &mut context.R11,
        12 => &mut context.R12,
        13 => &mut context.R13,
        14 => &mut context.R14,
        _ => &mut context.R15,
    }
}

/// The status flags `cmp a, b` leaves (CF, PF, AF, ZF, SF, OF) as `EFLAGS` bits.
fn cmp_flags(a: u64, b: u64) -> u32 {
    let r = a.wrapping_sub(b);
    u32::from(a < b)
        | u32::from((r as u8).count_ones().is_multiple_of(2)) << 2
        | (((a ^ b ^ r) >> 4) as u32 & 1) << 4
        | u32::from(r == 0) << 6
        | ((r >> 63) as u32) << 7
        | ((((a ^ b) & (a ^ r)) >> 63) as u32) << 11
}
const CMP_FLAGS: u32 = 0x8d5;

/// SSE4a's `extrq`/`insertq` (register forms, the only ones there are) on
/// the saved XMM registers; returns the instruction's length.
unsafe fn sse4a(code: *const u8, xmm: &mut [M128A; 16]) -> Option<usize> {
    // SAFETY: the caller's code bytes are readable up to the instruction's end.
    let b = |i: usize| unsafe { code.add(i).read() };
    let prefix = b(0);
    let (rex, at) = if b(1) & 0xf0 == 0x40 {
        (b(1), 2)
    } else {
        (0, 1)
    };
    if !matches!(prefix, 0x66 | 0xf2) || b(at) != 0x0f || !matches!(b(at + 1), 0x78 | 0x79) {
        return None;
    }
    let modrm = b(at + 2);
    if modrm >> 6 != 3 {
        return None;
    }
    let dst = usize::from((modrm >> 3) & 7 | (rex & 4) << 1);
    let src = usize::from(modrm & 7 | (rex & 1) << 3);
    let immediate = b(at + 1) == 0x78;
    let (fields, len) = if immediate {
        ((b(at + 3), b(at + 4)), at + 5)
    } else {
        // extrq reads its fields from src's low half, insertq from its high.
        let f = if prefix == 0x66 { xmm[src].Low } else { xmm[src].High as u64 };
        ((f as u8, (f >> 8) as u8), at + 3)
    };
    let (n, at_bit) = (u32::from(fields.0 & 63), u32::from(fields.1 & 63));
    let bits = if n == 0 { 64 } else { n };
    let mask = if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 };
    if prefix == 0x66 {
        // extrq: register form takes its fields from src, works on dst.
        if immediate && (modrm >> 3) & 7 != 0 {
            return None;
        }
        let target = if immediate { src } else { dst };
        xmm[target].Low = (xmm[target].Low >> at_bit) & mask;
    } else {
        let value = (xmm[src].Low & mask) << at_bit;
        xmm[dst].Low = xmm[dst].Low & !(mask << at_bit) | value;
    }
    Some(len)
}

unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    // an instruction of the console's CPU this one lacks: emulated, the title goes on
    // SAFETY: the system passes valid exception pointers.
    if unsafe { (*(*info).ExceptionRecord).ExceptionCode } == EXCEPTION_ILLEGAL_INSTRUCTION {
        // SAFETY: the faulting thread's context, for the exception being dispatched.
        let r = unsafe { crate::console_insn::emulate(&mut *(*info).ContextRecord) };
        if r != 0 {
            return r;
        }
    }
    // SAFETY: the system passes valid exception pointers.
    if unsafe { emulate_amd_only(info) } {
        crate::console_insn::count_fallback();
        return -1; // EXCEPTION_CONTINUE_EXECUTION
    }
    // `LARP_SCRIPT_GUARD=1`: a script's fault through a null object in a call the game made: that call ends, the run goes on
    // SAFETY: the system passes valid exception pointers.
    if unsafe { crate::script_vm::past_null_object(info) } {
        return -1; // EXCEPTION_CONTINUE_EXECUTION
    }
    // `LARP_ENTITY_GUARD=1`: the entity test's read of a model the title does not know: that entity is no match, the run goes on
    // SAFETY: as above.
    if unsafe { crate::entity_test::past_unknown_model(info) } {
        return -1; // EXCEPTION_CONTINUE_EXECUTION
    }
    // SAFETY: as above.
    let (code, at) = unsafe { ((*(*info).ExceptionRecord).ExceptionCode, (*(*info).ExceptionRecord).ExceptionAddress as usize) };
    if FATAL.contains(&code) {
        match REPEATS.note(at) {
            // SAFETY: as above.
            Said::Full => unsafe { report("first-chance exception", info, false) },
            Said::Count(n) => eprintln!(
                "larp: first-chance exception {:#010x} at {}: {n} times so far, each taken by a handler (the first {IN_FULL} are written in full above)",
                code as u32,
                locate(at)
            ),
            Said::Nothing => {}
        }
    }
    EXCEPTION_CONTINUE_SEARCH
}

/// Reports written in full for one faulting instruction before they are only counted.
const IN_FULL: u32 = 3;
/// Faulting instructions counted; any past them is written in full each time, as before.
const COUNTED: usize = 64;

/// How a first-chance exception is said ([`Repeats::note`]).
#[derive(Debug, PartialEq, Eq)]
enum Said {
    Full,
    Count(u32),
    Nothing,
}

/// First-chance exceptions by faulting instruction. A mod that reads memory it is not sure of
/// under a handler of its own faults at the same instruction all day (GrooveAnywhere, 12-21 to
/// 12-22: 500 a minute on a tester's PC), and each report walks the stack and makes about sixty
/// unbuffered writes on the title's thread: 0.2 ms, 2 ms at worst, and 0.9 MB of log a minute.
/// What nobody handles is written in full whatever was counted ([`report_unhandled`]).
/// `LARP_FAULT_REPEATS=1`: every one in full, as before.
struct Repeats {
    at: [std::sync::atomic::AtomicUsize; COUNTED],
    count: [std::sync::atomic::AtomicU32; COUNTED],
    all: std::sync::atomic::AtomicBool,
}

static REPEATS: Repeats = Repeats::new();

impl Repeats {
    const fn new() -> Self {
        Self {
            at: [const { std::sync::atomic::AtomicUsize::new(0) }; COUNTED],
            count: [const { std::sync::atomic::AtomicU32::new(0) }; COUNTED],
            all: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Counts a fault at `at` (atomics only: this runs in the exception handler of any thread).
    fn note(&self, at: usize) -> Said {
        use std::sync::atomic::Ordering::Relaxed;
        if at == 0 || self.all.load(Relaxed) {
            return Said::Full;
        }
        for (slot, count) in self.at.iter().zip(&self.count) {
            let held = match slot.compare_exchange(0, at, Relaxed, Relaxed) {
                Ok(_) => at,
                Err(held) => held,
            };
            if held == at {
                let n = count.fetch_add(1, Relaxed).saturating_add(1);
                return match n {
                    0..=IN_FULL => Said::Full,
                    n if n.is_power_of_two() => Said::Count(n),
                    _ => Said::Nothing,
                };
            }
        }
        Said::Full
    }
}

/// A write to address 0: how the title kills itself on purpose. Its
/// watchdog (`hooks::HEARTBEAT`) writes there 30 s after the frame loop
/// stops (`+0x23cf683`).
fn writes_zero(record: &windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD) -> bool {
    record.ExceptionCode == EXCEPTION_ACCESS_VIOLATION
        && record.NumberParameters >= 2
        && record.ExceptionInformation[0] == 1
        && record.ExceptionInformation[1] == 0
}

/// Whether every thread's stack follows the record of an unhandled crash
/// in the crash log ([`report`] with `to_file`): once a run, at its end.
/// At the title's own kill (`kill`: [`writes_zero`]) they name what the
/// frame loop was stuck in, and `LARP_STACKS_AT_KILL=0` leaves them out;
/// at any other crash `LARP_STACKS_AT_CRASH=0` does. (The first switch is
/// from the upstream fork's d46c566, where it was off by default and the
/// stacks were printed at the first-chance exception, before any record:
/// here they are taken after the record is in the log, on a thread of
/// their own that is waited for 5 s at most ([`stacks_to_log`]), so a
/// fault or a wait while the threads are read costs the stacks and not the
/// record or the end of the process.)
fn stacks_after(kill: bool) -> bool {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let switch = if kill { "LARP_STACKS_AT_KILL" } else { "LARP_STACKS_AT_CRASH" };
    std::env::var_os(switch).is_none_or(|v| v != "0") && !DONE.swap(true, std::sync::atomic::Ordering::Relaxed)
}

/// The id of the thread that reads the threads' stacks after a record
/// ([`stacks_to_log`]; 0: none): a fault of that thread's own, in that
/// reading, is not written to the crash log as a crash of the run's (the
/// launcher reads the log's last record as the cause). Another thread's
/// crash meanwhile is written as before.
static TAKING_STACKS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// How long the crashing thread waits for [`stacks_to_log`]'s thread.
const STACKS_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Every thread's stack into the crash log, as an entry of its own after a
/// crash's record (`kill`: the title's own kill, [`writes_zero`]). Read on
/// a thread of its own, and waited for [`STACKS_WAIT`] at most: the reading
/// suspends each thread in turn and unwinds it while it is suspended
/// (`stacks.rs`), and a thread suspended inside a change of the loader's or
/// the unwinder's tables holds a lock the unwinding waits for. On the
/// crashing thread that wait would have no end and the process would not
/// end either; this way the entry says the stacks were not read and the
/// crash goes on as it did before there were stacks.
fn stacks_to_log(kill: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    let (done, wait) = std::sync::mpsc::channel::<()>();
    let spawned = std::thread::Builder::new().name("larp-crash-stacks".to_owned()).spawn(move || {
        // SAFETY: a plain query.
        TAKING_STACKS.store(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }, Relaxed);
        let mut stacks =
            String::from(if kill { "every thread at the kill above:\n" } else { "every thread at the crash above:\n" });
        crate::stacks::stacks_lines(|l| {
            eprintln!("{l}");
            stacks.push_str(&l);
            stacks.push('\n');
        });
        TAKING_STACKS.store(0, Relaxed);
        append_to_log(&stacks);
        let _ = done.send(());
    });
    if spawned.is_err() || wait.recv_timeout(STACKS_WAIT).is_err() {
        let said = "every thread at the crash above: not read (no thread for it, or the reading did not end within 5 s)\n";
        eprint!("{said}");
        append_to_log(said);
    }
}

/// For an unhandled-exception filter: reports the exception that is about
/// to end the process, and appends it to the crash log.
///
/// # Safety
/// `info` comes from the system, for an exception being dispatched.
pub unsafe fn report_unhandled(info: *const EXCEPTION_POINTERS) {
    // SAFETY: forwarded from the caller.
    unsafe { report("unhandled exception", info, true) };
}

/// The bytes at `at` as hex, as many as the longest x86 instruction (15),
/// but none past the end of `at`'s page: the next page may not be mapped.
/// For an instruction the CPU refused, they name it (`0f 01 fd` is
/// `rdpru`), which the address alone does not.
///
/// # Safety
/// `at`'s page is readable.
unsafe fn instruction_bytes(at: usize) -> String {
    let n = (0x1000 - (at & 0xfff)).min(15);
    // SAFETY: `n` bytes from `at` stay inside its page, which the caller
    // says is readable.
    let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, n) };
    let hex: Vec<_> = bytes.iter().map(|b| format!("{b:02x}")).collect();
    hex.join(" ")
}

/// MSVC's code for a C++ `throw`, and its magic first parameter.
const CPP_EXCEPTION: i32 = 0xE06D_7363_u32 as i32;
const CPP_MAGIC: usize = 0x1993_0520;

/// What a C++ throw threw: the decorated name of its type, then its value
/// where that names the cause (an integer, e.g. an HRESULT; a standard
/// exception's message).
///
/// # Safety
/// `p` are the parameters of a live MSVC throw (`p[0]` the magic).
unsafe fn thrown(p: &[usize]) -> String {
    // SAFETY: the throw's ThrowInfo, its RVAs relative to `p[3]`: catchable
    // type array at +12 (count, then type RVAs), each type's descriptor at
    // +4, whose decorated name starts at +16; the object is at `p[1]`.
    unsafe {
        let rva = |at: usize| (at as *const u32).read_unaligned() as usize;
        let types = p[3] + rva(p[2] + 12);
        let name = |i: usize| {
            let descriptor = p[3] + rva(p[3] + rva(types + 4 + 4 * i) + 4);
            std::ffi::CStr::from_ptr((descriptor + 16) as *const std::ffi::c_char)
                .to_string_lossy()
        };
        let first = name(0);
        let value = match &*first {
            // int, unsigned, long (HRESULT), unsigned long
            ".H" | ".I" | ".J" | ".K" if p[1] != 0 => {
                format!(" = {:#010x}", (p[1] as *const u32).read_unaligned())
            }
            // std::exception keeps its message after the table pointer.
            _ if (0..rva(types)).any(|i| name(i) == ".?AVexception@std@@") => {
                let message = (p[1] as *const *const std::ffi::c_char).add(1).read();
                if message.is_null() {
                    String::new()
                } else {
                    format!(": {}", std::ffi::CStr::from_ptr(message).to_string_lossy())
                }
            }
            _ => String::new(),
        };
        format!("{first}{value}")
    }
}

/// # Safety
/// See [`report_unhandled`].
unsafe fn report(what: &str, info: *const EXCEPTION_POINTERS, to_file: bool) {
    // SAFETY: the system passes valid exception pointers.
    let (record, context) = unsafe { (&*(*info).ExceptionRecord, &*(*info).ContextRecord) };
    let code = record.ExceptionCode;
    let at = record.ExceptionAddress as usize;
    let p = record.ExceptionInformation;
    let detail = if code == EXCEPTION_ACCESS_VIOLATION {
        let kind = match p[0] {
            0 => "read",
            1 => "write",
            _ => "execute",
        };
        format!(" ({kind} {:#x}: {})", p[1], memory_at(p[1]))
    } else if code == CPP_EXCEPTION && record.NumberParameters >= 4 && p[0] == CPP_MAGIC {
        // SAFETY: a live MSVC throw.
        format!(" (C++ {} thrown)", unsafe { thrown(&p) })
    } else if code == EXCEPTION_ILLEGAL_INSTRUCTION || code == EXCEPTION_PRIV_INSTRUCTION {
        // SAFETY: the CPU refused the instruction at `at`, so it fetched it.
        format!(" (code {})", unsafe { instruction_bytes(at) })
    } else {
        String::new()
    };
    // Printed line by line (a fault while unwinding must not lose the
    // lines before it), and kept for the file.
    let mut text = String::new();
    let mut line = |l: String| {
        eprintln!("{l}");
        text.push_str(&l);
        text.push('\n');
    };
    line(format!(
        "larp: {what} {:#010x} at {}{detail}",
        code as u32,
        locate(at)
    ));
    // Said right under the address, where it is read first, and before the frames: a fault
    // while unwinding must not lose it. (Ported from larpcity/larp #5348, 4daa5d78.)
    if to_file && let Some(lines) = known_end_lines(at) {
        for l in lines {
            line(l);
        }
    }
    line(format!(
        "  rax {:#x} rbx {:#x} rcx {:#x} rdx {:#x} rsi {:#x} rdi {:#x} rsp {:#x} rbp {:#x}",
        context.Rax,
        context.Rbx,
        context.Rcx,
        context.Rdx,
        context.Rsi,
        context.Rdi,
        context.Rsp,
        context.Rbp
    ));
    line(format!(
        "  r8 {:#x} r9 {:#x} r10 {:#x} r11 {:#x} r12 {:#x} r13 {:#x} r14 {:#x} r15 {:#x}",
        context.R8,
        context.R9,
        context.R10,
        context.R11,
        context.R12,
        context.R13,
        context.R14,
        context.R15
    ));
    for (i, pc) in unwind(*context).into_iter().enumerate() {
        line(format!("  #{i:<2} {}", locate(pc as usize)));
    }
    // What the layers note of the faulting thread's last work (`add_crash_lines`).
    if let Some(note) = NOTE.get() {
        let note = note();
        if !note.is_empty() {
            line(note);
        }
    }
    // A breakpoint is a title assertion. One of them fires on a pointer
    // read from the thread's static block (the texture-request job's lists
    // at +0x188 to +0x1C8): the words
    // there say how wide the write that spoiled it was.
    if code as u32 == 0x8000_0003 {
        if let Some(index) = crate::tls::title_tls_index() {
            let array: usize;
            // SAFETY: the thread's TLS array pointer, a plain load.
            unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
            // SAFETY: the array has the title's slot; its block, if the
            // thread has one, is larger than the words read.
            let block = if array == 0 { 0 } else { unsafe { ((array + index as usize * 8) as *const usize).read() } };
            if block != 0 {
                // SAFETY: as above.
                let words: Vec<String> =
                    (0x180..0x1D0).step_by(8).map(|at| format!("{:#x}", unsafe { ((block + at) as *const u64).read() })).collect();
                line(format!("  the title's thread-local block at {block:#x}, +0x180 to +0x1c8: {}", words.join(" ")));
                #[cfg(feature = "diagnostics")]
                line(crate::tls_watch::at_assertion(block));
            }
        }
    }
    // An access violation nobody handled: the faulting instruction (which register it read
    // through, without a disassembler) and the memory the registers point at. A field that was
    // written over is told from a wild pointer by the words beside it, which also show how
    // wide the write was. After the frames: a fault here loses none of them. Logging only.
    // (Ported from larpcity/larp #3345, a0507454, gamingwithhomie.)
    if to_file && code == EXCEPTION_ACCESS_VIOLATION {
        if readable(at, 1) {
            // SAFETY: the instruction's page is readable, checked above.
            line(format!("  code {}", unsafe { instruction_bytes(at) }));
        }
        let registers = [
            ("rax", context.Rax),
            ("rbx", context.Rbx),
            ("rcx", context.Rcx),
            ("rdx", context.Rdx),
            ("rsi", context.Rsi),
            ("rdi", context.Rdi),
            ("r8", context.R8),
            ("r9", context.R9),
            ("r10", context.R10),
            ("r11", context.R11),
            ("r12", context.R12),
            ("r13", context.R13),
            ("r14", context.R14),
            ("r15", context.R15),
        ];
        let mut shown: Vec<usize> = Vec::new();
        for (name, value) in registers {
            let value = value as usize;
            // (Registers that hold the same pointer, or one a few fields on, are shown once.)
            if shown.iter().any(|s| value.abs_diff(*s) < WORDS_BEFORE * 8) {
                continue;
            }
            if let Some(words) = words_near(value) {
                shown.push(value);
                line(format!("  {name} -> {words}"));
            }
        }
    }
    // What the address is (after everything above: a fault in a note loses none of it).
    if to_file && code == EXCEPTION_ACCESS_VIOLATION {
        line(region_line(p[1]));
        if let Some(note) = ADDRESS_NOTE.get() {
            let note = note(p[1]);
            if !note.is_empty() {
                line(note);
            }
        }
    }
    if to_file {
        let said = title_output();
        eprint!("{said}");
        text.push_str(&said);
        // (A fault of the thread that reads the stacks below, in that
        // reading: printed, not a record.)
        // SAFETY: a plain query.
        let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        if TAKING_STACKS.load(std::sync::atomic::Ordering::Relaxed) == me {
            return;
        }
        append_to_log(&text);
        // Every thread's stack as an entry of its own after the record: the
        // record is in the log before the threads are read, so a fault or
        // a wait while they are costs the stacks alone. The play log is
        // replaced at the next start, and the record of the title's own
        // kill held only the watchdog thread's frames (three testers'
        // kills, 12-11 to 12-13, none with a play log); a tester's two
        // crashes in the title's code with three mods loaded (12-14) had
        // the faulting thread's frames and nothing of what the mods'
        // threads were doing.
        let kill = writes_zero(record);
        if stacks_after(kill) {
            stacks_to_log(kill);
        }
    }
}

/// Words listed below and in all around a register's value ([`words_near`]).
const WORDS_BEFORE: usize = 4;
const WORDS_NEAR: usize = 16;

/// Whether `len` bytes at `address` are committed memory that reads do not fault on (no guard
/// page, some access), by the address space's bookkeeping: nothing at `address` is read.
pub(crate) fn readable(address: usize, len: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
    };
    let Some(end) = address.checked_add(len) else {
        return false;
    };
    let mut at = address;
    while at < end {
        // SAFETY: a zeroed MEMORY_BASIC_INFORMATION is valid.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: reads the address space's bookkeeping, not `at` itself.
        let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        if n == 0
            || info.State != MEM_COMMIT
            || info.Protect & (PAGE_GUARD | PAGE_NOACCESS) != 0
            || info.Protect & 0xff == 0
        {
            return false;
        }
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if next <= at {
            return false;
        }
        at = next;
    }
    true
}

/// The [`WORDS_NEAR`] 8-byte words around `address`, from [`WORDS_BEFORE`] words below it (the
/// address taken down to a word), as hex after the address of the first: for a register of a
/// crash report. None for a value that is no pointer to data (a small number, memory that is
/// not there or not readable, an image's pages: code and constants say nothing here).
fn words_near(address: usize) -> Option<String> {
    let start = (address & !7).checked_sub(WORDS_BEFORE * 8)?;
    if start < 0x1_0000 || !readable(start, WORDS_NEAR * 8) || module_of(address).is_some() {
        return None;
    }
    let mut words = Vec::with_capacity(WORDS_NEAR);
    for i in 0..WORDS_NEAR {
        // SAFETY: the words are readable memory, checked above.
        let word = unsafe { ((start + i * 8) as *const u64).read_volatile() };
        words.push(format!("{word:x}"));
    }
    Some(format!("{start:#x}: {}", words.join(" ")))
}

/// For an end of the title whose cause is known (`hooks::known_end`), the report's lines that
/// say it, for the user who reads the address and would otherwise have to look it up.
fn known_end_lines(at: usize) -> Option<[String; 2]> {
    let (image, rva) = module_and_offset(at)?;
    let end = crate::hooks::known_end(&image, rva)?;
    Some([format!("  known cause: {}", end.cause), format!("  what helps: {} (title+{rva:#x})", end.what_helps)])
}

/// Return addresses of the faulting thread's frames, from the faulting
/// instruction up, by the unwind data of each image (the Windows loader
/// registered it for title images too). Code without unwind data (our
/// thunks, leaf functions) is taken to have its return address at `rsp`.
pub(crate) fn unwind(context: CONTEXT) -> Vec<u64> {
    let (mut low, mut high) = (0, 0);
    // SAFETY: writes the current thread's stack bounds.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    unwind_into(context, low, high, &mut frames);
    frames
}

/// A `CONTEXT` at the 16-byte alignment the unwind and capture functions need.
#[repr(C, align(16))]
pub(crate) struct Aligned16(pub(crate) CONTEXT);

/// [`unwind`] for any thread of the process, its stack being `low..high`;
/// pushes no more than `MAX_FRAMES`, so it does not allocate when `frames`
/// has that capacity (another thread may be suspended holding the heap).
pub(crate) fn unwind_into(context: CONTEXT, low: usize, high: usize, frames: &mut Vec<u64>) {
    // `RtlVirtualUnwind` writes the context with 16-byte aligned stores, and
    // windows-sys declares `CONTEXT` without that alignment: a by-value copy on
    // the stack can land 8 bytes off and fault (seen in a debug build).
    let mut aligned = Aligned16(context);
    let context = &mut aligned.0;
    frames.push(context.Rip);
    while frames.len() < MAX_FRAMES {
        // Stop where reading the stack would fault inside this handler.
        let rsp = context.Rsp as usize;
        if rsp < low || rsp + 8 > high {
            break;
        }
        let mut image = 0;
        // Only in a loaded image: an address outside one (a thunk of ours, or
        // a word of the stack that was no return address) is not looked up
        // in the dynamic function tables, whose lookup faulted for one under
        // LARP_PROFILE (12-10).
        let mut header = null_mut();
        // SAFETY: a lookup of the image holding an address, if any.
        let in_image = !unsafe { RtlPcToFileHeader(context.Rip as *const _, &mut header) }.is_null();
        let entry = if in_image {
            // SAFETY: looks up the function table entry covering `Rip`, if any.
            unsafe { RtlLookupFunctionEntry(context.Rip, &mut image, null_mut()) }
        } else {
            null_mut()
        };
        if entry.is_null() {
            // SAFETY: `rsp` is inside this thread's stack.
            context.Rip = unsafe { (rsp as *const u64).read() };
            context.Rsp += 8;
        } else {
            let (mut data, mut frame) = (null_mut(), 0);
            // SAFETY: `entry` belongs to `image`; the context is our copy.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    image,
                    context.Rip,
                    entry,
                    context,
                    &mut data,
                    &mut frame,
                    null_mut(),
                )
            };
        }
        if context.Rip == 0 {
            break;
        }
        frames.push(context.Rip);
    }
}

/// [`unwind_into`] for a sampled thread (`LARP_PROFILE`), which may be
/// anywhere: each step is checked before the unwinder reads the stack by
/// it, as a wrong one faulted inside `RtlVirtualUnwind` (reading 0xfd,
/// 12-10): a function entry must cover the address, in its image, with its
/// unwind data inside the image; an address without one is taken as a
/// leaf's only at the first frame, and a return address found so must
/// follow a call; the stack pointer must rise inside the stack. It stops at
/// the first step that fails.
pub(crate) fn unwind_sampled(context: CONTEXT, low: usize, high: usize, frames: &mut Vec<u64>) {
    unwind_sampled_to(context, low, high, frames, MAX_FRAMES);
}

/// Where the function holding `address` begins, if an unwind entry covers it
/// (a split function's later part is followed back to its first).
pub(crate) fn function_start(address: usize) -> Option<usize> {
    let mut base = 0usize;
    // SAFETY: a lookup; `base` is a local.
    let mut entry = unsafe { RtlLookupFunctionEntry(address as u64, (&raw mut base).cast(), null_mut()) };
    if entry.is_null() || base == 0 {
        return None;
    }
    // SAFETY: the entry and its unwind data lie in the image at `base`
    // (the system found them there); a chained entry follows the codes.
    unsafe {
        for _ in 0..8 {
            let info = (base + (*entry).Anonymous.UnwindInfoAddress as usize) as *const u8;
            if (info.read() >> 3) & 4 == 0 {
                break;
            }
            let codes = usize::from(info.add(2).read());
            entry = info.add(4 + 2 * ((codes + 1) & !1)).cast_mut().cast();
        }
        Some(base + (*entry).BeginAddress as usize)
    }
}

/// [`unwind_sampled`], stopping at `max` frames.
pub(crate) fn unwind_sampled_to(context: CONTEXT, low: usize, high: usize, frames: &mut Vec<u64>, max: usize) {
    let mut aligned = Aligned16(context);
    let context = &mut aligned.0;
    frames.push(context.Rip);
    while frames.len() < max {
        let rsp = context.Rsp as usize;
        if rsp < low || rsp + 8 > high {
            break;
        }
        let mut header = null_mut();
        // SAFETY: a lookup of the image holding an address, if any.
        let base = unsafe { RtlPcToFileHeader(context.Rip as *const _, &mut header) } as usize;
        if base == 0 {
            break;
        }
        let mut image = 0;
        // SAFETY: looks up the function table entry covering `Rip`, if any.
        let entry = unsafe { RtlLookupFunctionEntry(context.Rip, &mut image, null_mut()) };
        if entry.is_null() {
            if frames.len() > 1 {
                break;
            }
            // SAFETY: `rsp` is inside this thread's stack.
            let rip = unsafe { (rsp as *const u64).read() };
            if !after_call(rip) {
                break;
            }
            context.Rip = rip;
            context.Rsp += 8;
        } else {
            // SAFETY: an entry the lookup returned, three words.
            let (begin, end, data) = unsafe { ((*entry).BeginAddress, (*entry).EndAddress, (*entry).Anonymous.UnwindData) };
            let rva = (context.Rip as usize).wrapping_sub(image as usize);
            let size = image_size(image as usize);
            if image as usize != base || !(begin as usize <= rva && rva < end as usize) || data as usize + 4 > size {
                break;
            }
            // A function that addresses its frame by a register (rbp mostly): the unwinder takes
            // the stack pointer from that register, which may not point into this stack (12-19
            // fd6, fd7: faults in RtlVirtualUnwind2 reading reserved memory below the stack, both
            // dense LARP_PROFILE runs crashed within three minutes). Each unwind record of the
            // chain is checked.
            if !frame_register_inside(image as usize, size, data as usize, context, low, high) {
                break;
            }
            let (mut handler_data, mut frame) = (null_mut(), 0);
            // SAFETY: `entry` belongs to `image`, checked above; the context
            // is our copy.
            unsafe {
                RtlVirtualUnwind(UNW_FLAG_NHANDLER, image, context.Rip, entry, context, &mut handler_data, &mut frame, null_mut())
            };
            if (context.Rsp as usize) <= rsp || context.Rsp as usize + 8 > high {
                break;
            }
        }
        if context.Rip == 0 {
            break;
        }
        frames.push(context.Rip);
    }
}

/// For [`unwind_sampled`]: the unwind record at `image + data` (and the records it chains to)
/// names no frame register, or the register less its offset points inside `[low, high)`.
fn frame_register_inside(image: usize, size: usize, mut data: usize, context: &CONTEXT, low: usize, high: usize) -> bool {
    for _ in 0..8 {
        if data + 4 > size {
            return false;
        }
        // SAFETY: four bytes of the image's unwind record, inside the image (checked).
        let [flags, _prolog, codes, frame] = unsafe { ((image + data) as *const [u8; 4]).read() };
        let register = frame & 0x0F;
        if register != 0 {
            let value = match register {
                1 => context.Rcx,
                2 => context.Rdx,
                3 => context.Rbx,
                4 => context.Rsp,
                5 => context.Rbp,
                6 => context.Rsi,
                7 => context.Rdi,
                8 => context.R8,
                9 => context.R9,
                10 => context.R10,
                11 => context.R11,
                12 => context.R12,
                13 => context.R13,
                14 => context.R14,
                _ => context.R15,
            } as usize;
            let offset = usize::from(frame >> 4) * 16;
            match value.checked_sub(offset) {
                Some(sp) if sp >= low && value + 8 <= high => {}
                _ => return false,
            }
        }
        // UNW_FLAG_CHAININFO: a RUNTIME_FUNCTION follows the codes (their count rounded up to even).
        if flags >> 3 & 0x4 == 0 {
            return true;
        }
        let at = data + 4 + (usize::from(codes) + 1) / 2 * 2 * 2;
        if at + 12 > size {
            return false;
        }
        // SAFETY: the chained entry's third word, inside the image (checked).
        data = unsafe { ((image + at + 8) as *const u32).read_unaligned() } as usize;
    }
    false
}

/// The image's size by its headers (0 if they do not read as an image's).
fn image_size(base: usize) -> usize {
    if base == 0 {
        return 0;
    }
    // SAFETY: the headers of a loaded image (`RtlLookupFunctionEntry`'s base).
    unsafe {
        if (base as *const u16).read_unaligned() != 0x5a4d {
            return 0;
        }
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        if (nt as *const u32).read_unaligned() != 0x4550 {
            return 0;
        }
        ((nt + 0x50) as *const u32).read_unaligned() as usize
    }
}

/// Whether `rip` is in a loaded image, right after a call instruction
/// (`call rel32`, or a `call` through a register or memory, `FF /2`).
fn after_call(rip: u64) -> bool {
    let mut header = null_mut();
    // SAFETY: a lookup of the image holding an address, if any.
    let base = unsafe { RtlPcToFileHeader(rip as *const _, &mut header) } as usize;
    let at = rip as usize;
    if base == 0 || at < base + 0x1000 || at >= base + image_size(base) {
        return false;
    }
    // SAFETY: the 7 bytes before `rip`, inside its image past the headers.
    let b = unsafe { ((at - 7) as *const [u8; 7]).read_unaligned() };
    b[2] == 0xe8 || (0..6).any(|k| b[k] == 0xff && (b[k + 1] >> 3) & 7 == 2 && 7 - k >= 2)
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn RtlPcToFileHeader(pc: *const core::ffi::c_void, base: *mut *mut core::ffi::c_void) -> *mut core::ffi::c_void;
}

/// `module+rva`, or the bare address.
pub fn locate(address: usize) -> String {
    module_of(address).unwrap_or_else(|| format!("{address:#x}"))
}

fn module_of(address: usize) -> Option<String> {
    module_and_offset(address).map(|(name, rva)| format!("{name}+{rva:#x}"))
}

/// The file name of the module `address` is in, and the address's offset in it.
pub(crate) fn module_and_offset(address: usize) -> Option<(String, usize)> {
    let mut module: HMODULE = std::ptr::null_mut();
    // SAFETY: looks up the module containing `address`; no reference taken.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
            &mut module,
        )
    };
    if found == 0 {
        return None;
    }
    let mut path = [0u16; 260];
    // SAFETY: `module` is a loaded module; the buffer length is passed.
    let len = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) };
    let path = String::from_utf16_lossy(&path[..len as usize]);
    let name = path.rsplit('\\').next().unwrap_or(&path);
    Some((name.to_owned(), address - module as usize))
}

/// What is at `address`, for an access violation there: nothing, memory
/// reserved and not committed (never, or given back since), a guard page, or the protection the access
/// broke (with the module, for an image's pages). Each points at a different
/// cause: a wild pointer, an allocation whose commit failed, a stack
/// overrun, a write to code or constants.
fn memory_at(address: usize) -> String {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_IMAGE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE,
        PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD,
        PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
    };
    // SAFETY: a zeroed MEMORY_BASIC_INFORMATION is valid.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: reads the address space's bookkeeping, not `address` itself.
    let n = unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) };
    if n == 0 {
        // Above the process's address space: Windows reports a
        // non-canonical address as all ones.
        return "outside the address space".into();
    }
    let protect = match info.State {
        MEM_FREE => return "nothing mapped there".into(),
        MEM_RESERVE => return "reserved, not committed".into(),
        _ if info.Protect & PAGE_GUARD != 0 => return "a guard page".into(),
        _ => match info.Protect & 0xff {
            PAGE_NOACCESS => "no access".into(),
            PAGE_READONLY => "read-only".into(),
            PAGE_READWRITE => "read-write".into(),
            PAGE_WRITECOPY => "copy-on-write".into(),
            PAGE_EXECUTE => "execute-only".into(),
            PAGE_EXECUTE_READ => "read-execute".into(),
            PAGE_EXECUTE_READWRITE => "read-write-execute".into(),
            PAGE_EXECUTE_WRITECOPY => "copy-on-write, executable".into(),
            _ => format!("protection {:#x}", info.Protect),
        },
    };
    match module_of(address) {
        Some(module) if info.Type == MEM_IMAGE => format!("{protect}, in {module}"),
        _ => protect,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repeated_fault_is_written_in_full_three_times_and_then_counted() {
        let r = Repeats::new();
        let said: Vec<Said> = (0..9).map(|_| r.note(0x1311)).collect();
        assert_eq!(said[..3], [Said::Full, Said::Full, Said::Full]);
        assert_eq!(said[3], Said::Count(4));
        assert_eq!(said[4..7], [Said::Nothing, Said::Nothing, Said::Nothing]);
        assert_eq!(said[7], Said::Count(8));
        assert_eq!(said[8], Said::Nothing);
        // Another instruction has a count of its own; past the table every one is in full.
        for at in 1..COUNTED {
            assert_eq!(r.note(0x10_0000 + at), Said::Full);
        }
        assert!((0..20).all(|_| r.note(0x99_0000) == Said::Full));
        r.all.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(r.note(0x1311), Said::Full);
    }

    #[test]
    fn words_near_lists_the_words_around_a_pointer_and_nothing_for_a_number() {
        let words: Vec<u64> = (0..32).map(|i| 0xA000 + i).collect();
        let at = words.as_ptr() as usize + 8 * 8;
        // From four words below, sixteen words; an address inside a word is taken down to it.
        let want: Vec<String> = words[4..20].iter().map(|w| format!("{w:x}")).collect();
        let want = format!("{:#x}: {}", at - 32, want.join(" "));
        assert_eq!(words_near(at).as_deref(), Some(want.as_str()));
        assert_eq!(words_near(at + 3).as_deref(), Some(want.as_str()));
        // Not pointers to data: small numbers, the top of the address space, code.
        for number in [0usize, 4, 0x5f, 0x17ed, usize::MAX - 3, usize::MAX] {
            assert_eq!(words_near(number), None, "{number:#x}");
        }
        assert_eq!(words_near(words_near as fn(usize) -> Option<String> as usize), None);
    }

    #[test]
    fn memory_given_back_is_not_called_never_committed() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // SAFETY: a reservation of the test's own, a page committed, given back and released.
        unsafe {
            let at = VirtualAlloc(std::ptr::null(), 0x10000, MEM_RESERVE, PAGE_READWRITE);
            assert!(!at.is_null());
            VirtualAlloc(at, 0x1000, MEM_COMMIT, PAGE_READWRITE);
            assert_eq!(memory_at(at as usize), "read-write");
            VirtualFree(at, 0x1000, MEM_DECOMMIT);
            assert_eq!(memory_at(at as usize), "reserved, not committed");
            let line = region_line(at as usize + 0x123);
            assert!(line.contains(&format!("allocation from {:#x}", at as usize)), "{line}");
            assert!(line.contains("MB left to commit"), "{line}");
            VirtualFree(at, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn readable_is_false_for_memory_that_is_not_there() {
        let word = 5u64;
        assert!(readable(std::ptr::from_ref(&word) as usize, 8));
        assert!(!readable(0, 1));
        assert!(!readable(usize::MAX - 7, 16));
    }
}
