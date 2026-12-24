//! `LARP_FRAME_LOAD=1` (off by default): what held the processor in each
//! frame, by kind of thread, from the threads' cycle counts (nothing is
//! suspended), with the page faults and the card's memory beside it. A line
//! for each frame in the world of 40 ms or more, and once a minute the means
//! of those frames against the ordinary ones (under 25 ms), and the
//! processor's real clocks (`crate::clocks`). Who else holds the processor is
//! `crate::frameothers`.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows_sys::Wdk::System::Threading::NtQueryInformationThread;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_HIGHEST, THREAD_QUERY_INFORMATION,
};

use crate::crash::module_and_offset;
use crate::stacks::{QueryThreadCycleTime, name_of, threads_of_process_with};

const LONG_US: u32 = 40_000;
const NORMAL_US: u32 = 25_000;
const WORLD_DRAWS: u64 = 1000;
/// Lines of long frames, at most.
const MAX_LINES: u32 = 200;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryIdleProcessorCycleTime(length: *mut u32, cycles: *mut u64) -> i32;
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtQuerySystemInformation(class: u32, out: *mut core::ffi::c_void, length: u32, returned: *mut u32) -> i32;
}

struct Thread {
    id: u32,
    handle: HANDLE,
    group: String,
    cycles: u64,
}

/// Idle cycles of every processor, and their number.
fn idle() -> (u64, usize) {
    let mut cycles = [0u64; 64];
    let mut bytes = std::mem::size_of_val(&cycles) as u32;
    // SAFETY: a buffer of `bytes` bytes of ours.
    if unsafe { QueryIdleProcessorCycleTime(&mut bytes, cycles.as_mut_ptr()) } == 0 {
        return (0, 0);
    }
    let n = bytes as usize / 8;
    (cycles[..n].iter().sum(), n)
}

/// The process's page faults, and the system's pages read from disk, since their starts.
fn faults() -> (u64, u64) {
    // SAFETY: zeroed is valid for the counters.
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    // SAFETY: our own process and a structure of that size.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size_of::<PROCESS_MEMORY_COUNTERS>() as u32) };
    // SystemPerformanceInformation: four 8-byte figures, then 4-byte ones;
    // the thirteenth of those is the pages read for faults.
    let mut info = [0u32; 256];
    let mut returned = 0u32;
    // SAFETY: a buffer of its size, ours.
    let status = unsafe { NtQuerySystemInformation(2, info.as_mut_ptr().cast(), size_of_val(&info) as u32, &mut returned) };
    (u64::from(counters.PageFaultCount), if status >= 0 { u64::from(info[8 + 12]) } else { 0 })
}

/// The kind of a thread: its name without its number, or where it began.
pub(crate) fn group_of(id: u32, handle: HANDLE, watched: &[u32]) -> String {
    if watched.contains(&id) {
        return "title records/submits".to_owned();
    }
    let name = name_of(handle);
    if !name.is_empty() {
        return name.trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ' || c == '-').to_owned();
    }
    let mut start = 0usize;
    // SAFETY: ThreadQuerySetWin32StartAddress writes one address.
    let status = unsafe { NtQueryInformationThread(handle, 9, (&raw mut start).cast(), size_of::<usize>() as u32, std::ptr::null_mut()) };
    // SAFETY: a live handle with query rights.
    let priority = unsafe { GetThreadPriority(handle) };
    let module = if status >= 0 { module_and_offset(start).map(|m| m.0) } else { None };
    match module {
        Some(m) if m.to_ascii_lowercase().starts_with("larp-image") => format!("title p{priority}"),
        Some(m) if m.to_ascii_lowercase().starts_with("larp") => "ours, unnamed".to_owned(),
        Some(m) if m.to_ascii_lowercase().starts_with("nv") => format!("nvidia driver thread p{priority}"),
        Some(m) => format!("{m} thread p{priority}"),
        None => format!("unknown thread p{priority}"),
    }
}

/// Sums over frames of one kind.
#[derive(Default)]
struct Sums {
    frames: u64,
    us: u64,
    /// Cycles by group.
    groups: BTreeMap<String, u64>,
    /// Cycles the machine's processors did not idle, and the process's.
    busy: u64,
    ours: u64,
    faults: u64,
    reads: u64,
    busiest_record: u64,
    card_mb: u64,
    shared_mb: u64,
    /// The upload ring's sleeps: calls, ns, frames with one.
    ring: [u64; 3],
}

