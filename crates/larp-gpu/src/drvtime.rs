//! `LARP_DRIVER_TIMES=1` (off by default): the time of the two calls the
//! recording threads are found in the driver with over long frames,
//! `SetPipelineState` and `ExecuteIndirect`, split by whether it is the first
//! use of that host pipeline by that call in the run. A line for each long
//! frame (its slow calls), and the run's sums once a minute. The minute line
//! also splits the `SetPipelineState` calls by whether the pipeline is the
//! host list's first set of it (cpu-1221: what a host list costs the driver
//! per pipeline it uses).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

pub(crate) const BIND: usize = 0;
pub(crate) const INDIRECT: usize = 1;
const WHAT: [&str; 2] = ["SetPipelineState", "ExecuteIndirect"];
/// A call this long is counted as slow.
const SLOW_NS: u64 = 500_000;
/// A frame this long gets a line.
const LONG_US: u32 = 40_000;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_DRIVER_TIMES").is_ok_and(|v| v.trim() == "1"))
}

#[link(name = "kernel32")]
unsafe extern "system" {
    safe fn GetCurrentThread() -> windows_sys::Win32::Foundation::HANDLE;
    fn QueryThreadCycleTime(thread: windows_sys::Win32::Foundation::HANDLE, cycles: *mut u64) -> i32;
}

/// The calling thread's cycle count.
fn cycles() -> u64 {
    let mut c = 0u64;
    // SAFETY: the pseudo handle of this thread and a local.
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut c) };
    c
}

fn rdtsc() -> u64 {
    // SAFETY: a plain instruction.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// The start of a timed call; `None` with the switch off.
pub(crate) fn begin() -> Option<(Instant, u64)> {
    on().then(|| (Instant::now(), cycles()))
}

/// Cycles the calls ran, by call and first use: of the frame, of the long frames, of the ordinary ones.
static RAN: [[[AtomicU64; 2]; 2]; 3] = [const { [const { [const { AtomicU64::new(0) }; 2] }; 2] }; 3];
/// Long and ordinary frames' calls and ns, by call and first use, and their number.
static KINDS: [[[[AtomicU64; 2]; 2]; 2]; 2] = [const { [const { [const { [const { AtomicU64::new(0) }; 2] }; 2] }; 2] }; 2];
static FRAMES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Cycles a second, from the counter and the clock since the first ask.
fn cycles_a_second() -> f64 {
    static BASE: OnceLock<(Instant, u64)> = OnceLock::new();
    let &(at, c) = BASE.get_or_init(|| (Instant::now(), rdtsc()));
    let secs = at.elapsed().as_secs_f64();
    if secs < 1.0 { f64::NAN } else { (rdtsc() - c) as f64 / secs }
}

/// By call and first use (0 first, 1 later): calls, ns, slow calls, their ns.
static SUMS: [[[AtomicU64; 4]; 2]; 2] = [const { [const { [const { AtomicU64::new(0) }; 4] }; 2] }; 2];
/// The frame's: the same figures, taken at its present.
static FRAME: [[[AtomicU64; 4]; 2]; 2] = [const { [const { [const { AtomicU64::new(0) }; 4] }; 2] }; 2];
static SEEN: [Mutex<Option<HashSet<usize>>>; 2] = [Mutex::new(None), Mutex::new(None)];
static NAMES: Mutex<Option<HashMap<usize, String>>> = Mutex::new(None);
/// The frame's slow calls, in words.
static SLOW: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn first(what: usize, pso: usize) -> bool {
    thread_local!(static MINE: [RefCell<HashSet<usize>>; 2] = Default::default());
    MINE.with(|mine| {
        if !mine[what].borrow_mut().insert(pso) {
            return false;
        }
        SEEN[what].lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(pso)
    })
}

/// A pipeline's name, for the slow calls' lines.
pub(crate) fn named(pso: usize, name: impl FnOnce() -> String) {
    NAMES.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).entry(pso).or_insert_with(name);
}

/// `SetPipelineState` calls by first set of that pipeline in its host list (0) or again (1): calls,
/// ns, cycles on the processor.
static IN_LIST: [[AtomicU64; 3]; 2] = [const { [const { AtomicU64::new(0) }; 3] }; 2];

