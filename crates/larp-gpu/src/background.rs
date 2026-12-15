//! Where the D3D12 runtime's background shader threads run
//! (`LARP_BACKGROUND_CORES`, [`confine`]).
//!
//! The runtime runs the driver's background work (compiling again shaders it
//! has measured, for minutes after pipelines were made or loaded) on four
//! "D3D Background Thread"s in this process, at idle priority. Idle priority
//! gives them only what is idle, but a thread on one hardware thread of a
//! core takes half of the core's units from the busy one beside it, and the
//! work keeps going through the first minutes of play. The host module
//! (`host.rs`, where the device is made) measured the cost in this layer:
//! the same shot took 1,000-1,200 ms a frame while those threads ran and
//! 830-950 ms from the moment they stopped.
//!
//! In VIctory (AnyXbox nb3/ports 35c25704, `VICTORY_BACKGROUND_CORES`) the
//! four threads took 2.6-2.9 cores for minutes of the opening cutscene on a
//! Ryzen 7 9800X3D (8 cores, 16 threads; 26-29 s of CPU in every 10 s), and
//! kept on one core they took one core's worth (9.5-10.9 s in every 10 s)
//! and still did their work in its idle time; the thread a frame waited for
//! worked a median 39.1 ms a frame with it against 41.5 without. The
//! recompiles are not switched off (the driver's better shaders still come,
//! later): only where they run is chosen.
//!
//! Which cores: the last `n` of the slowest efficiency class. On a host
//! whose cores are all alike that is its last core, away from core 0's
//! interrupts; on a host with two kinds, efficient cores; on a host whose
//! cores differ by cache only (two dies, one under a stacked cache), the
//! second die, which `larp-hle`'s placement does not bind the title to.

use std::time::{Duration, Instant};

/// What the runtime names its background threads (followed by a number).
const NAME: &str = "D3D Background Thread";

/// How many cores the runtime's background threads are kept on:
/// `LARP_BACKGROUND_CORES=<n>`; unset, 1; `0`, wherever the system runs
/// them (larp's own behaviour).
fn cores_asked() -> Option<usize> {
    let asked = std::env::var("LARP_BACKGROUND_CORES").ok();
    parse_cores(asked.as_deref())
}

/// [`cores_asked`] of the variable's value.
fn parse_cores(value: Option<&str>) -> Option<usize> {
    match value.map(str::trim) {
        None | Some("") => Some(1),
        Some(v) => match v.parse::<usize>() {
            Ok(0) => None,
            Ok(n) => Some(n),
            Err(_) => {
                tracing::warn!("LARP_BACKGROUND_CORES={v} is no number of cores; 1 is used");
                Some(1)
            }
        },
    }
}

/// The processors of group 0 as (efficiency class, core, logical
/// processor), from the system's CPU sets of this process.
fn processors() -> Vec<(u8, u8, u8)> {
    use windows_sys::Win32::System::SystemInformation::{
        GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut bytes = 0u32;
    // SAFETY: a size query; the process handle is the pseudo handle.
    unsafe {
        GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut bytes, GetCurrentProcess(), 0)
    };
    let mut buffer = vec![0u64; (bytes as usize).div_ceil(8).max(1)];
    // SAFETY: the buffer holds `bytes` bytes, aligned for the records.
    let ok = unsafe {
        GetSystemCpuSetInformation(
            buffer.as_mut_ptr().cast(),
            bytes,
            &mut bytes,
            GetCurrentProcess(),
            0,
        )
    };
    let mut all = Vec::new();
    let mut at = 0usize;
    while ok != 0 && at + size_of::<SYSTEM_CPU_SET_INFORMATION>() <= bytes as usize {
        // SAFETY: a record inside the buffer; each says its own size.
        let info = unsafe {
            &*(buffer
                .as_ptr()
                .cast::<u8>()
                .add(at)
                .cast::<SYSTEM_CPU_SET_INFORMATION>())
        };
        if info.Size == 0 {
            break;
        }
        // SAFETY: the record's type is CpuSet, the only one there is.
        let set = unsafe { &info.Anonymous.CpuSet };
        if set.Group == 0 {
            all.push((
                set.EfficiencyClass,
                set.CoreIndex,
                set.LogicalProcessorIndex,
            ));
        }
        at += info.Size as usize;
    }
    // Only those the process may run on (`crate::cpus`, `LARP_CPU_EMULATE`):
    // a thread's mask outside them is refused. (All of them unless the
    // process was bound.)
    let allowed = crate::cpus::process_mask();
    if allowed != 0 {
        all.retain(|p| u32::from(p.2) < u64::BITS && allowed & 1 << p.2 != 0);
    }
    all
}

