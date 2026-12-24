//! `LARP_CPU_SAMPLE=<file>` (off by default): where the process's processor
//! time goes, thread kind by thread kind, split into the title's code, ours,
//! the kernel (waits and other system calls), the graphics driver, Direct3D
//! and the rest, with the functions under each. Nothing runs unless the
//! switch is set.
//!
//! Every round (`LARP_CPU_SAMPLE_US`, default 1000 us) each thread's cycle
//! count is read. A thread whose count did not move is not touched and
//! charged nothing. One whose count moved is suspended just long enough to
//! read its registers and copy the top of its stack, then resumed; the copy
//! is unwound afterwards. The cycles it ran since its last look go to that
//! sample. A sample that stands right after a `syscall` instruction is in
//! the kernel (a wait or another system call); any other is in user mode.
//!
//! The exact figures are the threads' own: their cycle counts
//! (`QueryThreadCycleTime`) and their kernel and user times
//! (`GetThreadTimes`, which the system keeps by its clock ticks). Each
//! thread's cycles are split into a user part and a kernel part by those
//! times; the user part is shared out over its user-mode samples and the
//! kernel part over its kernel samples, each in proportion to the cycles
//! the samples carry. So a thread that ran and then blocked between two
//! looks (its sample shows the wait) does not put its user time on the
//! wait: the wait's sample gets kernel time only. What is still estimated is
//! where inside user mode the time of such stretches went (assumed spread as
//! in the thread's other user-mode samples); the report gives each kind's
//! share of cycles that ended in a wait, the measure of that guess.
//!
//! Windows: a bench stop's hold when the bench runs ([`cpu_sample_window`]),
//! otherwise every `LARP_CPU_SAMPLE_SECS` (default 60) seconds. Each window
//! appends a block to the file (addresses as `module+rva`, function starts;
//! `perf-1221\tools\cpusample.py` names them from the program's PDB and the
//! game's index) and logs one line of the kinds' totals.
//!
//! `LARP_CPU_SAMPLE_LINES=1` (off): a sample in our own code keeps its
//! address, not its function's start, so the report can name the line.
//!
//! Threads below priority 5 (background work: the driver's compiler, our
//! pipeline makers) are counted, not sampled; a thread whose read takes
//! over 5 ms (it waited for a processor) is left alone for a second.

use std::collections::HashMap;
use std::io::Write as _;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Wdk::System::Threading::{NtQueryInformationThread, ThreadBasicInformation};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, GetThreadTimes, ResumeThread, SetThreadPriority, SuspendThread, THREAD_GET_CONTEXT, THREAD_PRIORITY_TIME_CRITICAL, THREAD_QUERY_INFORMATION,
    THREAD_SUSPEND_RESUME,
};

use crate::crash::{function_start, module_and_offset, unwind_sampled_to};
use crate::frameload::group_of;
use crate::hitchsample::rebase;
use crate::stacks::{BasicInfo, QueryThreadCycleTime, name_of, threads_of_process_with};

/// Addresses kept of a sample.
const DEPTH: usize = 40;
/// Bytes copied from the top of a sampled thread's stack, and the zeroes after them.
const COPY: usize = 48 << 10;
const PAD: usize = 1 << 20;
/// A frame of the world draws thousands; a loading screen a few.
const WORLD_DRAWS: u64 = 1000;

/// The file, if the switch is set (read once).
fn target() -> Option<&'static str> {
    static FILE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    FILE.get_or_init(|| std::env::var("LARP_CPU_SAMPLE").ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty() && v != "0")).as_deref()
}

fn knob(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

/// Whether `LARP_CPU_SAMPLE` is set.
pub fn cpu_sample_on() -> bool {
    target().is_some()
}

/// What the bench asked of the windows: `Some(Some(label))` begin one,
/// `Some(None)` end it; taken by the sampler at its next round.
static ASKED: Mutex<Option<Option<String>>> = Mutex::new(None);
/// The bench has asked for a window: no more timed windows.
static BENCH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A bench stop's hold begins (`Some(label)`) or ends (`None`); the sampler
/// writes the window at its end.
pub fn cpu_sample_window(label: Option<&str>) {
    if !cpu_sample_on() {
        return;
    }
    BENCH.store(true, std::sync::atomic::Ordering::Relaxed);
    *ASKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(label.map(str::to_owned));
}

/// Starts the sampler if the switch is set. `feed` gives the presents so
/// far, the draws so far and the microseconds of the frame the last present
/// ended; `watched` the ids of the threads that record or submit the
/// title's lists.
pub fn cpu_sample_start(feed: fn() -> (u64, u64, u32), watched: fn() -> Vec<u32>) {
    let Some(file) = target() else { return };
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let file = file.to_owned();
        let _ = std::thread::Builder::new().name("larp-cpu-sample".into()).spawn(move || run(&file, feed, watched));
    });
}

