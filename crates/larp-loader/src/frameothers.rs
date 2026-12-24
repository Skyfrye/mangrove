//! Who else holds the processor: with the frame load on (`LARP_FRAME_LOAD=1`), one look a minute
//! at every process's processor time (`SystemProcessInformation`, which answers for protected
//! processes too). When the others took more than one processor over the minute, a line names the
//! five that took most, each by its program's name alone, the System process apart (paging and
//! memory compression are charged there or to "Memory Compression"), and says what memory
//! Windows had left. On a thread of its own. `LARP_FRAME_OTHERS=0`: no looks.
//!
//! A process that ended between two looks is not in the second, and its time is not counted;
//! interrupt time is no process's.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtQuerySystemInformation(class: u32, out: *mut core::ffi::c_void, length: u32, returned: *mut u32) -> i32;
}

const EVERY: Duration = Duration::from_secs(60);
/// A look that took longer than this is followed by the next one later.
const SLOW: Duration = Duration::from_millis(5);
const TOP: usize = 5;
/// The idle and the System process.
const IDLE: usize = 0;
const SYSTEM: usize = 4;

/// One process at one look: its processor time so far and when it began, in 100 ns.
#[derive(Clone, Debug, PartialEq)]
struct Process {
    id: usize,
    created: i64,
    time: u64,
    name: String,
}

/// The processes and when they were looked at (100 ns since 1601).
struct Look {
    at: i64,
    processes: Vec<Process>,
}

/// Processors used between two looks.
#[derive(Debug, Default)]
struct Shares {
    seconds: f64,
    this: f64,
    /// Every process but this one and the idle one, the System process with them.
    others: f64,
    system: f64,
    /// The others that used most, the System process not among them.
    top: Vec<(String, f64)>,
}

/// What each process used from `before` to `now`; `own` is this process. A process begun since
/// `before` counts with all its time; one first seen now that began earlier does not count.
fn shares(before: &Look, now: &Look, own: usize) -> Shares {
    let span = now.at.saturating_sub(before.at).max(1);
    let had: HashMap<(usize, i64), u64> = before.processes.iter().map(|p| ((p.id, p.created), p.time)).collect();
    let mut s = Shares { seconds: span as f64 / 1e7, ..Shares::default() };
    for p in now.processes.iter().filter(|p| p.id != IDLE) {
        let ran = match had.get(&(p.id, p.created)) {
            Some(&then) => p.time.saturating_sub(then),
            None if p.created >= before.at => p.time,
            None => continue,
        };
        let used = ran as f64 / span as f64;
        if p.id == own {
            s.this = used;
            continue;
        }
        s.others += used;
        if p.id == SYSTEM {
            s.system = used;
        } else if used >= 0.005 {
            s.top.push((p.name.clone(), used));
        }
    }
    s.top.sort_by(|a, b| b.1.total_cmp(&a.1));
    s.top.truncate(TOP);
    s
}

/// The line for `s`, or none while the others used one processor or less. `memory`: MB of
/// physical memory free and left to commit.
fn line(s: &Shares, processors: usize, memory: Option<(u64, u64)>, took: Duration) -> Option<String> {
    if s.others <= 1.0 {
        return None;
    }
    let top: Vec<String> = s.top.iter().map(|(name, used)| format!("{name} {used:.2}")).collect();
    let memory = memory.map_or_else(
        || "not read".to_owned(),
        |(free, commit)| format!("{free} MB free, {commit} MB left to commit"),
    );
    Some(format!(
        "frame load, other programs: {:.2} of {processors} processors over {:.0} s (this process {:.2}); \
         System {:.2}; most: {}; Windows' memory: {memory}; the look took {:.1} ms",
        s.others,
        s.seconds,
        s.this,
        s.system,
        top.join(", "),
        took.as_secs_f64() * 1e3
    ))
}

