//! `LARP_HITCH_SAMPLE=1`: what the title's threads did over the whole of a
//! long frame. Off unless the switch is set; nothing here runs otherwise.
//!
//! A snapshot taken at the end of a long frame shows what runs then, not
//! what made the frame long. So a sampler thread keeps a ring of the last
//! 200 ms: each round (0.7 ms aimed at; 2-10 ms with 100 threads running) each thread's cycle count is read, a thread
//! that ran since the last look is suspended for a short unwind (the
//! instruction pointer and a few return addresses, as `LARP_CPUWALL`
//! does), and one that did not keeps its last stack. When a frame in the
//! world ran past `LARP_HITCH_SAMPLE_MS` (default 45) the ring is folded
//! into a report for that frame, at most 30 a run:
//!
//! - per thread, how many of its samples ran in the title's code, in ours,
//!   elsewhere (a driver), and how many stood in a sleep or a wait;
//! - the title's functions by samples (`0x14…` addresses), each with the
//!   count in the frame and in the frames before it in the ring, so a
//!   function that is always there does not read as the cause;
//! - a line of one letter per 2 ms over the ring, with the presents
//!   marked, so the stretch that made the frame long can be seen.
//!
//! `LARP_HITCH_SAMPLE=3` is the light form over every thread that runs (of
//! priority 5 or more): the report also lists what else was in the driver in
//! the rounds where a recording or submitting thread was.
//!
//! `LARP_HITCH_SAMPLE=2` is the light form for finding our calls into the
//! driver: it samples only the threads that record and submit the title's
//! lists (`watched`) and the layer's recording and pipeline threads, about
//! every millisecond, and each report lists the samples by where they stood:
//! the innermost module, the Direct3D frame nearest to us, our return
//! addresses and the title's functions. The program's PDB names them.
//!
//! Behind the same switch the title's `Sleep(1)` loop where its upload
//! ring has no free block is counted ([`hitch_ring_slept`]), per frame, and
//! the timer resolution in effect is logged once.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows_sys::Wdk::System::Threading::{NtQueryInformationThread, ThreadBasicInformation};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, ResumeThread, SetThreadPriority, SuspendThread, THREAD_GET_CONTEXT, THREAD_PRIORITY_TIME_CRITICAL, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};

use crate::crash::{function_start, module_and_offset, unwind_sampled_to};
use crate::stacks::{BasicInfo, QueryThreadCycleTime, name_of, threads_of_process_with};

/// Addresses kept of a sample: the instruction pointer and the return addresses above it.
const DEPTH: usize = 48;
/// Addresses the whole-process form keeps of a sample.
const SHORT: usize = 12;
/// A round of the light form, and the samples its ring holds.
const LIGHT_PERIOD_US: u64 = 900;
const LIGHT_RING: usize = 1 << 14;
/// Lines of a report of the light form.
const CALL_LINES: usize = 200;
/// What the ring is read back over.
const WINDOW_US: u64 = 200_000;
/// A round of the sampler.
const PERIOD_US: u64 = 700;
/// Samples the ring holds (every sampled thread adds one a round).
const RING: usize = 1 << 16;
const MAX_REPORTS: u32 = 30;
/// Bytes copied from the top of a sampled thread's stack, and the zeroes after them.
const COPY: usize = 64 << 10;
const PAD: usize = 1 << 20;
/// One letter of a thread's line.
const BUCKET_US: u64 = 2_000;
const BUCKETS: usize = (WINDOW_US / BUCKET_US) as usize;
/// A frame of the world draws thousands; a loading screen a few.
const WORLD_DRAWS: u64 = 1000;

/// `LARP_HITCH_SAMPLE` (read once): 1 the whole process's threads, 2 the light form, else 0.
fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LARP_HITCH_SAMPLE").as_deref().map(str::trim) {
        Ok("1") => 1,
        Ok("2") => 2,
        Ok("3") => 3,
        _ => 0,
    })
}

/// Whether `LARP_HITCH_SAMPLE` is set.
pub fn hitch_sample_on() -> bool {
    mode() != 0
}

static RING_SLEEPS: AtomicU64 = AtomicU64::new(0);
static RING_SLEEP_NS: AtomicU64 = AtomicU64::new(0);

/// The run's: calls and ns, never taken (`LARP_FRAME_LOAD`).
static RING_ALL: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// The upload ring's sleeps since the start: calls and ns.
pub(crate) fn ring_slept_since_start() -> (u64, u64) {
    (RING_ALL[0].load(Relaxed), RING_ALL[1].load(Relaxed))
}

/// The title slept `took` in its upload ring's wait for a free block (one `Sleep(1)` of the loop).
pub fn hitch_ring_slept(took: Duration) {
    RING_ALL[0].fetch_add(1, Relaxed);
    RING_ALL[1].fetch_add(took.as_nanos() as u64, Relaxed);
    RING_SLEEPS.fetch_add(1, Relaxed);
    RING_SLEEP_NS.fetch_add(took.as_nanos() as u64, Relaxed);
}

