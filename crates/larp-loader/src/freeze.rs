//! `LARP_FREEZE_NAME=1` (off by default): what every thread was doing in a
//! frame that runs 100 ms or more.
//!
//! The long frame line classes such a frame "title-cpu" and says no more.
//! On a weak PC (12-22, six processors) they come in two kinds: all
//! processors busy in the title's job threads for the whole of it, and one
//! thread of D3D busy while the title waits. So a thread of ours looks at
//! the frame count every 10 ms, and at each of [`AT_MS`] into a frame takes:
//!
//! 1. one system query, which touches no thread: each thread's state
//!    (running, ready but on no processor and for how long, waiting and on
//!    what), its priority, its processor time and switches;
//! 2. then the stacks: of running threads, of the title's main, render and
//!    update threads, of ready ones, and last of waiting ones. The read of
//!    a thread that gets no processor would wait with it (`crate::cpuwall`:
//!    one took 985 ms), so its priority is lifted for the read
//!    (`frames_and_registers`); its state is known before, and how long a
//!    slow read took is said.
//!
//! With each look, and when the frame is over, it says which processes read
//! pages from disk since a baseline of at most about a second before
//! ([`Disk`]), and for a thread of ours in a page-in the files its registers
//! point into.
//!
//! The watch runs at time-critical priority (threads that spin at the
//! title's highest would keep it off the processors as well), and logs when
//! the frame is over: a thread that got no processor may hold the log.
//! But for the baseline (one system query a second, 1 to 4 ms of this
//! thread's time) nothing is asked, and nothing suspended, before a frame
//! has run 100 ms; off, no thread is made.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, SetThreadPriority, THREAD_GET_CONTEXT, THREAD_PRIORITY_TIME_CRITICAL, THREAD_QUERY_INFORMATION,
    THREAD_SET_INFORMATION, THREAD_SUSPEND_RESUME,
};

use crate::crash::module_and_offset;
use crate::stacks::{frames_and_registers, name_of, start_of, threads_of_process_with};

/// The times into a frame, ms.
const AT_MS: [u64; 7] = [100, 130, 160, 200, 250, 350, 500];
/// A frame that runs this long is logged though it is not over.
const LOG_AT_MS: u64 = 3000;
/// Frames named a run, at most.
const MAX_FRAMES_NAMED: u32 = 40;
/// Draws of a frame in the world.
const WORLD_DRAWS: u64 = 1000;
/// Frames in the world after a load that count as its first ones.
const FIRST_FRAMES: u32 = 60;
/// The address the title's image is made for.
const TITLE_BASE: usize = 0x1_4000_0000;
/// No more waiting or ready threads are read after this long at one look.
const READ_MS: u128 = 90;

/// What the watch asks of the layer.
#[derive(Clone, Copy)]
pub struct Asks {
    /// The title's frames begun, and draws run.
    pub frame: fn() -> u64,
    pub draws: fn() -> u64,
    /// The time since its last frame reset began.
    pub reset_ms: fn() -> Option<u64>,
    /// Its render and its update thread (0: not known).
    pub roles: fn() -> [u32; 2],
}

/// Starts the watch if the switch is on.
pub fn freeze_name_start(asks: Asks) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if !std::env::var("LARP_FREEZE_NAME").is_ok_and(|v| v.trim() == "1") {
        return;
    }
    ONCE.call_once(|| {
        tracing::info!("frames of 100 ms or more named by every thread's state and stack, from 100 ms on (LARP_FREEZE_NAME=1)");
        let _ = std::thread::Builder::new().name("larp-freeze".into()).spawn(move || watch(asks));
    });
}