impl Sums {
    fn text(&self, hz: f64, processors: usize) -> String {
        let n = self.frames.max(1) as f64;
        let ms = |c: u64| c as f64 / hz * 1e3 / n;
        let mut groups: Vec<(&String, &u64)> = self.groups.iter().filter(|&(_, &c)| ms(c) >= 0.05).collect();
        groups.sort_by_key(|g| std::cmp::Reverse(*g.1));
        let groups: Vec<String> = groups.into_iter().map(|(name, &c)| format!("{name} {:.2}", ms(c))).collect();
        format!(
            "{} frames of {:.1} ms: {:.2} of {processors} processors busy, {:.2} by this process; busiest recording thread {:.1} ms; faults {:.0}, pages from disk {:.1}; card {:.0} MB, shared {:.0} MB; upload ring sleeps in {} frames, {} calls, {:.2} ms a frame; CPU ms a frame by thread: {}",
            self.frames,
            self.us as f64 / 1e3 / n,
            self.busy as f64 / hz / (self.us.max(1) as f64 / 1e6),
            self.ours as f64 / hz / (self.us.max(1) as f64 / 1e6),
            ms(self.busiest_record),
            self.faults as f64 / n,
            self.reads as f64 / n,
            self.card_mb as f64 / n,
            self.shared_mb as f64 / n,
            self.ring[2],
            self.ring[0],
            self.ring[1] as f64 / 1e6 / n,
            groups.join(", ")
        )
    }

    fn add(&mut self, f: &Sums) {
        self.frames += f.frames;
        self.us += f.us;
        for (name, &c) in &f.groups {
            *self.groups.entry(name.clone()).or_default() += c;
        }
        self.busy += f.busy;
        self.ours += f.ours;
        self.faults += f.faults;
        self.reads += f.reads;
        self.busiest_record += f.busiest_record;
        self.card_mb += f.card_mb;
        self.shared_mb += f.shared_mb;
        for (a, b) in self.ring.iter_mut().zip(f.ring) {
            *a += b;
        }
    }
}

/// Whether `LARP_FRAME_LOAD=1` is set.
pub fn frame_load_on() -> bool {
    std::env::var("LARP_FRAME_LOAD").is_ok_and(|v| v.trim() == "1")
}

/// A bench window's sums (every usable frame of the world while it is open), and the time stamp
/// counter's rate the loop last measured (an f64's bits).
static WINDOW: Mutex<Option<Sums>> = Mutex::new(None);
static HZ_BITS: AtomicU64 = AtomicU64::new(0);

/// Opens a window (a bench stop's hold): from here every usable frame of the world is added up,
/// whatever its length, until [`frame_load_window_end`].
pub fn frame_load_window_begin() {
    if frame_load_on() {
        *WINDOW.lock().unwrap_or_else(|e| e.into_inner()) = Some(Sums::default());
    }
}

/// Closes the window: `; title CPU <ms> a frame (<kinds>), ours <ms> (<kinds>), driver <ms>, busiest
/// recording thread <ms> (<n> frames)`, the means over its frames; empty if none was open or it saw
/// no frame.
pub fn frame_load_window_end() -> String {
    let Some(w) = WINDOW.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return String::new();
    };
    let hz = f64::from_bits(HZ_BITS.load(Relaxed));
    if w.frames == 0 || hz <= 0.0 {
        return String::new();
    }
    window_text(&w, hz)
}

/// [`frame_load_window_end`]'s words for the sums `w` (cycles at `hz`).
fn window_text(w: &Sums, hz: f64) -> String {
    let n = w.frames.max(1) as f64;
    let ms = |c: u64| c as f64 / hz * 1e3 / n;
    let kind = |g: &str| {
        if g.starts_with("title") {
            0
        } else if g.starts_with("D3D Background") || g.starts_with("nvidia") {
            2
        } else {
            1
        }
    };
    let mut parts: [(u64, Vec<(&String, u64)>); 3] = Default::default();
    for (g, &c) in &w.groups {
        let k = kind(g);
        parts[k].0 += c;
        parts[k].1.push((g, c));
    }
    let list = |v: &Vec<(&String, u64)>| {
        let mut v = v.clone();
        v.sort_by_key(|e| std::cmp::Reverse(e.1));
        v.iter().take(4).filter(|e| ms(e.1) >= 0.05).map(|(g, c)| format!("{g} {:.1}", ms(*c))).collect::<Vec<_>>().join(", ")
    };
    format!(
        "; title CPU {:.1} ms a frame ({}), ours {:.1} ({}), driver {:.1}, busiest recording thread {:.1} ms ({} frames)",
        ms(parts[0].0),
        list(&parts[0].1),
        ms(parts[1].0),
        list(&parts[1].1),
        ms(parts[2].0),
        ms(w.busiest_record),
        w.frames
    )
}

/// Starts the accounting if the switch is set. `feed` as
/// [`crate::hitch_sample_start`]'s; `watched` the recording and submitting
/// threads; `memory` the card's budget and use and the shared memory's, bytes.
pub fn frame_load_start(feed: fn() -> (u64, u64, u32), watched: fn() -> Vec<u32>, memory: fn() -> Option<[u64; 4]>) {
    if !frame_load_on() {
        return;
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        crate::clocks::start();
        crate::frameothers::start();
        let _ = std::thread::Builder::new().name("larp-frame-load".into()).spawn(move || run(feed, watched, memory));
    });
}