/// Starts the sampler if the switch is set. `feed` gives the presents so
/// far, the draws so far and the microseconds of the frame the last
/// present ended; `watched` the ids of the threads that record or submit the
/// title's lists.
pub fn hitch_sample_start(feed: fn() -> (u64, u64, u32), watched: fn() -> Vec<u32>) {
    if !hitch_sample_on() {
        return;
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let bound_ms = std::env::var("LARP_HITCH_SAMPLE_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|&n| n > 0).unwrap_or(45);
        let _ = std::thread::Builder::new().name("larp-hitch-sample".into()).spawn(move || run(feed, watched, bound_ms * 1000));
    });
}

#[repr(C, align(16))]
struct Aligned(CONTEXT);

#[derive(Clone, Copy)]
struct Sample {
    /// Microseconds since the sampler began.
    t: u64,
    thread: u16,
    /// The thread had run since its sample before.
    ran: bool,
    n: u8,
    frames: [u64; DEPTH],
}

struct Thread {
    id: u32,
    handle: HANDLE,
    teb: *const usize,
    cycles: u64,
    priority: i32,
    /// Not sampled before this time: never for background work (priority
    /// under 5, as `LARP_CPUWALL` has it) or a thread that cannot be
    /// suspended, a second after a read that held a round up.
    skip_until: u64,
    n: u8,
    frames: [u64; DEPTH],
}

/// The timer resolution in effect, the coarsest and the finest, in ms.
fn timer_resolution() -> String {
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQueryTimerResolution(coarsest: *mut u32, finest: *mut u32, current: *mut u32) -> i32;
    }
    let (mut coarsest, mut finest, mut current) = (0u32, 0u32, 0u32);
    // SAFETY: three locals of ours.
    let status = unsafe { NtQueryTimerResolution(&mut coarsest, &mut finest, &mut current) };
    if status < 0 {
        return format!("not read (status {status:#x})");
    }
    let ms = |t: u32| f64::from(t) / 1e4;
    format!("{:.3} ms now (coarsest {:.3}, finest {:.3})", ms(current), ms(coarsest), ms(finest))
}

/// Moves a copy of the stack at `rsp`, `len` bytes of it in `stack`, to
/// where it now lies: the registers and every word of it that point into
/// what was copied are aimed at the copy (saved frame pointers). Returns the
/// copy's bounds.
pub(crate) fn rebase(context: &mut CONTEXT, stack: &mut [u64], rsp: usize, len: usize) -> (usize, usize) {
    let low = stack.as_ptr() as usize;
    let (from, end) = (rsp as u64, (rsp + len) as u64);
    let moved = |v: &mut u64| {
        if *v >= from && *v < end {
            *v = *v - from + low as u64;
        }
    };
    stack[..len / 8].iter_mut().for_each(moved);
    for r in [&mut context.Rsp, &mut context.Rbp, &mut context.Rbx, &mut context.Rsi, &mut context.Rdi, &mut context.R12, &mut context.R13, &mut context.R14, &mut context.R15] {
        moved(r);
    }
    (low, low + len)
}

/// The system calls a thread stands in while it sleeps (first) or waits.
fn stubs() -> Vec<(usize, bool)> {
    const NAMES: [&[u8]; 9] = [
        b"NtDelayExecution\0",
        b"NtWaitForSingleObject\0",
        b"NtWaitForMultipleObjects\0",
        b"NtWaitForAlertByThreadId\0",
        b"NtWaitForKeyedEvent\0",
        b"NtSignalAndWaitForSingleObject\0",
        b"NtRemoveIoCompletion\0",
        b"NtRemoveIoCompletionEx\0",
        b"NtWaitForWorkViaWorkerFactory\0",
    ];
    // SAFETY: looks up exports of a module every process has.
    unsafe {
        let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
        NAMES.iter().enumerate().filter_map(|(i, name)| GetProcAddress(ntdll, name.as_ptr()).map(|f| (f as usize, i == 0))).collect()
    }
}

/// The layer's own threads the light form samples too, by the start of their names.
const OURS_BY_NAME: [&str; 3] = ["larp-pipelines", "larp deferred recording", "larp heap pass"];

