//! `LARP_THREAD_CPU` (diagnostic, off by default; `1` every 10 s, or a number of seconds): where the
//! process's processor time goes, by thread. A thread of its own, at below-normal priority, reads
//! every thread's kernel + user time with one system query (as the performance panel does) and logs
//! the process's cores, the busiest threads (cores each, name, start address by module), and the sums
//! by kind (the name with its digits taken out). 12-19: VIrage runs show the game holding about 9 of
//! the owner's 16 logical processors; this says which threads hold them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static STARTED: AtomicBool = AtomicBool::new(false);

/// Called at each frame's start: starts the reader once when the switch is set.
pub(crate) fn start_once() {
    if STARTED.load(Ordering::Relaxed) || STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let every = match std::env::var("LARP_THREAD_CPU")
        .ok()
        .map(|v| v.trim().to_owned())
        .as_deref()
    {
        None | Some("" | "0") => return,
        Some("1") => 10,
        Some(v) => v.parse::<u64>().unwrap_or(10).clamp(2, 600),
    };
    tracing::info!(
        every_s = every,
        "thread cpu (LARP_THREAD_CPU): the process's processor time by thread, logged every {every} s"
    );
    let _ = std::thread::Builder::new()
        .name("larp thread cpu".into())
        .spawn(move || run(Duration::from_secs(every)));
}

/// What is known of a thread: its name and start (module + offset), read when it first tops a line.
#[derive(Clone)]
struct Known {
    name: String,
    start: String,
}

fn run(every: Duration) {
    lower_priority();
    let (mut buffer, mut now) = (Vec::new(), Vec::new());
    crate::overlay::perf::own_threads(&mut buffer, &mut now);
    let mut before: HashMap<u32, u64> = now.iter().copied().collect();
    let mut at = Instant::now();
    let mut known: HashMap<u32, Known> = HashMap::new();
    loop {
        std::thread::sleep(every);
        crate::overlay::perf::own_threads(&mut buffer, &mut now);
        let wall = at.elapsed().as_secs_f64() * 1e7; // 100 ns units, as the times
        at = Instant::now();
        let mut grown: Vec<(u32, u64)> = now
            .iter()
            .map(|&(id, t)| (id, t.saturating_sub(before.get(&id).copied().unwrap_or(t))))
            .collect();
        before = now.iter().copied().collect();
        if wall <= 0.0 {
            continue;
        }
        let total: u64 = grown.iter().map(|g| g.1).sum();
        grown.sort_by(|a, b| b.1.cmp(&a.1));
        let cores = |t: u64| t as f64 / wall;
        let mut top = String::new();
        for &(id, t) in grown.iter().take(14) {
            let k = known.entry(id).or_insert_with(|| describe(id)).clone();
            top.push_str(&format!(
                "{:.2} {} [{} {}]; ",
                cores(t),
                id,
                k.name,
                k.start
            ));
        }
        // Names are read for the busy ones only; the rest by kind of start.
        let mut kinds: HashMap<String, u64> = HashMap::new();
        for &(id, t) in &grown {
            if t == 0 {
                continue;
            }
            let k = known.entry(id).or_insert_with(|| describe(id));
            let kind: String = if k.name.is_empty() {
                k.start.split('+').next().unwrap_or("?").to_owned()
            } else {
                k.name.chars().filter(|c| !c.is_ascii_digit()).collect()
            };
            *kinds.entry(kind).or_default() += t;
        }
        let mut kinds: Vec<_> = kinds.into_iter().collect();
        kinds.sort_by(|a, b| b.1.cmp(&a.1));
        let by_kind: String = kinds
            .iter()
            .take(12)
            .map(|(k, t)| format!("{:.2} {k}; ", cores(*t)))
            .collect();
        tracing::info!(
            "thread cpu ({:.0} s): the process {:.2} cores over {} threads; busiest (cores, id, name, start): {top}by kind: {by_kind}",
            wall / 1e7,
            cores(total),
            grown.len()
        );
        known.retain(|id, _| before.contains_key(id));
    }
}

#[cfg(windows)]
fn lower_priority() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    // SAFETY: lowers this thread's own priority.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}

#[cfg(not(windows))]
fn lower_priority() {}

#[cfg(windows)]
#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtQueryInformationThread(
        thread: isize,
        class: u32,
        info: *mut std::ffi::c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
}

/// A thread's description (its name) and start address as module + offset.
#[cfg(windows)]
fn describe(id: u32) -> Known {
    use windows_sys::Win32::Foundation::{CloseHandle, HMODULE, LocalFree};
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    use windows_sys::Win32::System::Threading::{
        GetThreadDescription, OpenThread, THREAD_QUERY_INFORMATION,
        THREAD_QUERY_LIMITED_INFORMATION,
    };
    let mut known = Known {
        name: String::new(),
        start: "?".into(),
    };
    // SAFETY: a handle to a thread of this process, closed below; the queries write only what is given.
    unsafe {
        let h = OpenThread(
            THREAD_QUERY_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            id,
        );
        if h.is_null() {
            return known;
        }
        let mut text = std::ptr::null_mut();
        if GetThreadDescription(h, &mut text) >= 0 && !text.is_null() {
            let len = (0..512).take_while(|&i| *text.add(i) != 0).count();
            known.name = String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
                .replace([';', '[', ']'], " ");
            LocalFree(text.cast());
        }
        let mut start = 0usize;
        // 9: ThreadQuerySetWin32StartAddress.
        if NtQueryInformationThread(
            h as isize,
            9,
            (&raw mut start).cast(),
            size_of::<usize>() as u32,
            std::ptr::null_mut(),
        ) == 0
            && start != 0
        {
            let mut module: HMODULE = std::ptr::null_mut();
            if GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                start as *const u16,
                &mut module,
            ) != 0
            {
                let mut path = [0u16; 260];
                let n = GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) as usize;
                let path = String::from_utf16_lossy(&path[..n]);
                let file = path.rsplit(['\\', '/']).next().unwrap_or("?").to_owned();
                known.start = format!("{file}+{:#x}", start - module as usize);
            } else {
                known.start = format!("{start:#x}");
            }
        }
        CloseHandle(h);
    }
    known
}

#[cfg(not(windows))]
fn describe(_id: u32) -> Known {
    Known {
        name: String::new(),
        start: "?".into(),
    }
}