/// A program's name as the system gives it, cut to its last part and a short length.
fn tidy(name: &[u16]) -> String {
    let name = String::from_utf16_lossy(name);
    let name = name.rsplit(['\\', '/']).next().unwrap_or_default();
    let name: String = name.chars().filter(|c| !c.is_control()).take(40).collect();
    if name.is_empty() { "unnamed".to_owned() } else { name }
}

/// Every process now; `None` if the system refuses.
fn look() -> Option<Look> {
    // In words of eight bytes, as the records are aligned.
    let mut buffer = vec![0u64; 1 << 17];
    let mut tries = 0;
    loop {
        let bytes = (buffer.len() * 8) as u32;
        let mut needed = 0u32;
        // SAFETY: SystemProcessInformation into a buffer of `bytes` bytes of ours.
        let status = unsafe { NtQuerySystemInformation(5, buffer.as_mut_ptr().cast(), bytes, &mut needed) };
        if status >= 0 {
            break;
        }
        tries += 1;
        // STATUS_INFO_LENGTH_MISMATCH: more processes or threads than there is room for.
        if status as u32 != 0xC000_0004 || tries > 3 {
            return None;
        }
        buffer = vec![0u64; (needed as usize / 8).max(buffer.len()) + (1 << 13)];
    }
    let mut now = Default::default();
    // SAFETY: fills the structure.
    unsafe { GetSystemTimeAsFileTime(&mut now) };
    let at = i64::from(now.dwHighDateTime) << 32 | i64::from(now.dwLowDateTime);
    let mut processes = Vec::with_capacity(256);
    let mut record = 0usize;
    // SYSTEM_PROCESS_INFORMATION on x64, in words: the next record's offset (the low half of 0),
    // CreateTime 4, UserTime 5, KernelTime 6, ImageName 7 (length) and 8 (text), id 10.
    while let Some(words) = buffer.get(record..record + 11) {
        let text = words[8] as *const u16;
        let length = (words[7] & 0xFFFF) as usize / 2;
        let name = if text.is_null() {
            String::new()
        } else {
            // SAFETY: the system points the name into the buffer it filled, which lives here.
            tidy(unsafe { std::slice::from_raw_parts(text, length) })
        };
        processes.push(Process { id: words[10] as usize, created: words[4] as i64, time: words[5] + words[6], name });
        let next = (words[0] & 0xFFFF_FFFF) as usize;
        if next == 0 {
            break;
        }
        record += next / 8;
    }
    Some(Look { at, processes })
}

fn memory_left() -> Option<(u64, u64)> {
    // SAFETY: zeroed is valid for the figures.
    let mut p: PERFORMANCE_INFORMATION = unsafe { std::mem::zeroed() };
    p.cb = size_of::<PERFORMANCE_INFORMATION>() as u32;
    // SAFETY: a structure of that size, ours.
    if unsafe { K32GetPerformanceInfo(&mut p, p.cb) } == 0 {
        return None;
    }
    let mb = |pages: usize| (pages as u64 * p.PageSize as u64) >> 20;
    Some((mb(p.PhysicalAvailable), mb(p.CommitLimit.saturating_sub(p.CommitTotal))))
}

/// Starts the looks, unless `LARP_FRAME_OTHERS=0`.
pub(crate) fn start() {
    if std::env::var("LARP_FRAME_OTHERS").is_ok_and(|v| v.trim() == "0") {
        tracing::info!("frame load: no looks at other programs (LARP_FRAME_OTHERS=0)");
        return;
    }
    let _ = std::thread::Builder::new().name("larp-frame-others".into()).spawn(run);
}