/// The mask of the logical processors of the last `n` cores of the
/// slowest efficiency class among `all` (efficiency class, core, logical
/// processor); 0 when there are none.
fn mask_of_last_slow_cores(all: &[(u8, u8, u8)], n: usize) -> usize {
    let Some(slowest) = all.iter().map(|p| p.0).min() else {
        return 0;
    };
    let mut cores: Vec<u8> = all.iter().filter(|p| p.0 == slowest).map(|p| p.1).collect();
    cores.sort_unstable();
    cores.dedup();
    let last = &cores[cores.len().saturating_sub(n)..];
    all.iter()
        .filter(|p| {
            p.0 == slowest && last.contains(&p.1) && usize::from(p.2) < usize::BITS as usize
        })
        .fold(0, |mask, p| mask | 1 << p.2)
}

/// Calls `f` with the id of each thread of this process whose name starts
/// with `prefix`.
fn each_thread_named(prefix: &str, mut f: impl FnMut(u32)) {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, GetThreadDescription, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: plain Win32 calls; the snapshot and thread handles are closed
    // below, the entry is sized as the call asks, and the description is
    // freed as `GetThreadDescription` says.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return;
        }
        let pid = GetCurrentProcessId();
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            let tid = entry.th32ThreadID;
            if entry.th32OwnerProcessID == pid {
                let thread = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, tid);
                if !thread.is_null() {
                    let mut name: *mut u16 = std::ptr::null_mut();
                    if GetThreadDescription(thread, &mut name) >= 0 && !name.is_null() {
                        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
                        let named = String::from_utf16_lossy(std::slice::from_raw_parts(name, len))
                            .starts_with(prefix);
                        LocalFree(name.cast());
                        if named {
                            f(tid);
                        }
                    }
                    CloseHandle(thread);
                }
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
}

/// Keeps the threads named `prefix...` that are not in `kept` on the
/// processors of `mask` and adds them to `kept`; returns how many the
/// system refused.
fn keep_named(prefix: &str, mask: usize, kept: &mut Vec<u32>) -> usize {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenThread, SetThreadAffinityMask, THREAD_QUERY_INFORMATION, THREAD_SET_INFORMATION,
    };
    let mut refused = 0;
    each_thread_named(prefix, |tid| {
        if kept.contains(&tid) {
            return;
        }
        // SAFETY: a thread of this process, by its id; the handle is closed
        // here; the mask names processors of group 0.
        let was = unsafe {
            let thread = OpenThread(THREAD_SET_INFORMATION | THREAD_QUERY_INFORMATION, 0, tid);
            if thread.is_null() {
                0
            } else {
                let was = SetThreadAffinityMask(thread, mask);
                CloseHandle(thread);
                was
            }
        };
        if was != 0 {
            kept.push(tid);
        } else {
            refused += 1;
        }
    });
    refused
}