fn watch(asks: Asks) {
    // SAFETY: the calling thread's pseudo handle.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
    let (mut at, mut drawn, mut since) = ((asks.frame)(), (asks.draws)(), Instant::now());
    let (mut said, mut named, mut world) = (0, 0, 0u32);
    let mut kept: Vec<String> = Vec::new();
    let mut before: Vec<Seen> = Vec::new();
    let mut answer = Answer::default();
    answer.ask();
    let (mut base, mut based) = (Disk::of(&answer), Instant::now());
    while named < MAX_FRAMES_NAMED || !kept.is_empty() {
        std::thread::sleep(Duration::from_millis(10));
        let now = (asks.frame)();
        let ms = since.elapsed().as_millis() as u64;
        if !kept.is_empty() && (now != at || ms >= LOG_AT_MS) {
            if answer.ask() {
                kept.push(format!("at its end or {ms} ms: {}", Disk::of(&answer).since(&base, based.elapsed().as_millis() as u64)));
            }
            let end = if now == at { "it runs on" } else { "it ended by" };
            tracing::info!("freeze: frame {at}, {end} {ms} ms; {} lines follow", kept.len());
            for line in kept.drain(..) {
                tracing::info!("freeze: frame {at} {line}");
            }
        }
        if now != at {
            let d = (asks.draws)();
            // (Several frames may have begun between two looks.)
            let each = d.saturating_sub(drawn) / (now.saturating_sub(at)).max(1);
            world = if each >= WORLD_DRAWS { world.saturating_add(1) } else { 0 };
            (at, drawn, since, said) = (now, d, Instant::now(), 0);
            before.clear();
            // (At a frame's start, so most of what is counted is the frame's own.)
            if based.elapsed() >= Duration::from_secs(1) && answer.ask() {
                (base, based) = (Disk::of(&answer), Instant::now());
            }
            continue;
        }
        if said < AT_MS.len() && ms >= AT_MS[said] && named < MAX_FRAMES_NAMED + 1 {
            // (A look that came late is the latest time it passed.)
            let first = said == 0;
            said = AT_MS.iter().filter(|&&t| ms >= t).count();
            if first {
                named += 1;
                kept.push(format!("at {ms} ms: {}", state(world, (asks.reset_ms)())));
            }
            look(ms, (asks.roles)(), &mut before, &mut answer, &mut kept);
            kept.push(format!("at {ms} ms: {}", Disk::of(&answer).since(&base, based.elapsed().as_millis() as u64)));
        }
    }
}

/// What the title was at when the frame began.
fn state(world_frames: u32, reset_ms: Option<u64>) -> String {
    match reset_ms {
        Some(ms) if ms < 5000 => format!("a frame reset began {ms} ms ago"),
        _ if world_frames == 0 => "loading or a menu (under 1000 draws in the last frame)".to_owned(),
        _ if world_frames < FIRST_FRAMES => format!("the world's first frames ({world_frames} since a load or menu)"),
        _ => "play".to_owned(),
    }
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    /// `(class, buffer, its length, the length written or needed)`: an NTSTATUS.
    fn NtQuerySystemInformation(class: u32, info: *mut std::ffi::c_void, length: u32, returned: *mut u32) -> i32;
}

/// A thread as the system's list has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    id: u32,
    /// Kernel and user time, 100 ns.
    time: u64,
    /// The clock tick (15.6 ms) of its last change of state.
    tick: u32,
    priority: i32,
    base: i32,
    switches: u32,
    state: u32,
    reason: u32,
}

const RUNNING: u32 = 2;

impl Seen {
    /// Waits for a page to be read in.
    fn pages_in(&self) -> bool {
        self.state == 5 && matches!(self.reason, 2 | 9)
    }

    fn is_ready(&self) -> bool {
        // Ready, standby (chosen for a processor), deferred ready.
        matches!(self.state, 1 | 3 | 7)
    }

    /// Its state in words; `now`: the clock tick of the query.
    fn stands(&self, now: u32) -> String {
        let since = u64::from(now.wrapping_sub(self.tick)) * 125 / 8;
        match self.state {
            RUNNING => "running".to_owned(),
            _ if self.is_ready() => format!("READY, no processor, for about {since} ms"),
            5 => format!("waiting ({}) for about {since} ms", reason(self.reason)),
            s => format!("state {s}"),
        }
    }
}

/// `KWAIT_REASON`'s names of those a thread of this process can have.
fn reason(r: u32) -> String {
    match r {
        0 | 7 => "Executive",
        1 | 8 => "FreePage",
        2 | 9 => "PageIn",
        4 | 11 => "DelayExecution",
        5 | 12 => "Suspended",
        6 | 13 => "UserRequest",
        15 => "WrQueue",
        18 => "WrVirtualMemory",
        19 => "WrPageOut",
        22 => "WrKeyedEvent",
        27 => "WrResource",
        28 => "WrPushLock",
        29 => "WrMutex",
        30 => "WrQuantumEnd",
        31 => "WrDispatchInt",
        32 => "WrPreempted",
        33 => "WrYieldExecution",
        34 => "WrFastMutex",
        35 => "WrGuardedMutex",
        37 => "WrAlertByThreadId",
        n => return format!("reason {n}"),
    }
    .to_owned()
}