/// As [`end`] for a `SetPipelineState` on the host list numbered `list`: also counted by whether
/// the list sets that pipeline for the first time.
pub(crate) fn end_bind(began: Option<(Instant, u64)>, pso: usize, list: u64) {
    let Some((at, at_cycles)) = began else { return };
    thread_local!(static LISTED: RefCell<(u64, HashSet<usize>)> = RefCell::new((u64::MAX, HashSet::new())));
    let first = LISTED.with_borrow_mut(|(id, set)| {
        if *id != list {
            *id = list;
            set.clear();
        }
        set.insert(pso)
    });
    let row = &IN_LIST[usize::from(!first)];
    row[0].fetch_add(1, Relaxed);
    row[1].fetch_add(at.elapsed().as_nanos() as u64, Relaxed);
    row[2].fetch_add(cycles().saturating_sub(at_cycles), Relaxed);
    end(began, BIND, pso, String::new);
}

/// The call of `what` with host pipeline `pso` began at `began`.
pub(crate) fn end(began: Option<(Instant, u64)>, what: usize, pso: usize, detail: impl FnOnce() -> String) {
    let Some((began, at_cycles)) = began else { return };
    let ran = cycles().saturating_sub(at_cycles);
    let ns = began.elapsed().as_nanos() as u64;
    let is_first = first(what, pso);
    let which = usize::from(!is_first);
    RAN[0][what][which].fetch_add(ran, Relaxed);
    for table in [&SUMS, &FRAME] {
        let cell = &table[what][which];
        cell[0].fetch_add(1, Relaxed);
        cell[1].fetch_add(ns, Relaxed);
        if ns >= SLOW_NS {
            cell[2].fetch_add(1, Relaxed);
            cell[3].fetch_add(ns, Relaxed);
        }
    }
    if ns >= SLOW_NS {
        let name = NAMES.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|n| n.get(&pso).cloned()).unwrap_or_default();
        let mut slow = SLOW.lock().unwrap_or_else(|e| e.into_inner());
        if slow.len() < 64 {
            slow.push(format!(
                "{} {:.2} ms{} pso {pso:x} {name} {}",
                WHAT[what],
                ns as f64 / 1e6,
                if is_first { " FIRST" } else { "" },
                detail()
            ));
        }
    }
}

fn text(table: &[[[u64; 4]; 2]; 2]) -> String {
    let mut parts = Vec::new();
    for (what, both) in table.iter().enumerate() {
        for (which, c) in both.iter().enumerate() {
            parts.push(format!(
                "{} {}: {} calls {:.1} ms, {} slow {:.1} ms",
                WHAT[what],
                if which == 0 { "first use" } else { "later" },
                c[0],
                c[1] as f64 / 1e6,
                c[2],
                c[3] as f64 / 1e6
            ));
        }
    }
    parts.join("; ")
}

fn take(table: &[[[AtomicU64; 4]; 2]; 2]) -> [[[u64; 4]; 2]; 2] {
    std::array::from_fn(|w| std::array::from_fn(|f| std::array::from_fn(|i| table[w][f][i].swap(0, Relaxed))))
}

/// Host pipelines made since the last present: compute, graphics.
static MADE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The same of the frames before, newest last, with when they ended.
static MADE_BEFORE: Mutex<Vec<(Instant, [u64; 2])>> = Mutex::new(Vec::new());

/// A host pipeline was made (`graphics` or compute).
pub(crate) fn made(graphics: bool) {
    if on() {
        MADE[usize::from(graphics)].fetch_add(1, Relaxed);
    }
}