#[repr(C, align(16))]
struct Aligned(CONTEXT);

/// Where a sample's innermost address stands.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
enum Class {
    Title = 0,
    Ours = 1,
    /// Right after a `syscall` of a wait or sleep.
    Wait = 2,
    /// Right after another `syscall`.
    Kernel = 3,
    /// The graphics driver (`nv*`).
    Driver = 4,
    /// Direct3D and DXGI.
    D3d = 5,
    /// The system's user-mode code (ntdll, kernelbase, the C runtime).
    System = 6,
    /// Another module.
    Other = 7,
    /// In no module (code we place, for one).
    Unknown = 8,
}

const CLASSES: [&str; 9] = ["title", "ours", "kernel wait", "kernel other", "driver", "d3d", "system", "other module", "no module"];

/// A kind of module.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Title,
    Ours,
    Driver,
    D3d,
    System,
    Other,
}

/// What an address is, looked up once.
#[derive(Clone, Copy)]
struct Place {
    kind: Option<Kind>,
    /// The function's start (absolute), or the address.
    function: u64,
}

#[derive(Default, Clone, Copy)]
struct Tally {
    samples: u64,
    cycles: u64,
}

impl Tally {
    fn add(&mut self, cycles: u64) {
        self.samples += 1;
        self.cycles += cycles;
    }
}

/// A sample's key: its class, the innermost function (or the system call's
/// stub), the innermost function of ours on its stack, the innermost of the
/// title's.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    class: Class,
    inner: u64,
    ours: u64,
    title: u64,
    /// The outermost function of ours under the innermost title frame (the
    /// title's way into ours: a hook or a host call), 0 for none.
    entry: u64,
}

struct Thread {
    id: u32,
    handle: HANDLE,
    teb: *const usize,
    group: u16,
    priority: i32,
    cycles: u64,
    at_present: u64,
    /// At the window's begin: cycles, kernel and user time.
    begin: (u64, u64, u64),
    skip_until: u64,
    low: bool,
    watched: bool,
}

/// One window's samples.
#[derive(Default)]
struct Window {
    label: String,
    began: Option<Instant>,
    tsc: u64,
    frames: u64,
    frame_us: Vec<u32>,
    busiest_record: u64,
    rounds: u64,
    round_us: u64,
    reads: u64,
    slow: u64,
    /// By thread: cycles it ran while it was left alone after a slow read.
    skipped: HashMap<u32, u64>,
    /// By thread (its id) and key.
    exclusive: HashMap<(u32, Key), Tally>,
    /// By thread and function of ours / of the title's anywhere on the stack.
    ours_in: HashMap<(u32, u64), u64>,
    title_in: HashMap<(u32, u64), u64>,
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

fn cycles_of(handle: HANDLE) -> Option<u64> {
    let mut c = 0u64;
    // SAFETY: a live handle with query rights.
    (unsafe { QueryThreadCycleTime(handle, &mut c) } != 0).then_some(c)
}

/// The system calls a thread stands in while it waits or sleeps.
const WAITS: [&str; 13] = [
    "NtWaitForSingleObject",
    "NtWaitForMultipleObjects",
    "NtWaitForAlertByThreadId",
    "NtDelayExecution",
    "NtWaitForKeyedEvent",
    "NtSignalAndWaitForSingleObject",
    "NtRemoveIoCompletion",
    "NtRemoveIoCompletionEx",
    "NtWaitForWorkViaWorkerFactory",
    "NtWaitForMultipleObjects32",
    "NtUserMsgWaitForMultipleObjectsEx",
    "NtGdiDdDDIWaitForSynchronizationObjectFromCpu",
    "NtYieldExecution",
];

struct Names {
    places: HashMap<u64, Place>,
    ours: String,
    /// System call stubs by their address after the `syscall`: name, a wait.
    stubs: HashMap<u64, (String, bool)>,
    /// `LARP_CPU_SAMPLE_LINES=1`: our samples keep their address.
    lines: bool,
}

impl Names {
    fn new() -> Names {
        let ours = module_and_offset(cpu_sample_start as *const () as usize).map(|m| m.0).unwrap_or_default();
        let lines = std::env::var("LARP_CPU_SAMPLE_LINES").is_ok_and(|v| v.trim() == "1");
        Names { places: HashMap::new(), ours, stubs: HashMap::new(), lines }
    }

