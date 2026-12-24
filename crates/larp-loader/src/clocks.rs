//! The processor's real clocks, for a tester's log: once a minute, how fast each kind of core ran
//! and how busy it was, whether the PC was plugged in, its power mode, and at the start whether
//! memory integrity is on. Part of `LARP_FRAME_LOAD=1`.
//!
//! A laptop's processor and card share one power budget, so the same processor may run at a half of
//! its clock beside a busy card: a frame's processor time says nothing of that, these lines do.
//! Everything is read as any program may (performance counters, no driver, no rights).

use std::time::Duration;

use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW,
    PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows_sys::core::w;

/// `PDH_FMT_NOCAP100` (pdh.h): a percentage above 100 is given as it is, as a clock above the stated one.
const PDH_FMT_NOCAP100: u32 = 0x8000;
/// The time between two lines: what they say is the mean over it.
const EVERY: Duration = Duration::from_secs(60);

#[repr(C)]
#[derive(Default)]
struct PowerStatus {
    ac_line: u8,
    battery_flag: u8,
    battery_percent: u8,
    saver: u8,
    battery_life: u32,
    battery_full: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemPowerStatus(status: *mut PowerStatus) -> i32;
    fn GetSystemCpuSetInformation(info: *mut u8, length: u32, returned: *mut u32, process: isize, flags: u32) -> i32;
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtQuerySystemInformation(class: u32, out: *mut core::ffi::c_void, length: u32, returned: *mut u32) -> i32;
}

/// Starts the thread that writes the lines.
pub(crate) fn start() {
    let _ = std::thread::Builder::new().name("larp-clocks".into()).spawn(|| {
        tracing::info!("processor: memory integrity {}", match memory_integrity() {
            Some(true) => "on",
            Some(false) => "off",
            None => "not known",
        });
        let classes = classes();
        let Some(mut query) = Query::open() else {
            tracing::info!("processor: no clocks, Windows' counters could not be opened");
            return;
        };
        loop {
            std::thread::sleep(EVERY);
            let Some(cores) = query.read() else { continue };
            tracing::info!("processor: {}; {}", text(&cores, &classes), power());
        }
    });
}

/// A logical processor over the last stretch.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Core {
    /// Its number (of the first 64).
    at: u32,
    ghz: f64,
    /// The percent of the time it was busy.
    busy: f64,
}

/// "fast cores 4.10 GHz (the fastest 4.71), 38% busy; slow cores ...": each kind's mean clock,
/// weighted by how busy its processors were (an idle one's clock says nothing).
fn text(cores: &[Core], classes: &[u8; 64]) -> String {
    let mut kinds: Vec<u8> = cores.iter().filter_map(|c| classes.get(c.at as usize).copied()).collect();
    kinds.sort_unstable_by(|a, b| b.cmp(a));
    kinds.dedup();
    let several = kinds.len() > 1;
    let mut said = Vec::new();
    for (k, kind) in kinds.iter().enumerate() {
        let of: Vec<&Core> = cores.iter().filter(|c| classes.get(c.at as usize) == Some(kind)).collect();
        let busy: f64 = of.iter().map(|c| c.busy).sum();
        let ghz = if busy > 0.0 { of.iter().map(|c| c.ghz * c.busy).sum::<f64>() / busy } else { 0.0 };
        let fastest = of.iter().map(|c| c.ghz).fold(0.0, f64::max);
        let name = match (several, k) {
            (false, _) => "",
            (true, 0) => "fast ",
            (true, 1) => "slow ",
            _ => "slowest ",
        };
        said.push(format!("{} {name}processors at {ghz:.2} GHz (the fastest {fastest:.2}), {:.0}% busy", of.len(), busy / of.len() as f64));
    }
    said.join(", ")
}

/// Windows' counters of each logical processor.
struct Query {
    query: PDH_HQUERY,
    /// Its clock in percent of the stated one, the stated one in MHz, the percent of the time it was busy.
    counters: [PDH_HCOUNTER; 3],
}