fn run(feed: fn() -> (u64, u64, u32), watched: fn() -> Vec<u32>, bound_us: u64) {
    let light = mode() >= 2;
    let every = mode() == 3;
    let (period, ring_len, depth) = if light { (LIGHT_PERIOD_US, LIGHT_RING, DEPTH) } else { (PERIOD_US, RING, SHORT) };
    tracing::info!(
        "LARP_HITCH_SAMPLE: sampling {} about every {:.1} ms, a report for each frame in the world of {} ms or more (at most {MAX_REPORTS}); timer resolution {}",
        if light && !every { "the recording, submitting and pipeline threads" } else { "every thread" },
        period as f64 / 1e3,
        bound_us / 1000,
        timer_resolution()
    );
    let access = THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION;
    let mut threads: Vec<Thread> = Vec::new();
    let empty = Sample { t: 0, thread: 0, ran: false, n: 0, frames: [0; DEPTH] };
    let mut ring: Vec<Sample> = vec![empty; ring_len];
    let mut pushed = 0usize;
    let mut presents: std::collections::VecDeque<u64> = std::collections::VecDeque::new();
    let mut frames: Vec<u64> = Vec::with_capacity(DEPTH + 1);
    let mut reader = Reader::new();
    // The copy of a sampled thread's stack, and zeroes past it that an
    // unwind step reading too far lands in.
    let mut stack = vec![0u64; (COPY + PAD) / 8];
    let epoch = Instant::now();
    let mut refreshed: Option<Instant> = None;
    let (mut last_presents, mut last_draws) = (0u64, 0u64);
    let (mut reports, mut hitches) = (0u32, 0u32);
    // The minute's figures: rounds, their busy time, thread reads, the longest read.
    let (mut rounds, mut busy, mut reads, mut longest) = (0u64, Duration::ZERO, 0u64, Duration::ZERO);
    let mut slow = 0u64;
    // The minute's ring sleeps: calls, ns, frames with one, frames, the most calls and ns in a frame.
    let mut sleeps = [0u64; 6];
    let mut minute = Instant::now();
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    // SAFETY: the calling thread's pseudo handle.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
    loop {
        let round = Instant::now();
        let t = epoch.elapsed().as_micros() as u64;
        if refreshed.is_none_or(|at| at.elapsed() > Duration::from_secs(1)) {
            let wanted = if light { watched() } else { Vec::new() };
            for (id, handle) in threads_of_process_with(access) {
                if threads.len() >= usize::from(u16::MAX)
                    || threads.iter().any(|th| th.id == id)
                    || (light && !every && !wanted.contains(&id) && !OURS_BY_NAME.iter().any(|p| name_of(handle).starts_with(p)))
                {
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
                threads.push(Thread { id, handle, teb: info.teb, cycles, priority: info.priority, skip_until: if info.priority < 5 && !(every && name_of(handle).starts_with("D3D Background")) { u64::MAX } else { 0 }, n: 0, frames: [0; DEPTH] });
            }
            refreshed = Some(Instant::now());
        }
        let (now_presents, now_draws, frame_us) = feed();
        if now_presents != last_presents {
            let (calls, ns) = (RING_SLEEPS.swap(0, Relaxed), RING_SLEEP_NS.swap(0, Relaxed));
            sleeps[0] += calls;
            sleeps[1] += ns;
            sleeps[2] += u64::from(calls > 0);
            sleeps[3] += now_presents - last_presents;
            sleeps[4] = sleeps[4].max(calls);
            sleeps[5] = sleeps[5].max(ns);
            presents.push_back(t);
            while presents.len() > 64 {
                presents.pop_front();
            }
            let frame_us = u64::from(frame_us);
            let in_world = now_draws.saturating_sub(last_draws) >= WORLD_DRAWS;
            if last_presents != 0 && now_presents == last_presents + 1 && in_world && frame_us >= bound_us && frame_us < 1_000_000 {
                hitches += 1;
                if reports < MAX_REPORTS {
                    reports += 1;
                    let head = format!(
                        "hitch {reports}: frame {:.1} ms ending at present {now_presents}, {:.1} s after the sampler began; the upload ring's Sleep path in it: {calls} calls, {:.2} ms",
                        frame_us as f64 / 1e3,
                        t as f64 / 1e6,
                        ns as f64 / 1e6
                    );
                    if light {
                        reader.calls(&head, &ring, pushed, &threads, &watched(), t.saturating_sub(frame_us), t);
                    } else {
                        reader.report(&head, &ring, pushed, &threads, &presents, t.saturating_sub(frame_us), t);
                    }
                }
            }
            (last_presents, last_draws) = (now_presents, now_draws);
        }
        for (index, th) in threads.iter_mut().enumerate() {
            if t < th.skip_until {
                continue;
            }
            let mut cycles = 0u64;
            // SAFETY: a live handle with query rights.
            if unsafe { QueryThreadCycleTime(th.handle, &mut cycles) } == 0 {
                continue;
            }
            let ran = cycles != th.cycles || th.n == 0;
            th.cycles = cycles;
            if ran {
                frames.clear();
                context.0.ContextFlags = CONTEXT_FULL_AMD64;
                let taken = Instant::now();
                // SAFETY: suspends, reads and resumes a thread that is not
                // this one; nothing between allocates or takes a lock; the
                // TEB's NT_TIB holds the stack base at +8 and the limit at
                // +0x10.
                let copied = unsafe {
                    if SuspendThread(th.handle) == u32::MAX {
                        th.skip_until = u64::MAX;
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
                if let Some((rsp, len)) = copied {
                    let (low, high) = rebase(&mut context.0, &mut stack, rsp, len);
                    unwind_sampled_to(context.0, low, high, &mut frames, depth);
                }
                let took = taken.elapsed();
                reads += 1;
                longest = longest.max(took);
                if took > Duration::from_millis(5) {
                    th.skip_until = t + 1_000_000;
                    slow += 1;
                }
                if frames.is_empty() {
                    continue;
                }
                th.n = frames.len().min(DEPTH) as u8;
                th.frames[..usize::from(th.n)].copy_from_slice(&frames[..usize::from(th.n)]);
            }
            ring[pushed % ring_len] = Sample { t, thread: index as u16, ran, n: th.n, frames: th.frames };
            pushed += 1;
        }
        rounds += 1;
        busy += round.elapsed();
        if minute.elapsed() >= Duration::from_secs(60) {
            let secs = minute.elapsed().as_secs_f64();
            tracing::info!(
                "LARP_HITCH_SAMPLE, last {secs:.0} s: {rounds} rounds (one each {:.2} ms, {:.0} us of work and {:.1} thread reads in each, the longest read {} us, {slow} reads over 5 ms), {} of {} threads sampled; the upload ring's Sleep path: {} calls, {:.1} ms, in {} of {} frames, the most in one frame {} calls and {:.2} ms; frames of {} ms or more so far: {hitches}",
                secs * 1e3 / rounds.max(1) as f64,
                busy.as_micros() as f64 / rounds.max(1) as f64,
                reads as f64 / rounds.max(1) as f64,
                longest.as_micros(),
                threads.iter().filter(|th| th.skip_until <= t).count(),
                threads.len(),
                sleeps[0],
                sleeps[1] as f64 / 1e6,
                sleeps[2],
                sleeps[3],
                sleeps[4],
                sleeps[5] as f64 / 1e6,
                bound_us / 1000,
            );
            (rounds, busy, reads, longest) = (0, Duration::ZERO, 0, Duration::ZERO);
            slow = 0;
            sleeps = [0; 6];
            minute = Instant::now();
        }
        std::thread::sleep(Duration::from_micros(period).saturating_sub(round.elapsed()).max(Duration::from_micros(150)));
    }
}

/// Where an address of a sample is.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    /// The title's image: its function's offset.
    Title(u32),
    /// Our program: the offset.
    Ours(u32),
    /// Another module, by its number in [`Reader::modules`].
    Other(u16),
    Unknown,
}

/// What a sample says its thread was doing.
#[derive(Clone, Copy, PartialEq)]
enum Doing {
    Title,
    Ours,
    Other,
    Sleep,
    Wait,
}

impl Doing {
    fn letter(self) -> char {
        match self {
            Doing::Title => 'G',
            Doing::Ours => 'O',
            Doing::Other => 'X',
            Doing::Sleep => 's',
            Doing::Wait => '.',
        }
    }
}

/// A sample read: what its thread did, the other module it was in if any, the title's functions
/// innermost first (three at most), and the innermost address of ours.
struct Read {
    doing: Doing,
    module: Option<u16>,
    title: Vec<u32>,
    ours: Option<u32>,
    /// A frame of ours lies inside the innermost of the title's.
    through_ours: bool,
}

/// A thread's sums for a report; index 0 the long frame, 1 the ring before it.
#[derive(Default)]
struct Sums {
    samples: [u32; 2],
    doing: [[u32; 5]; 2],
    modules: HashMap<u16, u32>,
    /// By the title's innermost function: samples running under it in the
    /// frame, of them with nothing inside it, and before the frame.
    functions: HashMap<u32, [u32; 3]>,
    stacks: HashMap<String, [u32; 2]>,
    waits: HashMap<String, [u32; 2]>,
    ours: HashMap<u32, u32>,
    line: Vec<[u16; 5]>,
}

struct Reader {
    places: HashMap<u64, Place>,
    modules: Vec<String>,
    ours: String,
    stubs: Vec<(usize, bool)>,
}

fn top<K: Clone, V: Copy>(map: &HashMap<K, V>, n: usize, key: impl Fn(&V) -> u32) -> Vec<(K, V)> {
    let mut all: Vec<(K, V)> = map.iter().map(|(k, v)| (k.clone(), *v)).collect();
    all.sort_by_key(|e| std::cmp::Reverse(key(&e.1)));
    all.truncate(n);
    all
}

/// Whether a call key's sample is in the graphics driver or Direct3D (not only waiting on one of ours).
fn in_driver(key: &str) -> bool {
    let mut f = key.split('|').skip(1);
    let inner = f.next().unwrap_or("").to_ascii_lowercase();
    let modules = f.next().unwrap_or("").to_ascii_lowercase();
    let driver = |m: &str| m.starts_with("nv") || m.starts_with("d3d12") || m.starts_with("dxgkrnl");
    driver(&inner) || modules.split(',').any(driver)
}

/// Whether a `pause` (F3 90) stands within 48 bytes of `pc`: a spin wait.
fn spins(pc: usize) -> bool {
    let (from, len) = (pc.saturating_sub(48), 96);
    // Not across a page: the next may not be there.
    let from = from.max(pc & !0xFFF);
    let len = len.min((pc | 0xFFF) + 1 - from);
    // SAFETY: inside the page of code the thread was running.
    let code = unsafe { std::slice::from_raw_parts(from as *const u8, len) };
    code.windows(2).any(|w| w == [0xF3, 0x90])
}

/// The export of the image at `base` nearest under `offset`, and the distance past it.
pub(crate) fn nearest_export(base: usize, offset: usize) -> String {
    let u32_at = |at: usize| {
        // SAFETY: inside a loaded image's headers and export tables.
        unsafe { ((base + at) as *const u32).read_unaligned() as usize }
    };
    // PE32+: the export directory is the first data directory.
    let nt = u32_at(0x3C);
    let dir = u32_at(nt + 0x88);
    if dir == 0 {
        return format!("+{offset:#x}");
    }
    let (names, functions, name_at, ordinal_at) = (u32_at(dir + 0x18), u32_at(dir + 0x1C), u32_at(dir + 0x20), u32_at(dir + 0x24));
    let mut best: Option<(usize, usize)> = None;
    for i in 0..names {
        // SAFETY: as above.
        let ordinal = unsafe { ((base + ordinal_at + 2 * i) as *const u16).read_unaligned() as usize };
        let rva = u32_at(functions + 4 * ordinal);
        if rva <= offset && best.is_none_or(|(b, _)| rva > b) {
            best = Some((rva, i));
        }
    }
    let Some((_, i)) = best else {
        return format!("+{offset:#x}");
    };
    // SAFETY: an export's name is a terminated string in the image.
    let name = unsafe { std::ffi::CStr::from_ptr((base + u32_at(name_at + 4 * i)) as *const std::ffi::c_char) };
    name.to_string_lossy().into_owned()
}

/// The title's image is linked at this base; its functions are named by it.
const TITLE_BASE: u64 = 0x1_4000_0000;

impl Reader {
    fn new() -> Reader {
        let ours = module_and_offset(hitch_sample_start as *const () as usize).map(|m| m.0).unwrap_or_default();
        Reader { places: HashMap::new(), modules: Vec::new(), ours, stubs: stubs() }
    }

    /// Where `pc` is; `inner` for the instruction pointer, else a return address (the call is before it).
    fn place(&mut self, pc: u64, inner: bool) -> Place {
        let at = if inner { pc } else { pc.wrapping_sub(1) };
        if let Some(&p) = self.places.get(&at) {
            return p;
        }
        let place = match module_and_offset(at as usize) {
            None => Place::Unknown,
            Some((name, offset)) if name.to_ascii_lowercase().starts_with("larp-image") => {
                let start = function_start(at as usize).map_or(offset, |s| offset.saturating_sub((at as usize).saturating_sub(s)));
                Place::Title(start as u32)
            }
            Some((name, offset)) if name == self.ours => Place::Ours(offset as u32),
            Some((name, _)) => {
                let number = self.modules.iter().position(|m| *m == name).unwrap_or_else(|| {
                    self.modules.push(name);
                    self.modules.len() - 1
                });
                Place::Other(number as u16)
            }
        };
        self.places.insert(at, place);
        place
    }

    fn read(&mut self, s: &Sample) -> Read {
        let pc = s.frames[0] as usize;
        let stub = self.stubs.iter().find(|&&(f, _)| (f..f + 0x20).contains(&pc)).map(|&(_, sleep)| sleep);
        let mut r = Read { doing: Doing::Other, module: None, title: Vec::new(), ours: None, through_ours: false };
        let mut owner = None;
        for (i, &frame) in s.frames[..usize::from(s.n)].iter().enumerate() {
            match self.place(frame, i == 0) {
                Place::Title(f) => {
                    owner.get_or_insert(Doing::Title);
                    if r.title.last() != Some(&f) && r.title.len() < 3 {
                        r.title.push(f);
                    }
                }
                Place::Ours(at) => {
                    owner.get_or_insert(Doing::Ours);
                    r.ours.get_or_insert(at);
                    r.through_ours |= r.title.is_empty();
                }
                Place::Other(m) => {
                    if owner.is_none() {
                        r.module.get_or_insert(m);
                    }
                }
                Place::Unknown => {}
            }
        }
        r.doing = match stub {
            Some(true) => Doing::Sleep,
            Some(false) => Doing::Wait,
            None if !s.ran => Doing::Wait,
            // In a module of neither's (a driver, the system) however it was reached.
            None if r.module.is_some() => Doing::Other,
            None => owner.unwrap_or(Doing::Other),
        };
        r
    }

    fn stack_text(&self, r: &Read) -> String {
        let mut parts: Vec<String> = Vec::new();
        if r.doing == Doing::Other
            && let Some(m) = r.module
        {
            parts.push(self.modules[usize::from(m)].clone());
        }
        if r.through_ours {
            parts.push("ours".to_owned());
        }
        parts.extend(r.title.iter().map(|&f| format!("{:#x}", TITLE_BASE + u64::from(f))));
        if parts.is_empty() { "?".to_owned() } else { parts.join("<") }
    }

    /// The light form's name of an address outside the title and us.
    fn outside(&mut self, pc: u64, inner: bool) -> Option<(String, usize)> {
        let at = if inner { pc } else { pc.wrapping_sub(1) };
        module_and_offset(at as usize)
    }

    /// Where a sample stood, as one line of text.
    fn call_key(&mut self, s: &Sample) -> String {
        let pc = s.frames[0] as usize;
        let stub = self.stubs.iter().find(|&&(f, _)| (f..f + 0x20).contains(&pc)).map(|&(_, sleep)| sleep);
        let state = match stub {
            Some(true) => "sleep",
            Some(false) => "wait",
            None if !s.ran => "idle",
            None => "run",
        };
        let mut inner = String::new();
        let mut modules: Vec<String> = Vec::new();
        let mut api = String::new();
        let mut ours: Vec<String> = Vec::new();
        let mut title: Vec<String> = Vec::new();
        for (i, &frame) in s.frames[..usize::from(s.n)].iter().enumerate() {
            match self.place(frame, i == 0) {
                Place::Title(f) => {
                    if title.len() < 3 {
                        title.push(format!("{:#x}", TITLE_BASE + u64::from(f)));
                    }
                    if i == 0 {
                        inner = "title".to_owned();
                    }
                }
                Place::Ours(at) => {
                    if ours.len() < 5 {
                        ours.push(format!("{at:#x}"));
                    }
                    if i == 0 {
                        inner = "ours".to_owned();
                    }
                }
                Place::Other(m) => {
                    let name = self.modules[usize::from(m)].clone();
                    let low = name.to_ascii_lowercase();
                    if i == 0 {
                        inner = match self.outside(frame, true) {
                            Some((_, offset)) if low == "ntdll.dll" || low == "win32u.dll" || low == "kernelbase.dll" => {
                                format!("{name}!{}", nearest_export(pc - offset, offset))
                            }
                            Some((_, offset)) if low.starts_with("nv") => {
                                format!("{name}+{offset:#x}{}", if spins(pc) { " spin" } else { "" })
                            }
                            _ => name.clone(),
                        };
                    }
                    // The Direct3D frame nearest to us is the call we made.
                    if (low.starts_with("d3d12") || low.starts_with("dxgi")) && ours.is_empty() {
                        if let Some((_, offset)) = self.outside(frame, i == 0) {
                            api = format!("{name}+{offset:#x}");
                        }
                    }
                    if ours.is_empty() && !modules.contains(&name) {
                        modules.push(name);
                    }
                }
                Place::Unknown => {}
            }
        }
        format!("{state}|{inner}|{}|{api}|{}|{}", modules.join(","), ours.join(","), title.join("<"))
    }

    /// The light form's report: the frame's samples by thread and place, with the ring before it beside them.
    #[allow(clippy::too_many_arguments)]
    fn calls(&mut self, head: &str, ring: &[Sample], pushed: usize, threads: &[Thread], recording: &[u32], from: u64, to: u64) {
        let began = Instant::now();
        let window_from = to.saturating_sub(WINDOW_US);
        let mut by: HashMap<(u16, String), [u32; 2]> = HashMap::new();
        let (mut rounds, mut last_t, mut first) = ([0u32; 2], u64::MAX, u64::MAX);
        let held = pushed.min(ring.len());
        // The rounds in which a recording thread was in the driver, and the others in it then.
        let mut recording_in: std::collections::HashSet<u64> = Default::default();
        let mut others_in: Vec<(u64, u16, String, usize)> = Vec::new();
        for i in pushed - held..pushed {
            let s = &ring[i % ring.len()];
            if s.t < window_from || s.t > to || s.n == 0 {
                continue;
            }
            first = first.min(s.t);
            let which = usize::from(s.t < from);
            if s.t != last_t {
                rounds[which] += 1;
                last_t = s.t;
            }
            let key = self.call_key(s);
            if in_driver(&key) {
                if recording.contains(&threads[usize::from(s.thread)].id) {
                    recording_in.insert(s.t);
                } else {
                    others_in.push((s.t, s.thread, key.clone(), which));
                }
            }
            by.entry((s.thread, key)).or_default()[which] += 1;
        }
        let mut beside: HashMap<(u16, String), [u32; 2]> = HashMap::new();
        for (t, thread, key, which) in others_in {
            if recording_in.contains(&t) {
                beside.entry((thread, key)).or_default()[which] += 1;
            }
        }
        let mut beside: Vec<((u16, String), [u32; 2])> = beside.into_iter().collect();
        beside.sort_by(|a, b| b.1[0].cmp(&a.1[0]).then(b.1[1].cmp(&a.1[1])));
        beside.truncate(40);
        let in_frame = recording_in.iter().filter(|&&t| t >= from).count();
        tracing::info!("  beside: rounds with a recording thread in the driver {}/{}", in_frame, recording_in.len() - in_frame);
        for ((index, key), count) in beside {
            let th = &threads[usize::from(index)];
            tracing::info!("  beside {} p{} \"{}\" {}/{} {key}", th.id, th.priority, name_of(th.handle), count[0], count[1]);
        }
        tracing::info!(
            "{head}; rounds {}/{} (in the frame / before it), the ring before it holds {:.0} ms",
            rounds[0],
            rounds[1],
            from.saturating_sub(first.min(from)) as f64 / 1e3
        );
        // Waits with nothing of ours or a driver in them are the title's idle threads: left out.
        let mut all: Vec<((u16, String), [u32; 2])> = by
            .into_iter()
            .filter(|((_, key), _)| {
                let mut f = key.split('|');
                let state = f.next().unwrap_or("");
                state == "run" || f.nth(3).is_some_and(|ours| !ours.is_empty())
            })
            .collect();
        all.sort_by(|a, b| b.1[0].cmp(&a.1[0]).then(b.1[1].cmp(&a.1[1])));
        all.truncate(CALL_LINES);
        for ((index, key), count) in all {
            let th = &threads[usize::from(index)];
            tracing::info!("  call {} p{} \"{}\" {}/{} {key}", th.id, th.priority, name_of(th.handle), count[0], count[1]);
        }
        tracing::info!("  hitch report made in {:.1} ms (no samples taken meanwhile)", began.elapsed().as_micros() as f64 / 1e3);
    }

    /// Logs what the ring holds of the frame `from..to` and of the time before it.
    fn report(&mut self, head: &str, ring: &[Sample], pushed: usize, threads: &[Thread], presents: &std::collections::VecDeque<u64>, from: u64, to: u64) {
        let began = Instant::now();
        let window_from = to.saturating_sub(WINDOW_US);
        let mut sums: HashMap<u16, Sums> = HashMap::new();
        let (mut first, mut rounds_in, mut last_t) = (u64::MAX, 0u32, u64::MAX);
        for s in &ring[..pushed.min(ring.len())] {
            if s.t < window_from || s.t > to || s.n == 0 {
                continue;
            }
            first = first.min(s.t);
            let which = usize::from(s.t < from);
            if which == 0 && s.t != last_t {
                rounds_in += 1;
                last_t = s.t;
            }
            let r = self.read(s);
            let text = self.stack_text(&r);
            let e = sums.entry(s.thread).or_default();
            if e.line.is_empty() {
                e.line = vec![[0; 5]; BUCKETS];
            }
            e.samples[which] += 1;
            e.doing[which][r.doing as usize] += 1;
            let bucket = (((s.t - window_from) / BUCKET_US) as usize).min(BUCKETS - 1);
            e.line[bucket][r.doing as usize] += 1;
            match r.doing {
                Doing::Sleep | Doing::Wait => e.waits.entry(format!("{} {text}", if r.doing == Doing::Sleep { "sleep" } else { "wait" })).or_default()[which] += 1,
                _ => {
                    e.stacks.entry(format!("{} {text}", r.doing.letter())).or_default()[which] += 1;
                    if let Some(&f) = r.title.first() {
                        let c = e.functions.entry(f).or_default();
                        if which == 0 {
                            c[0] += 1;
                            c[1] += u32::from(r.doing == Doing::Title);
                        } else {
                            c[2] += 1;
                        }
                    }
                    if which == 0 {
                        if r.doing == Doing::Other
                            && let Some(m) = r.module
                        {
                            *e.modules.entry(m).or_default() += 1;
                        }
                        if r.doing == Doing::Ours
                            && let Some(at) = r.ours
                        {
                            *e.ours.entry(at).or_default() += 1;
                        }
                    }
                }
            }
        }
        let before_ms = from.saturating_sub(first.min(from)) as f64 / 1e3;
        tracing::info!(
            "{head}; {rounds_in} sampler rounds in it; the ring before it holds {before_ms:.0} ms. Counts are a/b: samples in the frame / in the ring before it. Lines: one letter per {} ms over the last {} ms, G the title's code, O ours, X another module, s a sleep, . a wait, | a present",
            BUCKET_US / 1000,
            WINDOW_US / 1000
        );
        let mut marks = vec![' '; BUCKETS];
        for &p in presents {
            if p >= window_from && p <= to {
                marks[(((p - window_from) / BUCKET_US) as usize).min(BUCKETS - 1)] = '|';
            }
        }
        tracing::info!("  hitch presents                [{}]", marks.iter().collect::<String>());
        let running = |s: &Sums, which: usize| s.doing[which][0] + s.doing[which][1] + s.doing[which][2];
        let mut order: Vec<(&u16, &Sums)> = sums.iter().filter(|(_, s)| running(s, 0) >= 2).collect();
        order.sort_by_key(|(_, s)| std::cmp::Reverse(running(s, 0)));
        for (index, s) in order.into_iter().take(14) {
            let th = &threads[usize::from(*index)];
            let d = &s.doing;
            let modules: Vec<String> = top(&s.modules, 3, |v| *v).into_iter().map(|(m, n)| format!("{} {n}", self.modules[usize::from(m)])).collect();
            tracing::info!(
                "  hitch thread {} \"{}\" priority {}: ran {}/{} of {}/{} samples; the title's code {}/{}, ours {}/{}, another module {}/{} [{}], sleep {}/{}, wait {}/{}",
                th.id,
                name_of(th.handle),
                th.priority,
                running(s, 0),
                running(s, 1),
                s.samples[0],
                s.samples[1],
                d[0][0],
                d[1][0],
                d[0][1],
                d[1][1],
                d[0][2],
                d[1][2],
                modules.join(", "),
                d[0][3],
                d[1][3],
                d[0][4],
                d[1][4],
            );
            let line: String = s
                .line
                .iter()
                .map(|b| {
                    let most = (0..5).max_by_key(|&i| b[i]).unwrap_or(4);
                    if b[most] == 0 { ' ' } else { [Doing::Title, Doing::Ours, Doing::Other, Doing::Sleep, Doing::Wait][most].letter() }
                })
                .collect();
            tracing::info!("  hitch   line {:>16} [{line}]", th.id);
            let functions: Vec<String> = top(&s.functions, 6, |v| v[0])
                .into_iter()
                .filter(|(_, c)| c[0] > 0)
                .map(|(f, c)| format!("{:#x} {}/{} (innermost {})", TITLE_BASE + u64::from(f), c[0], c[2], c[1]))
                .collect();
            if !functions.is_empty() {
                tracing::info!("  hitch   functions: {}", functions.join(", "));
            }
            let list = |map: &HashMap<String, [u32; 2]>, n: usize| -> String {
                top(map, n, |v| v[0]).into_iter().filter(|(_, c)| c[0] > 0).map(|(k, c)| format!("{k} {}/{}", c[0], c[1])).collect::<Vec<_>>().join("; ")
            };
            let stacks = list(&s.stacks, 6);
            if !stacks.is_empty() {
                tracing::info!("  hitch   running: {stacks}");
            }
            let waits = list(&s.waits, 4);
            if !waits.is_empty() {
                tracing::info!("  hitch   standing: {waits}");
            }
            let ours: Vec<String> = top(&s.ours, 4, |v| *v).into_iter().map(|(at, n)| format!("{}+{at:#x} {n}", self.ours)).collect();
            if !ours.is_empty() {
                tracing::info!("  hitch   ours: {}", ours.join(", "));
            }
        }
        tracing::info!("  hitch report made in {:.1} ms (no samples taken meanwhile)", began.elapsed().as_micros() as f64 / 1e3);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ran: bool, frames: &[u64]) -> Sample {
        let mut s = Sample { t: 0, thread: 0, ran, n: frames.len() as u8, frames: [0; DEPTH] };
        s.frames[..frames.len()].copy_from_slice(frames);
        s
    }

    fn reader() -> Reader {
        Reader { places: HashMap::new(), modules: vec!["driver.dll".to_owned()], ours: "ours.exe".to_owned(), stubs: vec![(0x7000, true), (0x7100, false)] }
    }

    /// A sample is the title's when its innermost known frame is, ours when
    /// a frame of ours lies inside, a wait when it stands in a wait's system
    /// call or did not run; the title's functions are kept innermost first.
    #[test]
    fn a_sample_reads_by_its_innermost_owner() {
        let mut r = reader();
        // Return addresses are looked up one byte back.
        r.places.insert(0x10, Place::Title(0x49B0));
        r.places.insert(0x1F, Place::Title(0x5000));
        r.places.insert(0x2F, Place::Title(0x5000));
        r.places.insert(0x30, Place::Ours(0x30));
        r.places.insert(0x40, Place::Other(0));
        r.places.insert(0x7004, Place::Other(0));
        r.places.insert(0x7104, Place::Other(0));
        let title = r.read(&sample(true, &[0x10, 0x20, 0x30]));
        assert!(title.doing == Doing::Title && title.title == [0x49B0, 0x5000] && !title.through_ours);
        assert_eq!(r.stack_text(&title), "0x1400049b0<0x140005000");
        let ours = r.read(&sample(true, &[0x30, 0x20]));
        assert!(ours.doing == Doing::Ours && ours.through_ours && ours.ours == Some(0x30));
        assert_eq!(r.stack_text(&ours), "ours<0x140005000");
        let driver = r.read(&sample(true, &[0x40, 0x20]));
        assert!(driver.doing == Doing::Other);
        assert_eq!(r.stack_text(&driver), "driver.dll<0x140005000");
        assert!(r.read(&sample(true, &[0x7004, 0x20])).doing == Doing::Sleep);
        assert!(r.read(&sample(true, &[0x7104, 0x20])).doing == Doing::Wait);
        assert!(r.read(&sample(false, &[0x10])).doing == Doing::Wait);
    }

    #[test]
    fn a_stack_copy_points_at_itself() {
        // SAFETY: zeroed is a valid CONTEXT.
        let mut context: CONTEXT = unsafe { std::mem::zeroed() };
        context.Rsp = 0x1000;
        context.Rbp = 0x1008;
        let mut stack = [0x1010u64, 0x2000, 0];
        let (low, high) = rebase(&mut context, &mut stack, 0x1000, 24);
        assert_eq!((context.Rsp as usize, context.Rbp as usize, high - low), (low, low + 8, 24));
        assert_eq!(stack[..2], [low as u64 + 16, 0x2000]);
    }

    #[test]
    fn the_top_of_a_map_is_by_its_count() {
        let map: HashMap<u32, u32> = [(1, 5), (2, 9), (3, 1)].into();
        assert_eq!(top(&map, 2, |v| *v), [(2, 9), (1, 5)]);
    }
}