    fn kind_of(&self, module: &str) -> Kind {
        let low = module.to_ascii_lowercase();
        if low.starts_with("larp-image") {
            Kind::Title
        } else if module == self.ours {
            Kind::Ours
        } else if low.starts_with("nv") || low.starts_with("_nv") {
            Kind::Driver
        } else if low.starts_with("d3d") || low.starts_with("dxgi") || low.starts_with("dxcore") {
            Kind::D3d
        } else if ["ntdll.dll", "kernelbase.dll", "kernel32.dll", "win32u.dll", "ucrtbase.dll", "vcruntime140.dll", "msvcp140.dll", "user32.dll", "gdi32.dll", "combase.dll", "rpcrt4.dll"]
            .contains(&low.as_str())
        {
            Kind::System
        } else {
            Kind::Other
        }
    }

    /// `inner`: the instruction pointer; else a return address (looked up one byte back).
    fn place(&mut self, pc: u64, inner: bool) -> Place {
        let at = if inner { pc } else { pc.wrapping_sub(1) };
        if let Some(&p) = self.places.get(&at) {
            return p;
        }
        let place = match module_and_offset(at as usize) {
            None => Place { kind: None, function: at },
            Some((name, _)) => {
                let kind = self.kind_of(&name);
                Place { kind: Some(kind), function: function_start(at as usize).map_or(at, |f| f as u64) }
            }
        };
        if self.places.len() > 1 << 20 {
            self.places.clear();
        }
        self.places.insert(at, place);
        place
    }

    /// For an instruction pointer in the system's code right after a
    /// `syscall` (0F 05): the stub's name and whether it waits.
    fn stub(&mut self, pc: u64) -> Option<(String, bool)> {
        if let Some(s) = self.stubs.get(&pc) {
            return Some(s.clone());
        }
        let (module, offset) = module_and_offset(pc as usize)?;
        let low = module.to_ascii_lowercase();
        if low != "ntdll.dll" && low != "win32u.dll" {
            return None;
        }
        if offset < 0x1002 {
            return None;
        }
        // SAFETY: the two bytes before an address inside a loaded system image's code.
        let before = unsafe { ((pc - 2) as *const [u8; 2]).read_unaligned() };
        if before != [0x0F, 0x05] {
            return None;
        }
        let name = crate::hitchsample::nearest_export(pc as usize - offset, offset);
        let wait = WAITS.iter().any(|w| name == *w || name.strip_prefix("Zw").is_some_and(|r| r == &w[2..]));
        let s = (name, wait);
        self.stubs.insert(pc, s.clone());
        Some(s)
    }