/// Process `pid`'s threads in a `SystemProcessInformation` answer (x64
/// layout: a process entry of 0x100 bytes with its id at 0x50, then its
/// threads, 0x50 bytes each).
fn threads_in(bytes: &[u8], pid: u64) -> Vec<Seen> {
    let w = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let q = |at: usize| Some(u64::from(w(at)?) | u64::from(w(at + 4)?) << 32);
    let mut at = 0usize;
    loop {
        let (Some(next), Some(count), Some(id)) = (w(at), w(at + 4), q(at + 0x50)) else { return Vec::new() };
        if id == pid {
            let one = |t: usize| {
                Some(Seen {
                    time: q(t)? + q(t + 8)?,
                    tick: w(t + 0x18)?,
                    id: q(t + 0x30)? as u32,
                    priority: w(t + 0x38)? as i32,
                    base: w(t + 0x3C)? as i32,
                    switches: w(t + 0x40)?,
                    state: w(t + 0x44)?,
                    reason: w(t + 0x48)?,
                })
            };
            return (0..count as usize).map_while(|i| one(at + 0x100 + i * 0x50)).collect();
        }
        if next == 0 {
            return Vec::new();
        }
        at += next as usize;
    }
}

/// A `SystemProcessInformation` answer.
#[derive(Default)]
struct Answer {
    words: Vec<u64>,
    /// Bytes of it filled.
    filled: usize,
    /// The clock tick it was asked at.
    tick: u32,
}

impl Answer {
    /// Asks anew; false (and empty) if the system gives none.
    fn ask(&mut self) -> bool {
        const MISMATCH: i32 = 0xC000_0004_u32 as i32;
        self.filled = 0;
        if self.words.is_empty() {
            self.words.resize((2 << 20) / 8, 0);
        }
        for _ in 0..4 {
            let length = (self.words.len() * 8) as u32;
            let mut returned = 0u32;
            // SAFETY: the buffer is ours and `length` bytes long.
            let status = unsafe { NtQuerySystemInformation(5, self.words.as_mut_ptr().cast(), length, &mut returned) };
            if status == MISMATCH {
                self.words.resize((returned.max(length) as usize + (512 << 10)) / 8, 0);
                continue;
            }
            if status < 0 {
                return false;
            }
            self.filled = returned.min(length) as usize;
            // SAFETY: the system's shared page, mapped in every process: its
            // tick count's low word.
            self.tick = unsafe { (0x7FFE_0320 as *const u32).read_volatile() };
            return true;
        }
        false
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the buffer's own bytes, `filled` of them written.
        unsafe { std::slice::from_raw_parts(self.words.as_ptr().cast::<u8>(), self.filled) }
    }
}

/// What each process has read from disk, by process id: its name, its hard
/// faults (0x10 in its entry) and the bytes its read calls gave (0xE8).
///
/// Checked 12-22 with a file dropped from the system's cache: 64 pages
/// touched through a mapping are 64 hard faults of that process and 1024
/// pages of the system's count (16 each); the same pages again are none. A
/// `ReadFile` is no hard fault of its process though it reads from the disk:
/// it shows only in the read bytes, which count cached reads as well.
#[derive(Default)]
struct Disk {
    of: BTreeMap<u64, (String, u32, u64)>,
    /// The system's pages read from disk and the reads that took.
    pages: u32,
    reads: u32,
}

impl Disk {
    fn of(answer: &Answer) -> Disk {
        let bytes = answer.bytes();
        let w = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        let q = |at: usize| Some(u64::from(w(at)?) | u64::from(w(at + 4)?) << 32);
        let mut out = Disk::default();
        let mut at = 0usize;
        while let (Some(next), Some(hard), Some(id), Some(read)) = (w(at), w(at + 0x10), q(at + 0x50), q(at + 0xE8)) {
            // The name: a UNICODE_STRING whose text lies in the answer.
            let name = w(at + 0x38).zip(q(at + 0x40)).and_then(|(length, text)| {
                let from = (text as usize).checked_sub(bytes.as_ptr() as usize)?;
                let text = bytes.get(from..from + (length & 0xFFFF) as usize)?;
                Some(String::from_utf16_lossy(&text.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()))
            });
            out.of.insert(id, (name.unwrap_or_default(), hard, read));
            if next == 0 {
                break;
            }
            at += next as usize;
        }
        // SystemPerformanceInformation: pages read for faults and file reads, and the reads.
        let mut info = [0u32; 256];
        let mut returned = 0u32;
        // SAFETY: a buffer of its size, ours.
        if unsafe { NtQuerySystemInformation(2, info.as_mut_ptr().cast(), size_of_val(&info) as u32, &mut returned) } >= 0 {
            (out.pages, out.reads) = (info[20], info[21]);
        }
        out
    }