impl Query {
    fn open() -> Option<Query> {
        let mut query = PDH_HQUERY::default();
        // SAFETY: plain calls with places of ours; what is opened is closed when it goes.
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                return None;
            }
            let mut q = Query { query, counters: [PDH_HCOUNTER::default(); 3] };
            for (path, counter) in [
                w!("\\Processor Information(*)\\% Processor Performance"),
                w!("\\Processor Information(*)\\Processor Frequency"),
                w!("\\Processor Information(*)\\% Processor Time"),
            ]
            .into_iter()
            .zip(&mut q.counters)
            {
                if PdhAddEnglishCounterW(q.query, path, 0, counter) != 0 {
                    return None;
                }
            }
            (PdhCollectQueryData(q.query) == 0).then_some(q)
        }
    }

    /// The means since the last call.
    fn read(&mut self) -> Option<Vec<Core>> {
        // SAFETY: a query of ours.
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return None;
        }
        let [part, stated, busy] = self.counters.map(values);
        let (part, stated, busy) = (part?, stated?, busy?);
        let of = |all: &[(u32, f64)], at: u32| all.iter().find(|v| v.0 == at).map(|v| v.1);
        Some(part.iter().filter_map(|&(at, p)| Some(Core { at, ghz: p / 100.0 * of(&stated, at)? / 1000.0, busy: of(&busy, at)? })).collect())
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        // SAFETY: a query of ours, closed once.
        unsafe { PdhCloseQuery(self.query) };
    }
}

/// A counter's value for each logical processor of the first group.
fn values(counter: PDH_HCOUNTER) -> Option<Vec<(u32, f64)>> {
    let format = PDH_FMT_DOUBLE | PDH_FMT_NOCAP100;
    let (mut bytes, mut count) = (0u32, 0u32);
    // SAFETY: asked for the size first, then into a buffer of that size, aligned for its items; the
    // names lie in it behind them, each ended by a zero.
    unsafe {
        if PdhGetFormattedCounterArrayW(counter, format, &mut bytes, &mut count, std::ptr::null_mut()) != PDH_MORE_DATA {
            return None;
        }
        let mut room = vec![0u64; (bytes as usize).div_ceil(8)];
        let items = room.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        if PdhGetFormattedCounterArrayW(counter, format, &mut bytes, &mut count, items) != 0 {
            return None;
        }
        let items = std::slice::from_raw_parts(items, count as usize);
        Some(
            items
                .iter()
                .filter(|i| i.FmtValue.CStatus <= 1 && !i.szName.is_null())
                .filter_map(|i| {
                    let len = (0..32).take_while(|&n| *i.szName.add(n) != 0).count();
                    let name = String::from_utf16_lossy(std::slice::from_raw_parts(i.szName, len));
                    Some((processor(&name)?, i.FmtValue.Anonymous.doubleValue))
                })
                .collect(),
        )
    }
}

/// The number in a counter's name of a logical processor, "0,17"; none for the sums ("0,_Total",
/// "_Total") and for another group's.
fn processor(name: &str) -> Option<u32> {
    let (group, number) = name.split_once(',')?;
    (group.trim() == "0").then(|| number.trim().parse().ok()).flatten().filter(|&n| n < 64)
}

/// The class of each logical processor of the first group (higher: faster); all 0 where Windows
/// does not say.
fn classes() -> [u8; 64] {
    let mut out = [0u8; 64];
    let mut bytes = 0u32;
    // SAFETY: asked for the size first, then into a buffer of that size.
    let info = unsafe {
        GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut bytes, 0, 0);
        let mut info = vec![0u8; bytes as usize];
        if bytes == 0 || GetSystemCpuSetInformation(info.as_mut_ptr(), bytes, &mut bytes, 0, 0) == 0 {
            return out;
        }
        info
    };
    // Entries of their own size: size and type (4 bytes each), id (4), group (2), number (1), core,
    // cache, node (1 each), class (1).
    let mut at = 0;
    while let Some(entry) = info.get(at..).filter(|e| e.len() >= 20) {
        let size = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]) as usize;
        if size < 20 {
            break;
        }
        if entry[12..14] == [0, 0]
            && let Some(class) = out.get_mut(usize::from(entry[14]))
        {
            *class = entry[18];
        }
        at += size;
    }
    out
}