fn run() {
    // SAFETY: a plain query.
    let own = unsafe { GetCurrentProcessId() } as usize;
    let processors = std::thread::available_parallelism().map_or(0, usize::from);
    let mut before = look();
    let mut wait = EVERY;
    loop {
        std::thread::sleep(wait);
        let started = Instant::now();
        let now = look();
        let took = started.elapsed();
        wait = if took > SLOW { EVERY * 5 } else { EVERY };
        if let (Some(before), Some(now)) = (&before, &now)
            && let Some(line) = line(&shares(before, now, own), processors, memory_left(), took)
        {
            tracing::info!("{line}");
        }
        before = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: u64 = 10_000_000;

    fn process(id: usize, created: i64, seconds: u64, name: &str) -> Process {
        Process { id, created, time: seconds * SECOND, name: name.to_owned() }
    }

    #[test]
    fn the_shares_of_two_looks() {
        let start = 1000 * SECOND as i64;
        let before = Look {
            at: start,
            processes: vec![
                process(IDLE, 0, 500, ""),
                process(SYSTEM, 1, 100, "System"),
                process(10, 2, 1000, "game.exe"),
                process(11, 3, 50, "scan.exe"),
                process(12, 4, 7, "still.exe"),
                process(13, 5, 900, "gone.exe"),
                process(14, 6, 800, "old-id.exe"),
            ],
        };
        let now = Look {
            at: start + 60 * SECOND as i64,
            processes: vec![
                process(IDLE, 0, 600, ""),
                process(SYSTEM, 1, 130, "System"),
                process(10, 2, 1000 + 318, "game.exe"),
                process(11, 3, 50 + 72, "scan.exe"),
                process(12, 4, 7, "still.exe"),
                // The same number for a process begun since the last look: all its time.
                process(14, start + 1, 24, "new.exe"),
                // Begun before the last look and not in it: not counted.
                process(15, 7, 4000, "unseen.exe"),
                process(16, 8, 1, "a.exe"),
            ],
        };
        let s = shares(&before, &now, 10);
        assert_eq!(s.seconds, 60.0);
        assert!((s.this - 5.3).abs() < 1e-9);
        assert!((s.system - 0.5).abs() < 1e-9);
        assert!((s.others - (0.5 + 1.2 + 0.4)).abs() < 1e-9, "{s:?}");
        let names: Vec<&str> = s.top.iter().map(|t| t.0.as_str()).collect();
        assert_eq!(names, ["scan.exe", "new.exe"]);
        assert_eq!(
            line(&s, 8, Some((812, 3100)), Duration::from_micros(2100)).as_deref(),
            Some(
                "frame load, other programs: 2.10 of 8 processors over 60 s (this process 5.30); System 0.50; \
                 most: scan.exe 1.20, new.exe 0.40; Windows' memory: 812 MB free, 3100 MB left to commit; \
                 the look took 2.1 ms"
            )
        );
    }

    #[test]
    fn five_at_most_and_no_line_at_one_processor_or_less() {
        let before = Look { at: 0, processes: (10..20).map(|i| process(i, 0, 0, "x")).collect() };
        let now = |seconds| Look {
            at: 60 * SECOND as i64,
            processes: (10..20).map(|i| process(i, 0, seconds, &format!("p{i}"))).collect(),
        };
        let s = shares(&before, &now(12), 1);
        assert_eq!(s.top.len(), TOP);
        assert!(line(&s, 8, None, Duration::ZERO).is_some());
        assert_eq!(line(&shares(&before, &now(5), 1), 8, None, Duration::ZERO), None);
    }

    #[test]
    fn names_carry_no_path() {
        let wide = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        assert_eq!(tidy(&wide("C:\\Users\\someone\\a.exe")), "a.exe");
        assert_eq!(tidy(&wide("Memory Compression")), "Memory Compression");
        assert_eq!(tidy(&[]), "unnamed");
    }

    #[test]
    fn this_machine_is_read() {
        let started = Instant::now();
        let found = look().expect("the processes");
        let took = started.elapsed();
        // SAFETY: a plain query.
        let own = unsafe { GetCurrentProcessId() } as usize;
        assert!(found.processes.iter().any(|p| p.id == own && !p.name.is_empty()));
        assert!(found.processes.iter().any(|p| p.id == SYSTEM));
        println!("{} processes in {:.2} ms", found.processes.len(), took.as_secs_f64() * 1e3);
    }
}