/// A frame of `us` ended at present `index`.
pub(crate) fn frame(us: u32, index: u64) {
    if !on() {
        return;
    }
    let figures = take(&FRAME);
    let now_made: [u64; 2] = std::array::from_fn(|i| MADE[i].swap(0, Relaxed));
    let before = {
        let mut list = MADE_BEFORE.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|(at, _)| at.elapsed().as_secs() < 10);
        let sum = list.iter().fold([0u64; 2], |a, (_, m)| [a[0] + m[0], a[1] + m[1]]);
        if now_made != [0, 0] {
            list.push((Instant::now(), now_made));
        }
        sum
    };
    let ran: [[u64; 2]; 2] = std::array::from_fn(|w| std::array::from_fn(|f| RAN[0][w][f].swap(0, Relaxed)));
    let hz = cycles_a_second();
    // Long frames of the world, and ordinary ones, apart.
    let world = figures[INDIRECT].iter().map(|c| c[0]).sum::<u64>() >= 500 && us < 1_000_000;
    let kind = if us >= LONG_US { Some(0) } else if us < 25_000 { Some(1) } else { None };
    if let (true, Some(k)) = (world, kind) {
        FRAMES[k].fetch_add(1, Relaxed);
        for w in 0..2 {
            for f in 0..2 {
                KINDS[k][w][f][0].fetch_add(figures[w][f][0], Relaxed);
                KINDS[k][w][f][1].fetch_add(figures[w][f][1], Relaxed);
                RAN[1 + k][w][f].fetch_add(ran[w][f], Relaxed);
            }
        }
    }
    let slow = std::mem::take(&mut *SLOW.lock().unwrap_or_else(|e| e.into_inner()));
    // (the frames of the world: loads and menus have few indirect executions)
    if us >= LONG_US && us < 1_000_000 && figures[INDIRECT].iter().map(|c| c[0]).sum::<u64>() >= 500 {
        let on_cpu = |w: usize| (ran[w][0] + ran[w][1]) as f64 / hz * 1e3;
        tracing::info!(
            "driver times, long frame {:.1} ms at present {}: {}; on the processor {:.1} and {:.1} ms",
            us as f64 / 1e3,
            index + 1,
            text(&figures),
            on_cpu(BIND),
            on_cpu(INDIRECT)
        );
        tracing::info!(
            "driver times, long frame at present {}: pipelines made in it {} compute, {} graphics; in the 10 s before {} and {}",
            index + 1,
            now_made[0],
            now_made[1],
            before[0],
            before[1]
        );
        for line in slow {
            tracing::info!("driver times, slow: {line}");
        }
    }
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.get_or_insert_with(Instant::now).elapsed().as_secs() >= 60 {
        *last = Some(Instant::now());
        let now: [[[u64; 4]; 2]; 2] = std::array::from_fn(|w| std::array::from_fn(|f| std::array::from_fn(|i| SUMS[w][f][i].load(Relaxed))));
        let (warmed, ns) = crate::pipeline::warm::done();
        for (k, kind) in ["long frames (40 ms or more)", "ordinary frames (under 25 ms)"].iter().enumerate() {
            let n = FRAMES[k].load(Relaxed).max(1) as f64;
            let parts: Vec<String> = (0..2)
                .map(|w| {
                    let sum = |i: usize| (KINDS[k][w][0][i].load(Relaxed) + KINDS[k][w][1][i].load(Relaxed)) as f64 / n;
                    let on_cpu = (RAN[1 + k][w][0].load(Relaxed) + RAN[1 + k][w][1].load(Relaxed)) as f64 / n;
                    format!("{} {:.0} calls, {:.2} ms, {:.2} ms on the processor", WHAT[w], sum(0), sum(1) / 1e6, on_cpu / hz * 1e3)
                })
                .collect();
            tracing::info!("driver times, per frame of {} {kind} since the start: {}", FRAMES[k].load(Relaxed), parts.join("; "));
        }
        tracing::info!("driver times, since the start: {}; warmed {warmed} pipelines in {:.1} ms", text(&now), ns as f64 / 1e6);
        let row = |k: usize| {
            let calls = IN_LIST[k][0].load(Relaxed);
            let per = |v: u64| v as f64 / calls.max(1) as f64;
            format!("{calls} calls, {:.2} us each, {:.2} us on the processor", per(IN_LIST[k][1].load(Relaxed)) / 1e3, per(IN_LIST[k][2].load(Relaxed)) / hz * 1e6)
        };
        tracing::info!("driver times, SetPipelineState since the start: first set of its pipeline in its host list {}; set again in the list {}", row(0), row(1));
    }
}