    /// Whose counts moved since `base`, taken `age` ms ago.
    fn since(&self, base: &Disk, age: u64) -> String {
        // SAFETY: a query without arguments.
        let me = u64::from(unsafe { GetCurrentProcessId() });
        let mut moved: Vec<(u32, u64, String)> = Vec::new();
        for (id, (name, hard, read)) in &self.of {
            let (h, r) = base.of.get(id).filter(|b| b.0 == *name).map_or((0, 0), |b| (b.1, b.2));
            let (h, r) = (hard.wrapping_sub(h), read.saturating_sub(r));
            if h != 0 || r != 0 {
                let who = if *id == me { "THIS PROCESS".to_owned() } else if name.is_empty() { format!("process {id}") } else { name.clone() };
                moved.push((h, r, who));
            }
        }
        let say = |v: &[(u32, u64, String)], what: &dyn Fn(&(u32, u64, String)) -> String| match v.is_empty() {
            true => "none".to_owned(),
            false => v.iter().take(8).map(what).collect::<Vec<_>>().join(", "),
        };
        moved.sort_by_key(|m| std::cmp::Reverse(m.0));
        let faulted = moved.iter().take_while(|m| m.0 != 0).count();
        let hard = say(&moved[..faulted], &|m| format!("{} {}", m.2, m.0));
        moved.sort_by_key(|m| std::cmp::Reverse(m.1));
        let read = moved.iter().take_while(|m| m.1 != 0).count();
        let read = say(&moved[..read], &|m| format!("{} {:.1} KB", m.2, m.1 as f64 / 1024.0));
        format!(
            "in the last {age} ms the PC read {} pages from disk in {} reads; hard faults by process: {hard}; bytes by read calls, cached ones too: {read}",
            self.pages.wrapping_sub(base.pages),
            self.reads.wrapping_sub(base.reads)
        )
    }
}

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn K32GetMappedFileNameW(process: HANDLE, address: *const std::ffi::c_void, name: *mut u16, size: u32) -> u32;
}

/// The file mapped at `address` (an image or a data file), without its folders.
fn file_at(address: u64) -> Option<String> {
    let mut name = [0u16; 1024];
    // SAFETY: a query of our own address space, which takes any address.
    let n = unsafe { K32GetMappedFileNameW(GetCurrentProcess(), address as *const _, name.as_mut_ptr(), name.len() as u32) };
    let path = String::from_utf16_lossy(&name[..(n as usize).min(name.len())]);
    path.rsplit('\\').next().filter(|f| !f.is_empty()).map(str::to_owned)
}