    /// The sample's key and the functions of ours and the title's on its stack.
    fn key(&mut self, frames: &[u64], ours_in: &mut Vec<u64>, title_in: &mut Vec<u64>) -> Key {
        ours_in.clear();
        title_in.clear();
        let pc = frames[0];
        let stub = self.stub(pc);
        let mut key = Key { class: Class::Unknown, inner: 0, ours: 0, title: 0, entry: 0 };
        let mut last_ours = 0u64;
        for (i, &f) in frames.iter().enumerate() {
            let p = self.place(f, i == 0);
            if i == 0 {
                // A system call by its stub (named by the address after its `syscall`).
                key.inner = if stub.is_some() || (self.lines && p.kind == Some(Kind::Ours)) { pc } else { p.function };
                key.class = match (&stub, p.kind) {
                    (Some((_, true)), _) => Class::Wait,
                    (Some((_, false)), _) => Class::Kernel,
                    (None, Some(Kind::Title)) => Class::Title,
                    (None, Some(Kind::Ours)) => Class::Ours,
                    (None, Some(Kind::Driver)) => Class::Driver,
                    (None, Some(Kind::D3d)) => Class::D3d,
                    (None, Some(Kind::System)) => Class::System,
                    (None, Some(Kind::Other)) => Class::Other,
                    (None, None) => Class::Unknown,
                };
            }
            match p.kind {
                Some(Kind::Ours) => {
                    if key.ours == 0 {
                        // Under the driver, the runtime or the system: our call
                        // site (a return address), to tell the calls apart.
                        key.ours = if i == 0 || key.class == Class::Ours { p.function } else { f };
                    }
                    if !ours_in.contains(&p.function) {
                        ours_in.push(p.function);
                    }
                    last_ours = p.function;
                }
                Some(Kind::Title) => {
                    if key.title == 0 {
                        key.title = p.function;
                        key.entry = last_ours;
                    }
                    if !title_in.contains(&p.function) {
                        title_in.push(p.function);
                    }
                }
                _ => {}
            }
        }
        key
    }