fn run(feed: fn() -> (u64, u64, u32), watched: fn() -> Vec<u32>, memory: fn() -> Option<[u64; 4]>) {
    // SAFETY: the calling thread's pseudo handle.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    // SAFETY: a plain instruction.
    let rdtsc = || unsafe { core::arch::x86_64::_rdtsc() };
    let (t0, c0) = (Instant::now(), rdtsc());
    let mut threads: HashMap<u32, Thread> = HashMap::new();
    let mut refreshed: Option<Instant> = None;
    let (mut last_presents, mut last_draws) = (0u64, 0u64);
    let (mut last_idle, mut last_faults, mut last_cycles) = (0u64, (0u64, 0u64), rdtsc());
    let (mut long, mut normal) = (Sums::default(), Sums::default());
    let mut last_ring = (0u64, 0u64);
    let (mut lines, mut minute) = (0u32, Instant::now());
    tracing::info!("LARP_FRAME_LOAD: on");
    loop {
        std::thread::sleep(Duration::from_micros(500));
        let (presents, draws, us) = feed();
        if presents == last_presents {
            continue;
        }
        if refreshed.is_none_or(|at| at.elapsed() > Duration::from_secs(1)) {
            let ids = watched();
            let mut seen = std::collections::HashSet::new();
            for (id, handle) in threads_of_process_with(THREAD_QUERY_INFORMATION) {
                seen.insert(id);
                if let Some(t) = threads.get_mut(&id) {
                    if ids.contains(&id) && t.group != "title records/submits" {
                        t.group = "title records/submits".to_owned();
                    }
                    // SAFETY: a handle just opened and not kept.
                    unsafe { CloseHandle(handle) };
                    continue;
                }
                let mut cycles = 0u64;
                // SAFETY: a live handle with query rights.
                unsafe { QueryThreadCycleTime(handle, &mut cycles) };
                threads.insert(id, Thread { id, handle, group: group_of(id, handle, &ids), cycles });
            }
            threads.retain(|id, t| {
                let keep = seen.contains(id);
                if !keep {
                    // SAFETY: our handle, dropped with its entry.
                    unsafe { CloseHandle(t.handle) };
                }
                keep
            });
            refreshed = Some(Instant::now());
        }
        let now = rdtsc();
        let (idle_now, processors) = idle();
        let faults_now = faults();
        let mut frame = Sums { frames: 1, us: u64::from(us), ..Sums::default() };
        for t in threads.values_mut() {
            let mut cycles = 0u64;
            // SAFETY: a live handle with query rights.
            if unsafe { QueryThreadCycleTime(t.handle, &mut cycles) } == 0 {
                continue;
            }
            let ran = cycles.saturating_sub(t.cycles);
            t.cycles = cycles;
            if ran == 0 {
                continue;
            }
            let _ = t.id;
            frame.ours += ran;
            if t.group == "title records/submits" {
                frame.busiest_record = frame.busiest_record.max(ran);
            }
            match frame.groups.get_mut(&t.group) {
                Some(c) => *c += ran,
                None => {
                    frame.groups.insert(t.group.clone(), ran);
                }
            }
        }
        frame.busy = (now.saturating_sub(last_cycles) * processors as u64).saturating_sub(idle_now.saturating_sub(last_idle));
        frame.faults = faults_now.0.saturating_sub(last_faults.0);
        frame.reads = faults_now.1.saturating_sub(last_faults.1);
        let ring_now = crate::hitchsample::ring_slept_since_start();
        let calls = ring_now.0.saturating_sub(last_ring.0);
        frame.ring = [calls, ring_now.1.saturating_sub(last_ring.1), u64::from(calls > 0)];
        last_ring = ring_now;
        let in_world = draws.saturating_sub(last_draws) >= WORLD_DRAWS;
        let usable = last_presents != 0 && presents == last_presents + 1 && in_world && us < 1_000_000;
        (last_presents, last_draws, last_idle, last_faults, last_cycles) = (presents, draws, idle_now, faults_now, now);
        if !usable {
            continue;
        }
        let hz = now.saturating_sub(c0) as f64 / t0.elapsed().as_secs_f64();
        HZ_BITS.store(hz.to_bits(), Relaxed);
        if let Some(w) = WINDOW.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            w.add(&frame);
        }
        if us >= LONG_US || us < NORMAL_US {
            if let Some([budget, used, _, shared]) = memory() {
                (frame.card_mb, frame.shared_mb) = (used >> 20, shared >> 20);
                if us >= LONG_US && lines < MAX_LINES {
                    lines += 1;
                    tracing::info!("frame load, long frame at present {presents}: card budget {} MB; {}", budget >> 20, frame.text(hz, processors));
                }
            }
            if us >= LONG_US { long.add(&frame) } else { normal.add(&frame) }
        }
        if minute.elapsed() >= Duration::from_secs(60) {
            minute = Instant::now();
            tracing::info!("frame load, long frames since the start: {}", long.text(hz, processors));
            tracing::info!("frame load, ordinary frames since the start: {}", normal.text(hz, processors));
        }
    }
}