/// The files `registers` point into: the page a thread waits for is most
/// often at one of them (or a small step from it).
fn files_at(registers: &[u64; 15]) -> String {
    const NAMES: [&str; 15] = ["rax", "rcx", "rdx", "rbx", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15"];
    let found: Vec<String> = NAMES.iter().zip(registers).filter_map(|(n, &a)| Some(format!("{n} {a:#x} in {}", file_at(a)?))).collect();
    if found.is_empty() { "no register in a mapped file".to_owned() } else { found.join(", ") }
}

fn address(pc: usize) -> String {
    match module_and_offset(pc) {
        Some((m, rva)) if m.starts_with("larp-image") => format!("{:#x}", TITLE_BASE + rva),
        Some((m, rva)) => format!("{m}+{rva:#x}"),
        None => format!("{pc:#x}?"),
    }
}

/// A waiting thread's stack outside the system's call stubs. Threads are
/// put together by the whole of it: a job thread in the middle of a job
/// waits in the same function as the idle ones do (run fd-2).
fn place(frames: &[u64]) -> String {
    let all: Vec<String> = frames.iter().map(|&pc| address(pc as usize)).collect();
    let system = |a: &&String| ["ntdll", "win32u", "KERNEL", "kernel"].iter().any(|m| a.starts_with(m));
    let own: Vec<&str> = all.iter().skip_while(system).take(14).map(String::as_str).collect();
    match (own.is_empty(), all.first()) {
        (false, _) => own.join(" < "),
        (true, Some(first)) => first.clone(),
        (true, None) => "no stack".to_owned(),
    }
}

/// The order stacks are read in: running, those in a page-in (it may soon be
/// over), the threads with a role, ready, waiting; the higher priority first.
fn order(s: &Seen, role: bool) -> (u8, i32) {
    let class = match () {
        () if s.state == RUNNING => 0,
        () if s.pages_in() => 1,
        () if role && !s.is_ready() => 2,
        () if s.is_ready() => 3,
        () => 4,
    };
    (class, -s.priority)
}

/// One look, its lines into `out`.
fn look(ms: u64, roles: [u32; 2], before: &mut Vec<Seen>, answer: &mut Answer, out: &mut Vec<String>) {
    answer.ask();
    let tick = answer.tick;
    // SAFETY: a query without arguments.
    let mut seen = threads_in(answer.bytes(), u64::from(unsafe { GetCurrentProcessId() }));
    // SAFETY: a query without arguments.
    let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    seen.retain(|s| s.id != me);
    let count = |f: &dyn Fn(&Seen) -> bool| seen.iter().filter(|s| f(s)).count();
    out.push(format!(
        "at {ms} ms: {} threads run, {} ready with no processor, {} wait",
        count(&|s| s.state == RUNNING),
        count(&|s| s.is_ready()),
        count(&|s| s.state == 5)
    ));
    let handles: BTreeMap<u32, HANDLE> =
        threads_of_process_with(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION | THREAD_SET_INFORMATION).into_iter().collect();
    let label = |id: u32| -> (String, bool) {
        let role = if id == roles[0] {
            " [render]"
        } else if id == roles[1] {
            " [update]"
        } else {
            ""
        };
        let Some(&h) = handles.get(&id) else { return (format!("{id}{role}"), !role.is_empty()) };
        let mut name = name_of(h);
        let main = name == "title-main";
        if name.is_empty() {
            name = format!("start {}", address(start_of(h)));
        }
        (format!("{id} \"{name}\"{role}"), main || !role.is_empty())
    };
    let labels: BTreeMap<u32, (String, bool)> = seen.iter().map(|s| (s.id, label(s.id))).collect();
    let of = |id: u32| labels.get(&id).cloned().unwrap_or_default();
    seen.sort_by_key(|s| order(s, of(s.id).1));
    let mut started = Instant::now();
    // By reason and stack: how many, the shortest and the longest wait in clock
    // ticks, the switches since the last look, and one's name.
    let mut waits = BTreeMap::<String, (u32, u32, u32, u32, String)>::new();
    let mut unread = 0;
    for s in &seen {
        let (name, role) = of(s.id);
        let ran = before.iter().find(|b| b.id == s.id).map_or(String::new(), |b| {
            format!(", since the last look {} ms on a processor in {} switches", s.time.saturating_sub(b.time) / 10_000, s.switches.wrapping_sub(b.switches))
        });
        let told = role || s.state != 5 || s.pages_in();
        let head = format!("{name} priority {} (base {}) {}{ran}", s.priority, s.base, s.stands(tick));
        let late = started.elapsed().as_millis() > READ_MS;
        let Some(&h) = handles.get(&s.id).filter(|_| !late || s.state == RUNNING || s.pages_in()) else {
            unread += u32::from(!told);
            if told {
                out.push(format!("at {ms} ms: {head}; stack not read"));
            }
            continue;
        };
        let reading = Instant::now();
        let mut registers = [0; 15];
        let (frames, _) = frames_and_registers(h, &mut registers, s.is_ready());
        let took = reading.elapsed().as_millis();
        let slow = if took >= 5 { format!(" (the read took {took} ms)") } else { String::new() };
        if told || took >= 5 {
            let stack: Vec<String> = frames.iter().take(14).map(|&pc| address(pc as usize)).collect();
            let files = if s.pages_in() { format!("; {}", files_at(&registers)) } else { String::new() };
            out.push(format!("at {ms} ms: {head}{slow}: {}{files}", stack.join(" < ")));
        }
        if s.pages_in() {
            // Its read waits for the page: that time is not the others'.
            started = Instant::now();
        }
        if !(told || took >= 5) {
            let since = tick.wrapping_sub(s.tick);
            let moved = before.iter().find(|b| b.id == s.id).map_or(0, |b| s.switches.wrapping_sub(b.switches));
            let w = waits.entry(format!("{} at {}", reason(s.reason), place(&frames))).or_insert((0, since, since, 0, name));
            *w = (w.0 + 1, w.1.min(since), w.2.max(since), w.3 + moved, std::mem::take(&mut w.4));
        }
    }
    let mut waits: Vec<_> = waits.into_iter().collect();
    out.push(format!("at {ms} ms: the other waiting threads, {} kinds of stack; {unread} not read", waits.len()));
    // The shortest waits first: what began to wait with the frame, or in it.
    waits.sort_by_key(|(_, w)| w.1);
    for (stack, (n, least, most, moved, name)) in waits.into_iter().take(80) {
        let t = |ticks: u32| u64::from(ticks) * 125 / 8;
        out.push(format!("at {ms} ms: {n}x (one: {name}) for {} to {} ms, {moved} switches since the last look, {stack}", t(least), t(most)));
    }
    for h in handles.into_values() {
        // SAFETY: opened by `threads_of_process_with`, used no more.
        unsafe { CloseHandle(h) };
    }
    *before = seen;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freeze_state_is_the_nearest_reason() {
        assert_eq!(state(0, None), "loading or a menu (under 1000 draws in the last frame)");
        assert_eq!(state(3, None), "the world's first frames (3 since a load or menu)");
        assert_eq!(state(60, Some(5000)), "play");
        assert_eq!(state(900, Some(40)), "a frame reset began 40 ms ago");
    }

    #[test]
    fn freeze_reads_running_threads_first_and_waiting_ones_last() {
        let s = |state, priority| Seen { id: 1, time: 0, tick: 0, priority, base: priority, switches: 0, state, reason: 6 };
        let mut v = [(s(1, 15), false), (s(5, 8), false), (s(5, 8), true), (s(5, 10), false), (s(2, 8), false)];
        v.sort_by_key(|(s, role)| order(s, *role));
        assert_eq!(v.map(|(s, role)| (s.state, s.priority, role)), [(2, 8, false), (5, 8, true), (1, 15, false), (5, 10, false), (5, 8, false)]);
        assert_eq!(s(1, 8).stands(16), "READY, no processor, for about 250 ms");
        assert_eq!(s(5, 8).stands(0), "waiting (UserRequest) for about 0 ms");
    }

    /// A look at this very process: a thread that spins, one that sleeps.
    #[test]
    fn freeze_look_tells_a_spinning_thread_from_a_sleeping_one() {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        static STOP: AtomicBool = AtomicBool::new(false);
        let spin = std::thread::Builder::new().name("t-spin".into()).spawn(|| while !STOP.load(Relaxed) { std::hint::spin_loop() }).unwrap();
        let rest = std::thread::Builder::new().name("t-rest".into()).spawn(|| while !STOP.load(Relaxed) { std::thread::sleep(Duration::from_millis(500)) }).unwrap();
        std::thread::sleep(Duration::from_millis(60));
        let (mut before, mut buffer, mut out) = (Vec::new(), Answer::default(), Vec::new());
        look(100, [0; 2], &mut before, &mut buffer, &mut out);
        std::thread::sleep(Duration::from_millis(60));
        look(160, [0; 2], &mut before, &mut buffer, &mut out);
        STOP.store(true, Relaxed);
        let _ = (spin.join(), rest.join());
        let text = out.join("\n");
        assert!(out.iter().any(|l| l.contains("t-spin") && (l.contains("running") || l.contains("READY"))), "{text}");
        assert!(!out.iter().any(|l| l.contains("t-rest") && l.contains("running")), "{text}");
        // (The standard library sleeps on a timer it waits for, or by the system's sleep.)
        assert!(text.contains(", UserRequest at") || text.contains("look, UserRequest at") || text.contains("look, DelayExecution at"), "{text}");
        assert!(text.contains("since the last look"), "{text}");
    }

    /// A thread that is ready but gets no processor (one of a higher priority
    /// spins on its only one) is read at once, and has its priority after.
    #[test]
    fn freeze_reads_a_thread_that_gets_no_processor() {
        use std::os::windows::io::AsRawHandle;
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        use windows_sys::Win32::System::Threading::{GetThreadPriority, SetThreadAffinityMask, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_BELOW_NORMAL};
        static STOP: AtomicBool = AtomicBool::new(false);
        let spin = |name: &str, priority: i32| {
            std::thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    // SAFETY: the calling thread's own handle.
                    unsafe {
                        SetThreadAffinityMask(GetCurrentThread(), 0b100_0000);
                        SetThreadPriority(GetCurrentThread(), priority);
                    }
                    while !STOP.load(Relaxed) {
                        std::hint::spin_loop();
                    }
                })
                .unwrap()
        };
        let low = spin("t-low", THREAD_PRIORITY_BELOW_NORMAL);
        std::thread::sleep(Duration::from_millis(60));
        let high = spin("t-high", THREAD_PRIORITY_ABOVE_NORMAL);
        std::thread::sleep(Duration::from_millis(60));
        let (mut before, mut answer, mut out) = (Vec::new(), Answer::default(), Vec::new());
        let from = Instant::now();
        look(100, [0; 2], &mut before, &mut answer, &mut out);
        let took = from.elapsed();
        // SAFETY: a live thread's handle.
        let priority = unsafe { GetThreadPriority(low.as_raw_handle().cast()) };
        STOP.store(true, Relaxed);
        let _ = (low.join(), high.join());
        let line = out.iter().find(|l| l.contains("t-low")).cloned().unwrap_or_default();
        assert!(line.contains("READY") && line.contains(" < "), "{line}");
        assert!(took < Duration::from_millis(500), "{took:?} {line}");
        assert_eq!(priority, THREAD_PRIORITY_BELOW_NORMAL);
    }

    /// Pages of a file that is not in the system's cache, touched through a
    /// mapping, are this process's hard faults.
    #[test]
    fn freeze_disk_counts_the_pages_this_process_reads_in() {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        #[link(name = "kernel32", kind = "raw-dylib")]
        unsafe extern "system" {
            fn CreateFileMappingW(file: HANDLE, attributes: *const u8, protect: u32, high: u32, low: u32, name: *const u16) -> HANDLE;
            fn MapViewOfFile(mapping: HANDLE, access: u32, high: u32, low: u32, bytes: usize) -> *const u8;
            fn UnmapViewOfFile(at: *const u8) -> i32;
        }
        const STEP: usize = 1 << 20;
        let path = std::env::temp_dir().join(format!("larp-freeze-{}.bin", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        std::io::Write::write_all(&mut &file, &vec![7u8; 16 * STEP]).unwrap();
        file.sync_all().unwrap();
        drop(file);
        // An open without buffering drops the file from the cache (FILE_FLAG_NO_BUFFERING).
        drop(std::fs::OpenOptions::new().read(true).custom_flags(0x2000_0000).open(&path).unwrap());
        let file = std::fs::File::open(&path).unwrap();
        let mut answer = Answer::default();
        assert!(answer.ask());
        let base = Disk::of(&answer);
        // SAFETY: a read-only view (PAGE_READONLY, FILE_MAP_READ) of a file of ours, read inside its length.
        let (sum, name) = unsafe {
            let mapping = CreateFileMappingW(file.as_raw_handle().cast(), std::ptr::null(), 2, 0, 0, std::ptr::null());
            let view = MapViewOfFile(mapping, 4, 0, 0, 0);
            assert!(!view.is_null());
            let sum: usize = (0..16).map(|i| view.add(i * STEP).read_volatile() as usize).sum();
            let name = file_at(view as u64);
            UnmapViewOfFile(view);
            CloseHandle(mapping);
            (sum, name)
        };
        assert!(answer.ask());
        let now = Disk::of(&answer);
        drop(file);
        let _ = std::fs::remove_file(&path);
        let me = u64::from(std::process::id());
        let text = now.since(&base, 1);
        assert_eq!(sum, 16 * 7);
        assert_eq!(name.as_deref(), path.file_name().and_then(|n| n.to_str()));
        assert!(now.of[&me].1 - base.of[&me].1 >= 8, "{text}");
        assert!(text.contains("THIS PROCESS"), "{text}");
        assert!(now.of[&me].0.contains("larp"), "{}", now.of[&me].0);
    }
}