/// "plugged in, power mode best performance".
fn power() -> String {
    let mut status = PowerStatus::default();
    // SAFETY: a structure of ours.
    let known = unsafe { GetSystemPowerStatus(&mut status) } != 0;
    let line = match (known, status.ac_line) {
        (true, 0) => "on battery",
        (true, 1) => "plugged in",
        _ => "power source not known",
    };
    let saver = if known && status.saver == 1 { ", battery saver on" } else { "" };
    format!("{line}{saver}, power mode {}", mode().map_or("not known", mode_name))
}

/// The power mode of the settings page, as its scheme's first field.
fn mode() -> Option<u32> {
    // SAFETY: a system library and its export, called with a place for its 16 bytes; older Windows
    // has no such export.
    unsafe {
        let library = LoadLibraryW(w!("powrprof.dll"));
        if library.is_null() {
            return None;
        }
        let get = GetProcAddress(library, c"PowerGetEffectiveOverlayScheme".as_ptr().cast())?;
        let get: unsafe extern "system" fn(*mut [u32; 4]) -> u32 = std::mem::transmute(get);
        let mut scheme = [0u32; 4];
        (get(&mut scheme) == 0).then_some(scheme[0])
    }
}

fn mode_name(scheme: u32) -> &'static str {
    match scheme {
        0 => "balanced",
        0x961c_c777 => "best power efficiency",
        0x3af9_b8d9 => "better performance",
        0xded5_74b5 => "best performance",
        _ => "another",
    }
}

/// Whether the kernel's code is checked by the hypervisor (Windows' "Memory integrity").
fn memory_integrity() -> Option<bool> {
    // SystemCodeIntegrityInformation: its size, then the options.
    const CLASS: u32 = 103;
    const HYPERVISOR: u32 = 0x400;
    let mut info = [8u32, 0];
    let mut returned = 0;
    // SAFETY: a structure of ours of the size it states.
    let status = unsafe { NtQuerySystemInformation(CLASS, info.as_mut_ptr().cast(), 8, &mut returned) };
    (status >= 0).then_some(info[1] & HYPERVISOR != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sums_are_no_processors() {
        assert_eq!(["0,0", "0,17", "0,_Total", "_Total", "1,3", "0,64"].map(processor), [Some(0), Some(17), None, None, None, None]);
    }

    #[test]
    fn a_kinds_clock_is_that_of_its_busy_processors() {
        let mut classes = [0u8; 64];
        classes[0] = 1;
        classes[1] = 1;
        let core = |at, ghz, busy| Core { at, ghz, busy };
        let cores = [core(0, 4.0, 90.0), core(1, 1.0, 10.0), core(2, 2.0, 50.0), core(3, 3.0, 0.0)];
        assert_eq!(
            text(&cores, &classes),
            "2 fast processors at 3.70 GHz (the fastest 4.00), 50% busy, 2 slow processors at 2.00 GHz (the fastest 3.00), 25% busy"
        );
        assert_eq!(text(&cores[..1], &classes), "1 processors at 4.00 GHz (the fastest 4.00), 90% busy");
        assert_eq!(text(&[], &classes), "");
    }

    #[test]
    fn this_pcs_clocks_are_read() {
        // (Windows' counters can be switched off: then there is nothing to read)
        let Some(mut query) = Query::open() else { return };
        std::thread::sleep(Duration::from_millis(300));
        let cores = query.read().expect("read again");
        assert!(!cores.is_empty());
        assert!(cores.iter().all(|c| (0.1..9.0).contains(&c.ghz) && (0.0..=100.5).contains(&c.busy)), "{cores:?}");
        println!("{}; {}; memory integrity {:?}", text(&cores, &classes()), power(), memory_integrity());
    }
}