    fn text(&self, address: u64) -> String {
        if address == 0 {
            return "-".to_owned();
        }
        if let Some((name, _)) = self.stubs.get(&address) {
            return format!("ntdll!{name}");
        }
        match module_and_offset(address as usize) {
            Some((name, offset)) => format!("{name}+{offset:#x}"),
            None => format!("{address:#x}"),
        }
    }
}

fn run(file: &str, feed: fn() -> (u64, u64, u32), watched: fn() -> Vec<u32>) {
    let period = Duration::from_micros(knob("LARP_CPU_SAMPLE_US", 1000).clamp(200, 100_000));
    let every = Duration::from_secs(knob("LARP_CPU_SAMPLE_SECS", 60).max(5));
    let access = THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION;
    tracing::info!("LARP_CPU_SAMPLE: sampling every thread that ran, every {} us, into {file}", period.as_micros());
    // SAFETY: the calling thread's pseudo handle.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
    let rdtsc = || {
        // SAFETY: a plain instruction.
        unsafe { core::arch::x86_64::_rdtsc() }
    };
    let (t0, c0) = (Instant::now(), rdtsc());
    let epoch = Instant::now();
    let mut threads: HashMap<u32, Thread> = HashMap::new();
    let mut groups: Vec<String> = Vec::new();
    let mut names = Names::new();
    let mut stack = vec![0u64; (COPY + PAD) / 8];
    let mut frames: Vec<u64> = Vec::with_capacity(DEPTH + 1);
    let (mut ours_in, mut title_in) = (Vec::with_capacity(DEPTH), Vec::with_capacity(DEPTH));
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    let mut refreshed: Option<Instant> = None;
    let (mut last_presents, mut last_draws) = (0u64, 0u64);
    let mut window: Option<Window> = None;
    let mut written = 0u32;
    loop {
        let round = Instant::now();
        let t = epoch.elapsed().as_micros() as u64;
        // The windows: the bench's, else timed ones.
        let asked = ASKED.lock().unwrap_or_else(|e| e.into_inner()).take();
        let bench = BENCH.load(std::sync::atomic::Ordering::Relaxed);
        let close = match &asked {
            Some(_) => true,
            None => !bench && window.as_ref().is_some_and(|w| w.began.is_some_and(|b| b.elapsed() >= every)),
        };
        if close && let Some(w) = window.take() {
            let hz = rdtsc().saturating_sub(c0) as f64 / t0.elapsed().as_secs_f64();
            written += 1;
            write_window(file, &w, &mut threads, &groups, &mut names, hz, rdtsc(), written);
        }
        let begin = match asked {
            Some(Some(label)) => Some(label),
            Some(None) => None,
            None if !bench && window.is_none() => Some(format!("timed {}", written + 1)),
            None => None,
        };
        if refreshed.is_none_or(|at| at.elapsed() > Duration::from_secs(1)) || begin.is_some() {
            let watched_ids = watched();
            let mut seen = std::collections::HashSet::new();
            for (id, handle) in threads_of_process_with(access) {
                seen.insert(id);
                if let Some(th) = threads.get_mut(&id) {
                    if watched_ids.contains(&id) && !th.watched {
                        th.watched = true;
                        th.group = group_number(&mut groups, "title records/submits");
                    }
                    // SAFETY: a handle just opened and not kept.
                    unsafe { CloseHandle(handle) };
                    continue;
                }
                let mut info = BasicInfo { exit_status: 0, teb: std::ptr::null(), client_id: [0; 2], affinity: 0, priority: 0, base_priority: 0 };
                // SAFETY: writes `info`, whose layout and size are the system's.
                let status = unsafe { NtQueryInformationThread(handle, ThreadBasicInformation, (&raw mut info).cast(), size_of::<BasicInfo>() as u32, std::ptr::null_mut()) };
                let Some(cycles) = cycles_of(handle).filter(|_| status == 0 && !info.teb.is_null()) else {
                    // SAFETY: as above.
                    unsafe { CloseHandle(handle) };
                    continue;
                };
                let group = group_number(&mut groups, &group_of(id, handle, &watched_ids));
                let (k, u) = times(handle);
                let begin_now = (cycles, k, u);
                threads.insert(
                    id,
                    Thread {
                        id,
                        handle,
                        teb: info.teb,
                        group,
                        priority: info.priority,
                        cycles,
                        at_present: cycles,
                        // A thread born inside a window counts from its birth.
                        begin: if window.is_some() { (0, 0, 0) } else { begin_now },
                        skip_until: 0,
                        low: info.priority < 5,
                        watched: watched_ids.contains(&id),
                    },
                );
            }
            threads.retain(|id, th| {
                // A thread gone keeps its line until the window is written.
                let keep = seen.contains(id) || window.is_some();
                if !keep {
                    // SAFETY: our handle, dropped with its entry.
                    unsafe { CloseHandle(th.handle) };
                }
                keep
            });
            refreshed = Some(Instant::now());
        }
        if let Some(label) = begin {
            for th in threads.values_mut() {
                let c = cycles_of(th.handle).unwrap_or(th.cycles);
                let (k, u) = times(th.handle);
                th.begin = (c, k, u);
                th.cycles = c;
            }
            window = Some(Window { label, began: Some(Instant::now()), tsc: rdtsc(), ..Window::default() });
        }
        let Some(w) = window.as_mut() else {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        };
        // The frame: per present, the busiest recording thread.
        let (presents, draws, us) = feed();
        let new_frame = presents != last_presents;
        let usable = new_frame && last_presents != 0 && presents == last_presents + 1 && draws.saturating_sub(last_draws) >= WORLD_DRAWS && us < 1_000_000;
        let mut busiest = 0u64;
        for th in threads.values_mut() {
            let Some(cycles) = cycles_of(th.handle) else { continue };
            let ran = cycles.saturating_sub(th.cycles);
            if new_frame {
                if th.watched {
                    busiest = busiest.max(cycles.saturating_sub(th.at_present));
                }
                th.at_present = cycles;
            }
            if ran == 0 || th.low || t < th.skip_until {
                // Not sampled. A low thread's cycles are counted whole, by
                // its counter, at the end; those of a thread left alone go
                // to "not sampled" (until 12-22 they waited for its next
                // sample, which put up to a second under one function).
                if !th.low && ran != 0 {
                    *w.skipped.entry(th.id).or_default() += ran;
                }
                th.cycles = cycles;
                continue;
            }
            frames.clear();
            context.0.ContextFlags = CONTEXT_FULL_AMD64;
            let taken = Instant::now();
            // SAFETY: suspends, reads and resumes a thread that is not this
            // one; nothing between allocates or takes a lock; the TEB's
            // NT_TIB holds the stack base at +8 and the limit at +0x10.
            let copied = unsafe {
                if SuspendThread(th.handle) == u32::MAX {
                    th.low = true;
                    continue;
                }
                let mut copied = None;
                if GetThreadContext(th.handle, &mut context.0) != 0 {
                    let (high, low) = (th.teb.add(1).read(), th.teb.add(2).read());
                    let rsp = context.0.Rsp as usize;
                    if rsp >= low && rsp < high {
                        let len = (high - rsp).min(COPY) & !7;
                        std::ptr::copy_nonoverlapping(rsp as *const u8, stack.as_mut_ptr().cast::<u8>(), len);
                        copied = Some((rsp, len));
                    }
                }
                ResumeThread(th.handle);
                copied
            };
            // Read after the resume: the cycles up to the suspension.
            let cycles = cycles_of(th.handle).unwrap_or(cycles);
            let ran = cycles.saturating_sub(th.cycles);
            th.cycles = cycles;
            w.reads += 1;
            if taken.elapsed() > Duration::from_millis(5) {
                th.skip_until = t + 1_000_000;
                w.slow += 1;
            }
            let Some((rsp, len)) = copied else { continue };
            let (low, high) = rebase(&mut context.0, &mut stack, rsp, len);
            unwind_sampled_to(context.0, low, high, &mut frames, DEPTH);
            if frames.is_empty() {
                continue;
            }
            let key = names.key(&frames, &mut ours_in, &mut title_in);
            w.exclusive.entry((th.id, key)).or_default().add(ran);
            for &f in &ours_in {
                *w.ours_in.entry((th.id, f)).or_default() += ran;
            }
            for &f in &title_in {
                *w.title_in.entry((th.id, f)).or_default() += ran;
            }
        }
        if new_frame {
            if usable {
                w.frames += 1;
                w.frame_us.push(us);
                w.busiest_record += busiest;
            }
            (last_presents, last_draws) = (presents, draws);
        }
        w.rounds += 1;
        w.round_us += round.elapsed().as_micros() as u64;
        std::thread::sleep(period.saturating_sub(round.elapsed()).max(Duration::from_micros(100)));
    }
}

fn group_number(groups: &mut Vec<String>, name: &str) -> u16 {
    match groups.iter().position(|g| g == name) {
        Some(i) => i as u16,
        None => {
            groups.push(name.to_owned());
            (groups.len() - 1) as u16
        }
    }
}

/// Each thread's cycles of the window split into user and kernel by its
/// times, shared out over its samples: (thread id) -> (user factor, kernel
/// factor) to multiply a sample's cycles by, its cycles, kernel and user
/// time (100 ns), and whether it had samples.
struct Share {
    user: f64,
    kernel: f64,
    cycles: u64,
    k: u64,
    u: u64,
    sampled: u64,
    waited: u64,
    /// Its cycles while it was left alone after a slow read.
    skipped: u64,
}

#[allow(clippy::too_many_arguments)]
fn write_window(file: &str, w: &Window, threads: &mut HashMap<u32, Thread>, groups: &[String], names: &mut Names, hz: f64, tsc_now: u64, number: u32) {
    let secs = w.began.map_or(0.0, |b| b.elapsed().as_secs_f64());
    let frames = w.frames.max(1) as f64;
    let ms = |c: f64| c / hz * 1e3 / frames;
    // Per thread: the window's exact figures and the factors.
    let mut user_samples: HashMap<u32, (u64, u64, u64)> = HashMap::new();
    for (&(id, key), tally) in &w.exclusive {
        let e = user_samples.entry(id).or_default();
        match key.class {
            Class::Wait => {
                e.1 += tally.cycles;
                e.2 += tally.cycles;
            }
            Class::Kernel => e.1 += tally.cycles,
            _ => e.0 += tally.cycles,
        }
    }
    let mut shares: HashMap<u32, Share> = HashMap::new();
    for th in threads.values() {
        let cycles = cycles_of(th.handle).unwrap_or(th.cycles).saturating_sub(th.begin.0);
        let skipped = w.skipped.get(&th.id).copied().unwrap_or(0).min(cycles);
        let (k, u) = times(th.handle);
        let (k, u) = (k.saturating_sub(th.begin.1), u.saturating_sub(th.begin.2));
        let (su, sk, sw) = user_samples.get(&th.id).copied().unwrap_or_default();
        // The kernel's share by the thread's times; by the samples if the times are empty.
        let kernel_part = if k + u > 0 { k as f64 / (k + u) as f64 } else if su + sk > 0 { sk as f64 / (su + sk) as f64 } else { 0.0 };
        let seen = (cycles - skipped) as f64;
        let (mut cu, mut ck) = (seen * (1.0 - kernel_part), seen * kernel_part);
        // A part with no sample to carry it goes to the other.
        if su == 0 {
            ck += cu;
            cu = 0.0;
        }
        if sk == 0 {
            cu += ck;
            ck = 0.0;
        }
        shares.insert(
            th.id,
            Share {
                user: if su > 0 { cu / su as f64 } else { 0.0 },
                kernel: if sk > 0 { ck / sk as f64 } else { 0.0 },
                cycles,
                k,
                u,
                sampled: su + sk,
                waited: sw,
                skipped,
            },
        );
    }
    let weight = |id: u32, key: &Key, cycles: u64| -> f64 {
        shares.get(&id).map_or(0.0, |s| cycles as f64 * if matches!(key.class, Class::Wait | Class::Kernel) { s.kernel } else { s.user })
    };
    let mut text = String::new();
    let mut fus = w.frame_us.clone();
    fus.sort_unstable();
    let median = fus.get(fus.len() / 2).copied().unwrap_or(0) as f64 / 1e3;
    let process: u64 = shares.values().map(|s| s.cycles).sum();
    text.push_str(&format!(
        "W {number} \"{}\" {secs:.2} s, {} frames, median {median:.2} ms, process {:.2} CPU-ms a frame, {} rounds ({:.0} us each, {:.1} reads a round, {} slow), tsc {:.0} Hz, at tsc {tsc_now}, began {}\n",
        w.label,
        w.frames,
        ms(process as f64),
        w.rounds,
        w.round_us as f64 / w.rounds.max(1) as f64,
        w.reads as f64 / w.rounds.max(1) as f64,
        w.slow,
        hz,
        w.tsc
    ));
    text.push_str(&format!("B busiest recording thread {:.2} ms a frame\n", ms(w.busiest_record as f64)));
    // Per kind: the totals by class.
    let mut by_group: HashMap<u16, [f64; 11]> = HashMap::new();
    for (&(id, key), tally) in &w.exclusive {
        let Some(th) = threads.get(&id) else { continue };
        by_group.entry(th.group).or_default()[key.class as usize] += weight(id, &key, tally.cycles);
    }
    for th in threads.values() {
        let Some(s) = shares.get(&th.id) else { continue };
        let g = by_group.entry(th.group).or_default();
        g[9] += if s.sampled == 0 { s.cycles } else { s.skipped } as f64;
        g[10] += s.waited as f64;
    }
    let mut totals: HashMap<u16, (f64, f64, f64, f64, u32)> = HashMap::new();
    for th in threads.values() {
        let Some(s) = shares.get(&th.id) else { continue };
        let e = totals.entry(th.group).or_default();
        e.0 += s.cycles as f64;
        e.1 += s.k as f64;
        e.2 += s.u as f64;
        e.3 += s.sampled as f64;
        e.4 += u32::from(s.cycles > 0);
    }
    let mut order: Vec<(&u16, &(f64, f64, f64, f64, u32))> = totals.iter().filter(|(_, t)| ms(t.0) >= 0.02).collect();
    order.sort_by(|a, b| b.1.0.total_cmp(&a.1.0));
    text.push_str(&format!("C kind | threads | CPU-ms a frame | kernel share by times | {} | unsampled | cycles that ended in a wait\n", CLASSES.join(" | ")));
    let mut summary = Vec::new();
    for (g, t) in &order {
        let c = by_group.get(g).copied().unwrap_or_default();
        let cols: Vec<String> = c[..10].iter().map(|&v| format!("{:.2}", ms(v))).collect();
        text.push_str(&format!(
            "G \"{}\" | {} | {:.2} | {:.0}% | {} | {:.0}%\n",
            groups[usize::from(**g)],
            t.4,
            ms(t.0),
            if t.1 + t.2 > 0.0 { t.1 * 100.0 / (t.1 + t.2) } else { 0.0 },
            cols.join(" | "),
            if t.3 > 0.0 { c[10] * 100.0 / t.3 } else { 0.0 }
        ));
        if summary.len() < 6 {
            summary.push(format!("{} {:.1} (title {:.1}, ours {:.1}, kernel {:.1}, driver {:.1})", groups[usize::from(**g)], ms(t.0), ms(c[0]), ms(c[1]), ms(c[2] + c[3]), ms(c[4])));
        }
    }
    // Per thread.
    let mut ths: Vec<&Thread> = threads.values().filter(|th| shares.get(&th.id).is_some_and(|s| ms(s.cycles as f64) >= 0.05)).collect();
    ths.sort_by_key(|th| std::cmp::Reverse(shares[&th.id].cycles));
    for th in ths {
        let s = &shares[&th.id];
        text.push_str(&format!(
            "T {} \"{}\" \"{}\" p{} {:.2} ms a frame, kernel {:.2} user {:.2} ms a frame by times, {} cycles sampled, {:.2} ms a frame not sampled after a slow read{}\n",
            th.id,
            groups[usize::from(th.group)],
            name_of(th.handle),
            th.priority,
            ms(s.cycles as f64),
            s.k as f64 / 1e4 / frames,
            s.u as f64 / 1e4 / frames,
            s.sampled,
            ms(s.skipped as f64),
            if th.low { " (low priority: counted only)" } else { "" }
        ));
    }
    // Exclusive: by kind, class and place.
    let mut ex: HashMap<(u16, Key), (u64, f64)> = HashMap::new();
    for (&(id, key), tally) in &w.exclusive {
        let Some(th) = threads.get(&id) else { continue };
        let e = ex.entry((th.group, key)).or_default();
        e.0 += tally.samples;
        e.1 += weight(id, &key, tally.cycles);
    }
    let mut ex: Vec<((u16, Key), (u64, f64))> = ex.into_iter().filter(|(_, v)| ms(v.1) >= 0.01).collect();
    ex.sort_by(|a, b| b.1.1.total_cmp(&a.1.1));
    for ((g, key), (samples, c)) in ex.iter().take(1500) {
        text.push_str(&format!(
            "E \"{}\" {} {:.3} {samples} {} {} {} {}\n",
            groups[usize::from(*g)],
            CLASSES[key.class as usize].replace(' ', "_"),
            ms(*c),
            names.text(key.inner),
            names.text(key.ours),
            names.text(key.title),
            names.text(key.entry)
        ));
    }
    // Inclusive: functions of ours and of the title's (raw sampled cycles, scaled by each thread's
    // whole factor, as the class is mixed).
    for (tag, map) in [("O", &w.ours_in), ("I", &w.title_in)] {
        let mut inc: HashMap<(u16, u64), f64> = HashMap::new();
        for (&(id, f), &c) in map {
            let (Some(th), Some(s)) = (threads.get(&id), shares.get(&id)) else { continue };
            let factor = if s.sampled > 0 { (s.cycles - s.skipped) as f64 / s.sampled as f64 } else { 0.0 };
            *inc.entry((th.group, f)).or_default() += c as f64 * factor;
        }
        let mut inc: Vec<((u16, u64), f64)> = inc.into_iter().filter(|(_, v)| ms(*v) >= 0.02).collect();
        inc.sort_by(|a, b| b.1.total_cmp(&a.1));
        for ((g, f), c) in inc.iter().take(800) {
            text.push_str(&format!("{tag} \"{}\" {:.3} {}\n", groups[usize::from(*g)], ms(*c), names.text(*f)));
        }
    }
    text.push('\n');
    let ok = std::fs::OpenOptions::new().create(true).append(true).open(file).and_then(|mut f| f.write_all(text.as_bytes())).is_ok();
    tracing::info!(
        "LARP_CPU_SAMPLE window {number} \"{}\": {:.1} s, {} frames, median {median:.2} ms, process {:.1} CPU-ms a frame, busiest recording thread {:.1} ms; {}; {} rounds of {:.0} us; {}",
        w.label,
        secs,
        w.frames,
        ms(process as f64),
        ms(w.busiest_record as f64),
        summary.join("; "),
        w.rounds,
        w.round_us as f64 / w.rounds.max(1) as f64,
        if ok { "written" } else { "NOT written" }
    );
    // Threads gone since: dropped now.
    threads.retain(|_, th| {
        let mut code = 0u32;
        // SAFETY: a live handle.
        let alive = unsafe { windows_sys::Win32::System::Threading::GetExitCodeThread(th.handle, &mut code) } != 0 && code == 259;
        if !alive {
            // SAFETY: our handle.
            unsafe { CloseHandle(th.handle) };
        }
        alive
    });
}