/// With [`cores_asked`]: a thread of the layer's, at idle priority, keeps
/// the runtime's background threads on those cores, looking for new ones
/// every 2 s for the first minute and every 10 s after (the runtime makes
/// them with the device, and may make more later). Called once, when the
/// device is made.
pub(crate) fn confine() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_IDLE,
    };
    static ONCE: std::sync::Once = std::sync::Once::new();
    let mut first = false;
    ONCE.call_once(|| first = true);
    if !first {
        return;
    }
    let Some(cores) = cores_asked() else {
        tracing::info!(
            "the runtime's background threads run wherever the system puts them (LARP_BACKGROUND_CORES=0)"
        );
        return;
    };
    let mask = mask_of_last_slow_cores(&processors(), cores);
    if mask == 0 {
        tracing::warn!(
            cores,
            "the runtime's background threads are left where they are: the system names no cores"
        );
        return;
    }
    let spawned = std::thread::Builder::new().name("larp background cores".into()).spawn(move || {
        // SAFETY: this thread's own priority.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE) };
        let mut kept: Vec<u32> = Vec::new();
        let began = Instant::now();
        let mut said = 0;
        loop {
            let before = kept.len();
            let refused = keep_named(NAME, mask, &mut kept);
            if kept.len() > before || refused > said {
                said = said.max(refused);
                tracing::info!(
                    threads = kept.len(),
                    refused,
                    cores,
                    mask = format_args!("{mask:#x}"),
                    "the runtime's background threads are kept on the last cores of the slowest kind \
                     (LARP_BACKGROUND_CORES; 0 leaves them to the system)"
                );
            }
            let every = if began.elapsed() < Duration::from_secs(60) { 2 } else { 10 };
            std::thread::sleep(Duration::from_secs(every));
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "no thread to keep the runtime's background threads on their cores");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_one_core_unless_set() {
        assert_eq!(parse_cores(None), Some(1));
        assert_eq!(parse_cores(Some(" ")), Some(1));
        assert_eq!(parse_cores(Some("0")), None);
        assert_eq!(parse_cores(Some("2")), Some(2));
        assert_eq!(parse_cores(Some("two")), Some(1));
    }

    /// Alike cores: the last core's two processors. Two kinds: the last
    /// cores of the efficient kind, whatever their numbers.
    #[test]
    fn the_last_cores_of_the_slowest_kind_are_taken() {
        // (class, core, logical processor): 8 cores of 2 threads, alike.
        let alike: Vec<(u8, u8, u8)> = (0..16u8).map(|p| (0, p / 2, p)).collect();
        assert_eq!(mask_of_last_slow_cores(&alike, 1), 0b11 << 14);
        assert_eq!(mask_of_last_slow_cores(&alike, 2), 0b1111 << 12);
        assert_eq!(mask_of_last_slow_cores(&alike, 99), 0xffff);
        // 2 fast cores of 2 threads (class 1), then 4 efficient ones of 1.
        let hybrid = [
            (1, 0, 0),
            (1, 0, 1),
            (1, 1, 2),
            (1, 1, 3),
            (0, 2, 4),
            (0, 3, 5),
            (0, 4, 6),
            (0, 5, 7),
        ];
        assert_eq!(mask_of_last_slow_cores(&hybrid, 1), 1 << 7);
        assert_eq!(mask_of_last_slow_cores(&hybrid, 3), 0b111 << 5);
        assert_eq!(mask_of_last_slow_cores(&[], 1), 0);
        // The real machine's: some processor, all in the process's group.
        assert_ne!(mask_of_last_slow_cores(&processors(), 1), 0);
    }

    /// Threads named so are kept on the processors asked for, each once,
    /// and the others are left alone.
    #[test]
    fn threads_named_so_are_kept_on_the_cores_asked_for() {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, GetProcessAffinityMask, OpenThread, SetThreadAffinityMask,
            THREAD_QUERY_INFORMATION, THREAD_SET_INFORMATION,
        };
        let (stop, wait) = std::sync::mpsc::channel::<()>();
        let wait = std::sync::Arc::new(std::sync::Mutex::new(wait));
        let spawn = |name: &str| {
            let wait = wait.clone();
            std::thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    let _ = wait.lock().unwrap().recv();
                })
                .unwrap()
        };
        let threads = [
            spawn("larp-test-keep kept 1"),
            spawn("larp-test-keep kept 2"),
            spawn("larp-test-keep other"),
        ];
        std::thread::sleep(Duration::from_millis(100));
        let (mut process, mut system) = (0usize, 0usize);
        // SAFETY: this process; out pointers ours.
        assert_ne!(
            unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) },
            0
        );
        let mask = mask_of_last_slow_cores(&processors(), 1);
        assert!(mask != 0 && mask & process == mask);
        let mut kept = Vec::new();
        assert_eq!(keep_named("larp-test-keep kept", mask, &mut kept), 0);
        assert_eq!(kept.len(), 2);
        // Asked again: nothing new.
        assert_eq!(keep_named("larp-test-keep kept", mask, &mut kept), 0);
        assert_eq!(kept.len(), 2);
        // What each thread's affinity was: the mask for those kept, the
        // process's for the other.
        let mut was = Vec::new();
        each_thread_named("larp-test-keep ", |tid| {
            // SAFETY: a thread of this process by its id, closed here.
            unsafe {
                let thread = OpenThread(THREAD_SET_INFORMATION | THREAD_QUERY_INFORMATION, 0, tid);
                was.push((kept.contains(&tid), SetThreadAffinityMask(thread, process)));
                CloseHandle(thread);
            }
        });
        was.sort_unstable();
        assert_eq!(was, [(false, process), (true, mask), (true, mask)]);
        drop(stop);
        for t in threads {
            let _ = t.join();
        }
    }
}
