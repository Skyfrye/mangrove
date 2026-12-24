//! `LARP_MEM_REPORT=1` (every build): every [`EVERY`] a few lines of what
//! holds the process's memory, by kind, so that what grows over a long run
//! shows by itself.
//!
//! - the process: private bytes, working set, private working set;
//! - its address space by kind, committed (a walk with `VirtualQuery`, no
//!   working-set queries): the title's heaps and views at console
//!   addresses, the process heaps' segments, 4 MiB windows of title
//!   memory, write-combined buffers, other private allocations by size;
//! - the process's heaps (`HeapSummary`, timed; given up when one look
//!   takes long);
//! - our own Rust allocations alive (a counting allocator in front of the
//!   system's, counting only while the switch is on: one relaxed load per
//!   allocation otherwise), by size class;
//! - the card: the layer's account by pool (`crate::hostmem`), with object
//!   counts, D3D12 Memory Allocator's heaps, and the system's figures;
//! - the lengths of the layer's tables and queues (`mem_lens` in each
//!   module), host objects alive by kind;
//! - the runtime's own (`larp-hle`: the title's physical pages and the
//!   like), through [`on_report`].
//!
//! Lines are `memory report: t=<process age s> <part>: key=value ...`,
//! for a script to take slopes of (sizes in MB with one decimal, counts
//! plain). The report runs on a thread of its own and never in a frame.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// How often the report is written.
const EVERY: Duration = Duration::from_secs(30);

/// Whether the report is on (`LARP_MEM_REPORT` set and not `0`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_MEM_REPORT").is_ok_and(|v| !v.trim().is_empty() && v.trim() != "0"))
}

/// What the runtime adds to the report: a part's name and its pairs.
static ON_REPORT: OnceLock<fn() -> Vec<(&'static str, String)>> = OnceLock::new();

/// Sets what the runtime adds to each memory report (`larp-hle`: the
/// title's physical pages and allocations).
pub fn on_report(report: fn() -> Vec<(&'static str, String)>) {
    let _ = ON_REPORT.set(report);
}

/// Starts the report's thread, once, when the switch is on (called with
/// each frame line).
pub(crate) fn start() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if !on() || STARTED.swap(true, Relaxed) {
        return;
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        counting::ON.store(true, Relaxed);
        let stacks = std::env::var("LARP_MEM_STACKS").ok().filter(|v| !v.trim().is_empty() && v.trim() != "0");
        if let Some(v) = stacks {
            let least = v.trim().parse::<usize>().ok().filter(|&n| n > 1).unwrap_or(8192);
            counting::stacks::LEAST.store(least, Relaxed);
            counting::stacks::RATE.store(std::env::var("LARP_MEM_STACKS_RATE").is_ok_and(|v| v.trim() == "1"), Relaxed);
            counting::stacks::ON.store(true, Relaxed);
            tracing::info!(least, "memory report: our blocks of at least this many bytes counted by the stack that made them (LARP_MEM_STACKS)");
        }
    }
    tracing::info!(
        every_s = EVERY.as_secs(),
        "memory report: on (LARP_MEM_REPORT): what holds memory, by kind, every 30 s; our own allocations counted from now"
    );
    let _ = std::thread::Builder::new().name("larp-memreport".into()).spawn(|| {
        loop {
            report();
            std::thread::sleep(EVERY);
        }
    });
}

/// Seconds since the process began.
fn age() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user, mut now) = (zero, zero, zero, zero, zero);
    // SAFETY: our own process; plain out structures.
    unsafe {
        GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user);
        GetSystemTimeAsFileTime(&mut now);
    }
    let t = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
    t(now).saturating_sub(t(created)) as f64 / 1e7
}

fn mb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1u64 << 20) as f64)
}

fn mbi(bytes: i64) -> String {
    format!("{:.1}", bytes as f64 / (1u64 << 20) as f64)
}

/// Writes the pairs of one part, cut into lines of at most 40 pairs.
fn line(t: f64, part: &str, pairs: &[(String, String)]) {
    for (i, chunk) in pairs.chunks(40).enumerate() {
        let text: Vec<String> = chunk.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let part = if i == 0 { part.to_owned() } else { format!("{part}{}", i + 1) };
        tracing::info!("memory report: t={t:.0} {part}: {}", text.join(" "));
    }
}

fn pair(k: impl Into<String>, v: impl ToString) -> (String, String) {
    (k.into(), v.to_string())
}

/// One report.
fn report() {
    let t = age();
    process(t);
    address_space(t);
    heaps(t);
    #[cfg(not(feature = "diagnostics"))]
    rust_heap(t);
    #[cfg(not(feature = "diagnostics"))]
    stacks(t);
    card(t);
    tables(t);
    if let Some(runtime) = ON_REPORT.get() {
        let parts = runtime();
        for (part, text) in parts {
            tracing::info!("memory report: t={t:.0} {part}: {text}");
        }
    }
}

/// The process's counters and the PC's.
fn process(t: f64) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    unsafe { GlobalMemoryStatusEx(&mut m) };
    line(
        t,
        "process",
        &[
            pair("private", mb(c.PagefileUsage as u64)),
            pair("ws", mb(c.WorkingSetSize as u64)),
            pair("private_ws", mb(crate::host::private_resident())),
            pair("pc_avail", mb(m.ullAvailPhys)),
            pair("pc_commit_left", mb(m.ullAvailPageFile)),
            pair("handles", handles()),
        ],
    );
}

/// The process's open handles.
fn handles() -> u32 {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut n = 0u32;
    // SAFETY: our own process; an out value.
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) };
    n
}

/// Committed memory by kind, from a walk of the address space.
fn address_space(t: f64) {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_FREE, MEM_IMAGE, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_WRITECOMBINE, VirtualQuery,
    };
    const KINDS: [&str; 11] = [
        "title_private",
        "title_views",
        "title_pool",
        "heap_segments",
        "windows_4m",
        "write_combined",
        "other_private_big",
        "other_private_small",
        "host_mapped",
        "images",
        "heap_bases",
    ];
    /// Console addresses lie below this.
    const HOST: usize = 1 << 40;
    let started = Instant::now();
    let heap_bases: std::collections::HashSet<usize> = process_heaps().into_iter().collect();
    // Allocation base, bytes, committed, type, protection.
    let mut regions: Vec<(usize, usize, bool, u32, u32)> = Vec::with_capacity(1 << 16);
    let mut at = 0usize;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        if m.State != MEM_FREE {
            regions.push((m.AllocationBase as usize, m.RegionSize, m.State == MEM_COMMIT, m.Type, m.Protect));
        }
        let next = (m.BaseAddress as usize).saturating_add(m.RegionSize);
        if next <= at {
            break;
        }
        at = next;
    }
    let walk_ms = started.elapsed().as_secs_f64() * 1e3;
    let mut whole: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    for r in &regions {
        *whole.entry(r.0).or_default() += r.1;
    }
    let kind = |r: &(usize, usize, bool, u32, u32)| -> usize {
        let size = whole.get(&r.0).copied().unwrap_or(0);
        let console = r.0 < HOST;
        if r.3 == MEM_IMAGE {
            9
        } else if r.3 == MEM_MAPPED {
            match (console, size >= 1 << 30) {
                (false, _) => 8,
                (true, true) => 2,
                (true, false) => 1,
            }
        } else if console {
            0
        } else if heap_bases.contains(&r.0) {
            10
        } else if size == 0xfd_0000 {
            3
        } else if size == 4 << 20 {
            4
        } else if r.4 & PAGE_WRITECOMBINE != 0 {
            5
        } else if size >= 1 << 20 {
            6
        } else {
            7
        }
    };
    let mut committed = [0u64; KINDS.len()];
    let mut allocations: [std::collections::HashSet<usize>; KINDS.len()] = Default::default();
    // Other private allocations of 1 MB and more, and write-combined ones,
    // by (kind, whole size): count and committed bytes.
    let mut groups: std::collections::HashMap<(usize, usize), (u64, u64)> = std::collections::HashMap::new();
    let mut by_allocation: std::collections::HashMap<usize, (usize, u64)> = std::collections::HashMap::new();
    for r in regions.iter().filter(|r| r.2) {
        let k = kind(r);
        committed[k] += r.1 as u64;
        allocations[k].insert(r.0);
        if k == 5 || k == 6 {
            by_allocation.entry(r.0).or_insert((k, 0)).1 += r.1 as u64;
        }
    }
    for (base, &(k, bytes)) in &by_allocation {
        let g = groups.entry((k, whole.get(base).copied().unwrap_or(0))).or_default();
        g.0 += 1;
        g.1 += bytes;
    }
    let mut pairs = vec![pair("walk_ms", format!("{walk_ms:.1}")), pair("regions", regions.len())];
    for (k, name) in KINDS.iter().enumerate() {
        pairs.push(pair(*name, mb(committed[k])));
        pairs.push(pair(format!("{name}_n"), allocations[k].len()));
    }
    line(t, "map", &pairs);
    let mut groups: Vec<((usize, usize), (u64, u64))> = groups.into_iter().collect();
    groups.sort_by_key(|g| std::cmp::Reverse(g.1.1));
    let biggest: Vec<(String, String)> = groups
        .iter()
        .take(12)
        .map(|&((k, size), (n, bytes))| {
            pair(format!("{}{:.2}MB", if k == 5 { "wc_" } else { "big_" }, size as f64 / (1u64 << 20) as f64), format!("{n}x{}", mb(bytes)))
        })
        .collect();
    line(t, "map_groups", &biggest);
}

/// The process's heaps' handles.
fn process_heaps() -> Vec<usize> {
    use windows_sys::Win32::System::Memory::GetProcessHeaps;
    let mut handles = vec![std::ptr::null_mut(); 256];
    // SAFETY: room for that many handles.
    let n = unsafe { GetProcessHeaps(handles.len() as u32, handles.as_mut_ptr()) } as usize;
    handles.truncate(n.min(256));
    handles.into_iter().map(|h| h as usize).collect()
}

/// Each heap's committed and allocated bytes (`HeapSummary`), the default
/// heap first, then the largest. Given up for the run when one look takes
/// more than 100 ms (it may hold a heap's lock while it looks).
fn heaps(t: f64) {
    use windows_sys::Win32::System::Memory::{GetProcessHeap, HEAP_SUMMARY, HeapSummary};
    static GIVEN_UP: AtomicBool = AtomicBool::new(false);
    if GIVEN_UP.load(Relaxed) {
        return;
    }
    // SAFETY: a plain query.
    let default = unsafe { GetProcessHeap() } as usize;
    let mut rows: Vec<(usize, u64, u64, f64)> = Vec::new();
    let mut longest = 0f64;
    for h in process_heaps() {
        let mut s = HEAP_SUMMARY { cb: size_of::<HEAP_SUMMARY>() as u32, ..Default::default() };
        let started = Instant::now();
        // SAFETY: a heap handle the process lists; a sized structure.
        let ok = unsafe { HeapSummary(h as _, 0, &mut s) } != 0;
        let ms = started.elapsed().as_secs_f64() * 1e3;
        longest = longest.max(ms);
        if ok {
            rows.push((h, s.cbCommitted as u64, s.cbAllocated as u64, ms));
        }
        if ms > 100.0 {
            GIVEN_UP.store(true, Relaxed);
            tracing::info!(heap = format_args!("{h:#x}"), ms, "memory report: a heap's summary took long: heaps not looked at again");
            break;
        }
    }
    let all_committed: u64 = rows.iter().map(|r| r.1).sum();
    let all_allocated: u64 = rows.iter().map(|r| r.2).sum();
    rows.sort_by_key(|r| (r.0 != default, std::cmp::Reverse(r.1)));
    let mut pairs = vec![
        pair("n", rows.len()),
        pair("longest_ms", format!("{longest:.1}")),
        pair("committed", mb(all_committed)),
        pair("allocated", mb(all_allocated)),
    ];
    for r in rows.iter().take(8) {
        let name = if r.0 == default { "default".to_owned() } else { format!("h{:x}", r.0) };
        pairs.push(pair(format!("{name}_committed"), mb(r.1)));
        pairs.push(pair(format!("{name}_allocated"), mb(r.2)));
    }
    line(t, "heaps", &pairs);
}

/// Our own allocations alive since the report began, by size class.
#[cfg(not(feature = "diagnostics"))]
fn rust_heap(t: f64) {
    let (bytes, blocks) = counting::totals();
    let mut pairs = vec![pair("live", mbi(bytes.iter().sum())), pair("blocks", blocks.iter().sum::<i64>())];
    // Classes by the size of a block: under 64 B, to 256 B, to 1 KiB, to 4
    // KiB, to 64 KiB, to 1 MiB, to 16 MiB, larger.
    let edges = [6usize, 8, 10, 12, 16, 20, 24, counting::CLASSES];
    let names = ["lt64", "lt256", "lt1k", "lt4k", "lt64k", "lt1m", "lt16m", "big"];
    let mut from = 0;
    for (edge, name) in edges.iter().zip(names) {
        let b: i64 = bytes[from..*edge].iter().sum();
        let n: i64 = blocks[from..*edge].iter().sum();
        pairs.push(pair(name, mbi(b)));
        pairs.push(pair(format!("{name}_n"), n));
        from = *edge;
    }
    line(t, "rust_heap", &pairs);
}

/// The layer's account of the card's memory and the PC's by pool, the
/// objects counted in each, and the system's figures.
fn card(t: f64) {
    use crate::hostmem::{POOLS, Place};
    let a = crate::hostmem::now();
    let objects = crate::hostmem::objects();
    let mut pairs = Vec::new();
    if let Some([own, shared]) = crate::host::host().and_then(|h| h.video_memory_groups()) {
        pairs.push(pair("own_used", mb(own[1])));
        pairs.push(pair("own_budget", mb(own[0])));
        pairs.push(pair("shared_used", mb(shared[1])));
        let card = a.total(Place::Card);
        pairs.push(pair("in_no_pool", mbi(own[1] as i64 - card as i64)));
    }
    pairs.push(pair("layer_card", mb(a.total(Place::Card))));
    pairs.push(pair("layer_pc", mb(a.total(Place::Pc))));
    pairs.push(pair("free_card", mb(a.free[0])));
    pairs.push(pair("free_streamed", mb(a.streamed_free)));
    pairs.push(pair("free_pc", mb(a.free[1])));
    pairs.push(pair("kept_mips", mb(crate::mips::kept_bytes())));
    if let Some([count, pooled, all]) = crate::texheap::blocks() {
        pairs.push(pair("d3d12ma_heaps", count));
        pairs.push(pair("d3d12ma_pooled", mb(pooled)));
        pairs.push(pair("d3d12ma_all", mb(all)));
    }
    let [placed, given, lost, heaps, released] = crate::heaps::counts();
    pairs.push(pair("heaps_placed", placed));
    pairs.push(pair("heaps_given_back", given));
    pairs.push(pair("heaps_lost", lost));
    pairs.push(pair("heaps", heaps));
    pairs.push(pair("heaps_released", released));
    for p in POOLS {
        let name = p.name().replace([' ', ','], "_").replace("__", "_");
        for (place, tag) in [(Place::Card, "card"), (Place::Pc, "pc")] {
            let bytes = a.pools[p as usize][place as usize];
            let n = objects[p as usize][place as usize];
            if bytes > 0 || n > 0 {
                pairs.push(pair(format!("{name}.{tag}"), mb(bytes)));
                pairs.push(pair(format!("{name}.{tag}_n"), n));
            }
        }
    }
    line(t, "card", &pairs);
}

/// Host objects alive by kind and the lengths of the layer's tables.
fn tables(t: f64) {
    let started = Instant::now();
    let mut lens: Vec<(&'static str, u64)> = Vec::with_capacity(160);
    let alive: Vec<u64> = crate::host::ALIVE.iter().map(|a| a.load(Relaxed)).collect();
    let lists: Vec<u64> = crate::host::LISTS.iter().map(|a| a.load(Relaxed)).collect();
    let made: Vec<u64> = crate::host::MADE.iter().map(|a| a.load(Relaxed)).collect();
    lens.extend([
        ("host_lists_alive", alive[0]),
        ("list_chunks", alive[1]),
        ("list_chunk_bytes", alive[2]),
        ("list_chunks_spare", alive[3]),
        ("list_chunk_spare_bytes", alive[4]),
        ("list_uploads", alive[6]),
        ("list_upload_bytes", alive[7]),
        ("host_lists_made", lists[0]),
        ("preludes_made", lists[1]),
        ("lists_never_reset", lists[3]),
        ("made_upload_buffers", made[0]),
        ("made_shared_buffers", made[2]),
        ("made_card_buffers", made[4]),
        ("host_textures", crate::resource::HOST_TEXTURES[0].load(Relaxed)),
        ("host_texture_bytes", crate::resource::HOST_TEXTURES[1].load(Relaxed)),
        ("host_copies_made", crate::resource::COPIES_MADE.load(Relaxed)),
        ("shadow_live", crate::shadow::LIVE[0].load(Relaxed)),
        ("shadow_live_bytes", crate::shadow::LIVE[1].load(Relaxed)),
    ]);
    crate::host::mem_lens(&mut lens);
    crate::resource::mem_lens(&mut lens);
    crate::shadow::mem_lens(&mut lens);
    crate::texevents::mem_lens(&mut lens);
    crate::texture::mem_lens(&mut lens);
    crate::mips::mem_lens(&mut lens);
    crate::rt::mem_lens(&mut lens);
    crate::descriptor::mem_lens(&mut lens);
    crate::descriptor::stage::mem_lens(&mut lens);
    crate::regions::mem_lens(&mut lens);
    crate::titleviews::mem_lens(&mut lens);
    crate::object::mem_lens(&mut lens);
    crate::list::mem_lens(&mut lens);
    crate::allocators::mem_lens(&mut lens);
    crate::finals::mem_lens(&mut lens);
    crate::bufobj::mem_lens(&mut lens);
    crate::copyback::readbacks::mem_lens(&mut lens);
    crate::wcheap::mem_lens(&mut lens);
    crate::wcdemand::mem_lens(&mut lens);
    crate::slotfree::mem_lens(&mut lens);
    crate::pipeline::mem_lens(&mut lens);
    crate::pieces::mem_lens(&mut lens);
    crate::framewaits::mem_lens(&mut lens);
    crate::queue::mem_lens(&mut lens);
    crate::dlssfg::mem_lens(&mut lens);
    crate::cardzones::mem_lens(&mut lens);
    let mut pairs: Vec<(String, String)> = lens.iter().map(|&(k, v)| pair(k, v)).collect();
    pairs.insert(0, pair("look_ms", format!("{:.1}", started.elapsed().as_secs_f64() * 1e3)));
    line(t, "tables", &pairs);
    let made: Vec<(String, String)> = crate::made::made_since_start()
        .into_iter()
        .flat_map(|(site, n, bytes)| [pair(format!("{site}_n"), n), pair(site, mb(bytes))])
        .collect();
    line(t, "made", &made);
}

/// The system's allocator with our own blocks counted while the report is
/// on ([`ON`]): by size class (floor of the size's base-2 logarithm), in
/// stripes by thread so that threads do not share a counter's line.
/// Counted from when the report starts: blocks made before and freed after
/// take their bytes off, so the figures are a level from then on, whose
/// growth is what they say.
/// The allocator behind Rust's allocations in this build, for the log.
pub fn allocator() -> &'static str {
    #[cfg(not(feature = "diagnostics"))]
    {
        if counting::system_asked() { "the system's heap (LARP_ALLOCATOR=system)" } else { "mimalloc (LARP_ALLOCATOR=system for the system's heap)" }
    }
    #[cfg(feature = "diagnostics")]
    {
        "the system's heap, counted (a diagnostics build)"
    }
}

/// mimalloc's purge delay set to 0, so freed memory goes back to the system
/// at once rather than after 10 ms (100 ms in its arenas), which on our
/// threads that free and then sleep left it resident: mem4 (12-14) at the
/// user's settings, working set 12.46 -> 11.16 GB (the system's heap: 11.23),
/// frame time 28.0 ms against 27.7 with the system's heap. Kept where
/// `MIMALLOC_PURGE_DELAY` says otherwise or the system's heap is asked for.
pub fn allocator_setup() {
    #[cfg(not(feature = "diagnostics"))]
    {
        if counting::system_asked() || std::env::var_os("MIMALLOC_PURGE_DELAY").is_some() {
            return;
        }
        unsafe extern "C" {
            fn mi_option_set(option: i32, value: std::ffi::c_long);
        }
        // `mi_option_purge_delay` in mimalloc 2.3's `mi_option_e`.
        const PURGE_DELAY: i32 = 15;
        // `LARP_PURGE_DELAY_MS` for timing runs: -1 never purges.
        let delay = std::env::var("LARP_PURGE_DELAY_MS").ok().and_then(|v| v.parse::<std::ffi::c_long>().ok()).unwrap_or(0);
        // SAFETY: mimalloc's own setter of a plain option, which it reads at
        // each purge; the library is linked as Rust's allocator.
        unsafe { mi_option_set(PURGE_DELAY, delay) };
        tracing::info!("allocator: mimalloc gives freed memory back after {delay} ms (MIMALLOC_PURGE_DELAY=10 for its default)");
    }
}

#[cfg(not(feature = "diagnostics"))]
mod counting {
    use std::alloc::{GlobalAlloc, Layout, System};

    /// What stands behind the counting: Microsoft's mimalloc (MIT, built from
    /// source, no malloc override), whose per-thread heaps keep the pipeline
    /// workers and the recording threads off the system heap's locks; the
    /// system's heap with `LARP_ALLOCATOR=system`. Only Rust's allocations go
    /// through it: the title's CRT, D3D12 and the driver keep their own.
    /// After skuza-oss/vodka efcd2ae, which made mimalloc its allocator.
    struct Backend;
    static BACKEND: Backend = Backend;

    /// Whether `LARP_ALLOCATOR=system` is set, read once without allocating
    /// (this runs inside the first allocation).
    pub(super) fn system_asked() -> bool {
        use std::sync::atomic::AtomicU8;
        static ASKED: AtomicU8 = AtomicU8::new(0);
        match ASKED.load(Relaxed) {
            1 => false,
            2 => true,
            _ => {
                #[link(name = "kernel32")]
                unsafe extern "system" {
                    fn GetEnvironmentVariableW(name: *const u16, buffer: *mut u16, size: u32) -> u32;
                }
                const NAME: [u16; 15] = {
                    let text = b"LARP_ALLOCATOR\0";
                    let mut wide = [0u16; 15];
                    let mut i = 0;
                    while i < 15 {
                        wide[i] = text[i] as u16;
                        i += 1;
                    }
                    wide
                };
                let mut value = [0u16; 8];
                // SAFETY: a terminated name and a buffer of the size told.
                let n = unsafe { GetEnvironmentVariableW(NAME.as_ptr(), value.as_mut_ptr(), value.len() as u32) } as usize;
                let system = n == 6 && value[..6].iter().zip(b"system").all(|(&w, &c)| w == c as u16 || w == c.to_ascii_uppercase() as u16);
                ASKED.store(if system { 2 } else { 1 }, Relaxed);
                system
            }
        }
    }

    // SAFETY: every call goes to one allocator unchanged, the same one for
    // the whole run (the choice is made at the first call).
    unsafe impl GlobalAlloc for Backend {
        #[inline]
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: the caller's contract, passed on.
            unsafe { if system_asked() { System.alloc(layout) } else { mimalloc::MiMalloc.alloc(layout) } }
        }
        #[inline]
        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            // SAFETY: the caller's contract, passed on.
            unsafe { if system_asked() { System.alloc_zeroed(layout) } else { mimalloc::MiMalloc.alloc_zeroed(layout) } }
        }
        #[inline]
        unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
            // SAFETY: the caller's contract, passed on; the block is this allocator's.
            unsafe { if system_asked() { System.dealloc(at, layout) } else { mimalloc::MiMalloc.dealloc(at, layout) } }
        }
        #[inline]
        unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            // SAFETY: the caller's contract, passed on; the block is this allocator's.
            unsafe { if system_asked() { System.realloc(at, layout, size) } else { mimalloc::MiMalloc.realloc(at, layout, size) } }
        }
    }
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering::Relaxed};

    pub(super) static ON: AtomicBool = AtomicBool::new(false);

    pub(super) const CLASSES: usize = 32;
    const STRIPES: usize = 16;

    #[repr(align(64))]
    struct Stripe([[AtomicI64; 2]; CLASSES]);

    static STRIPES_OF: [Stripe; STRIPES] = [const { Stripe([const { [AtomicI64::new(0), AtomicI64::new(0)] }; CLASSES]) }; STRIPES];
    static NEXT: AtomicU32 = AtomicU32::new(0);

    thread_local! {
        static MINE: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) };
    }

    fn stripe() -> usize {
        MINE.try_with(|m| {
            let mut s = m.get();
            if s == u32::MAX {
                s = NEXT.fetch_add(1, Relaxed) % STRIPES as u32;
                m.set(s);
            }
            s as usize
        })
        .unwrap_or(0)
    }

    fn class(size: usize) -> usize {
        ((usize::BITS - 1 - (size | 1).leading_zeros()) as usize).min(CLASSES - 1)
    }

    #[inline]
    fn count(size: usize, made: bool) {
        if !ON.load(Relaxed) {
            return;
        }
        let c = &STRIPES_OF[stripe()].0[class(size)];
        let (bytes, blocks) = if made { (size as i64, 1) } else { (-(size as i64), -1) };
        c[0].fetch_add(bytes, Relaxed);
        c[1].fetch_add(blocks, Relaxed);
    }

    /// Bytes and blocks alive by class, over the stripes.
    pub(super) fn totals() -> ([i64; CLASSES], [i64; CLASSES]) {
        let mut bytes = [0i64; CLASSES];
        let mut blocks = [0i64; CLASSES];
        for s in &STRIPES_OF {
            for (k, c) in s.0.iter().enumerate() {
                bytes[k] += c[0].load(Relaxed);
                blocks[k] += c[1].load(Relaxed);
            }
        }
        (bytes, blocks)
    }

    struct Counting;

    // SAFETY: every call goes to the system's allocator unchanged; only
    // counters are kept beside it.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: the caller's contract, passed on.
            let at = unsafe { BACKEND.alloc(layout) };
            if !at.is_null() {
                count(layout.size(), true);
                stacks::made(at, layout.size());
            }
            at
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            // SAFETY: the caller's contract, passed on.
            let at = unsafe { BACKEND.alloc_zeroed(layout) };
            if !at.is_null() {
                count(layout.size(), true);
                stacks::made(at, layout.size());
            }
            at
        }

        unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
            count(layout.size(), false);
            stacks::freed(at, layout.size());
            // SAFETY: the caller's contract, passed on.
            unsafe { BACKEND.dealloc(at, layout) };
        }

        unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            stacks::freed(at, layout.size());
            // SAFETY: the caller's contract, passed on.
            let moved = unsafe { BACKEND.realloc(at, layout, size) };
            if !moved.is_null() {
                count(layout.size(), false);
                count(size, true);
                stacks::made(moved, size);
            }
            moved
        }
    }

    /// `LARP_MEM_STACKS=<least bytes>` (with the report; 8192 when not a
    /// number): our blocks of at least that size alive, by the call stack
    /// that made them (or last grew them), for the report's `stacks` part.
    /// Fixed tables, nothing allocated here: a site table by stack hash and
    /// a block table by address (open addressing; a block not placed is
    /// counted lost and its site never sees its release). The frames are
    /// written as offsets in the executable, to be read with its PDB.
    pub(super) mod stacks {
        use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

        pub(in super::super) static ON: AtomicBool = AtomicBool::new(false);
        /// `LARP_MEM_STACKS_RATE=1`: only how many blocks each site makes, not what is alive (no
        /// block is looked up when it is let go), so that every small block can be counted, and by
        /// the [`RATE_FRAMES`] frames nearest to it: with all of them the title's own callers make
        /// more sites than the table holds.
        pub(in super::super) static RATE: AtomicBool = AtomicBool::new(false);
        pub(in super::super) static LEAST: AtomicUsize = AtomicUsize::new(usize::MAX);
        pub(in super::super) const FRAMES: usize = 20;
        const RATE_FRAMES: usize = 7;
        pub(in super::super) const SITES: usize = 1 << 14;
        const BLOCKS: usize = 1 << 21;
        const GONE: usize = 1;

        pub(in super::super) struct Site {
            pub(in super::super) hash: AtomicU64,
            pub(in super::super) frames: [AtomicUsize; FRAMES],
            pub(in super::super) live: AtomicI64,
            pub(in super::super) blocks: AtomicI64,
            pub(in super::super) made: AtomicU64,
        }

        pub(in super::super) static SITE: [Site; SITES] = [const {
            Site {
                hash: AtomicU64::new(0),
                frames: [const { AtomicUsize::new(0) }; FRAMES],
                live: AtomicI64::new(0),
                blocks: AtomicI64::new(0),
                made: AtomicU64::new(0),
            }
        }; SITES];
        static AT: [AtomicUsize; BLOCKS] = [const { AtomicUsize::new(0) }; BLOCKS];
        static OF: [AtomicU32; BLOCKS] = [const { AtomicU32::new(0) }; BLOCKS];
        pub(in super::super) static LOST: AtomicU64 = AtomicU64::new(0);
        pub(in super::super) static SITES_FULL: AtomicU64 = AtomicU64::new(0);

        fn slot_of(at: usize) -> usize {
            (at.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 43) & (BLOCKS - 1)
        }

        #[inline]
        pub(super) fn made(at: *mut u8, size: usize) {
            if size < LEAST.load(Relaxed) || !ON.load(Relaxed) {
                return;
            }
            made_cold(at as usize, size);
        }

        #[inline(never)]
        fn made_cold(at: usize, size: usize) {
            let mut frames = [std::ptr::null_mut(); FRAMES];
            let deep = if RATE.load(Relaxed) { RATE_FRAMES } else { FRAMES };
            // SAFETY: a buffer of FRAMES pointers, `deep` at most.
            let n = unsafe {
                windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(2, deep as u32, frames.as_mut_ptr(), std::ptr::null_mut())
            } as usize;
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for f in &frames[..n] {
                hash = (hash ^ *f as u64).wrapping_mul(0x0100_0000_01b3);
            }
            let hash = hash | 1;
            let mut site = SITES - 1;
            let mut i = (hash as usize) & (SITES - 1);
            for _ in 0..256 {
                let h = SITE[i].hash.load(Relaxed);
                if h == hash {
                    site = i;
                    break;
                }
                if h == 0 {
                    match SITE[i].hash.compare_exchange(0, hash, Relaxed, Relaxed) {
                        Ok(_) => {
                            for (k, f) in frames[..n].iter().enumerate() {
                                SITE[i].frames[k].store(*f as usize, Relaxed);
                            }
                            site = i;
                            break;
                        }
                        Err(now) if now == hash => {
                            site = i;
                            break;
                        }
                        Err(_) => {}
                    }
                }
                i = (i + 1) & (SITES - 1);
            }
            if site == SITES - 1 {
                SITES_FULL.fetch_add(1, Relaxed);
            }
            let s = &SITE[site];
            s.made.fetch_add(1, Relaxed);
            if RATE.load(Relaxed) {
                return;
            }
            s.live.fetch_add(size as i64, Relaxed);
            s.blocks.fetch_add(1, Relaxed);
            let mut b = slot_of(at);
            for _ in 0..4096 {
                let now = AT[b].load(Relaxed);
                if (now == 0 || now == GONE) && AT[b].compare_exchange(now, at, Relaxed, Relaxed).is_ok() {
                    OF[b].store(site as u32 + 1, Relaxed);
                    return;
                }
                b = (b + 1) & (BLOCKS - 1);
            }
            LOST.fetch_add(1, Relaxed);
            s.live.fetch_sub(size as i64, Relaxed);
            s.blocks.fetch_sub(1, Relaxed);
        }

        #[inline]
        pub(super) fn freed(at: *mut u8, size: usize) {
            if size < LEAST.load(Relaxed) || !ON.load(Relaxed) || RATE.load(Relaxed) {
                return;
            }
            freed_cold(at as usize, size);
        }

        #[inline(never)]
        fn freed_cold(at: usize, size: usize) {
            let mut b = slot_of(at);
            for _ in 0..4096 {
                let now = AT[b].load(Relaxed);
                if now == 0 {
                    return;
                }
                if now == at {
                    let site = OF[b].swap(0, Relaxed);
                    AT[b].store(GONE, Relaxed);
                    if site > 0 {
                        let s = &SITE[site as usize - 1];
                        s.live.fetch_sub(size as i64, Relaxed);
                        s.blocks.fetch_sub(1, Relaxed);
                    }
                    return;
                }
                b = (b + 1) & (BLOCKS - 1);
            }
        }

        /// Slots of the block table in use or once used (for the report).
        pub(in super::super) fn table_fill() -> [usize; 2] {
            let (mut used, mut gone) = (0, 0);
            for a in &AT {
                match a.load(Relaxed) {
                    0 => {}
                    GONE => gone += 1,
                    _ => used += 1,
                }
            }
            [used, gone]
        }
    }

    #[global_allocator]
    static HEAP: Counting = Counting;
}

/// With `LARP_MEM_STACKS`: the sites holding at least 1 MiB of our blocks,
/// largest first (`s<hash>` in MB, `_n` blocks, `_made` made since the
/// start), the 60 sites that made the most blocks since the report before,
/// and each site's frames once, the first time it is written, as
/// offsets in the executable (`x` before an address outside it).
#[cfg(not(feature = "diagnostics"))]
fn stacks(t: f64) {
    use counting::stacks::{FRAMES, LOST, ON, SITE, SITES_FULL};
    use std::sync::atomic::AtomicBool;
    if !ON.load(Relaxed) {
        return;
    }
    static SAID: [AtomicBool; counting::stacks::SITES] = [const { AtomicBool::new(false) }; counting::stacks::SITES];
    let (base, size) = exe_range();
    let mut sites: Vec<(i64, usize)> = SITE
        .iter()
        .enumerate()
        .filter(|(_, s)| s.hash.load(Relaxed) != 0 && s.live.load(Relaxed) >= 1 << 20)
        .map(|(i, s)| (s.live.load(Relaxed), i))
        .collect();
    sites.sort_by_key(|&(live, _)| std::cmp::Reverse(live));
    let used = SITE.iter().filter(|s| s.hash.load(Relaxed) != 0).count();
    let [blocks_used, blocks_gone] = counting::stacks::table_fill();
    let mut pairs = vec![
        pair("sites", used),
        pair("lost", LOST.load(Relaxed)),
        pair("sites_full", SITES_FULL.load(Relaxed)),
        pair("table_used", blocks_used),
        pair("table_gone", blocks_gone),
    ];
    for &(live, i) in &sites {
        let s = &SITE[i];
        let name = format!("s{:016x}", s.hash.load(Relaxed));
        pairs.push(pair(name.clone(), mbi(live)));
        pairs.push(pair(format!("{name}_n"), s.blocks.load(Relaxed)));
        pairs.push(pair(format!("{name}_made"), s.made.load(Relaxed)));
    }
    line(t, "stacks", &pairs);
    // The sites that made the most blocks since the report before, whatever they hold (what a
    // draw allocates and lets go is in no line above): blocks a second.
    static BEFORE: std::sync::Mutex<(f64, Vec<u64>)> = std::sync::Mutex::new((0.0, Vec::new()));
    let mut before = BEFORE.lock().unwrap_or_else(|e| e.into_inner());
    let made: Vec<u64> = SITE.iter().map(|s| s.made.load(Relaxed)).collect();
    let (seconds, last) = (t - before.0, std::mem::replace(&mut *before, (t, made.clone())).1);
    drop(before);
    let mut busy: Vec<(u64, usize)> = made.iter().zip(last).enumerate().map(|(i, (now, then))| (now - then, i)).filter(|&(n, _)| n > 0).collect();
    busy.sort_by_key(|&(n, _)| std::cmp::Reverse(n));
    let all: u64 = busy.iter().map(|&(n, _)| n).sum();
    busy.truncate(60);
    let rate = |n: u64| format!("{:.0}", n as f64 / seconds.max(0.001));
    // (the last site is also where the table puts what it has no room for)
    let mut pairs = vec![pair("all", rate(all)), pair("last_site_holds_the_rest", format!("s{:016x}", SITE[SITE.len() - 1].hash.load(Relaxed)))];
    pairs.extend(busy.iter().map(|&(n, i)| pair(format!("s{:016x}", SITE[i].hash.load(Relaxed)), rate(n))));
    line(t, "stacks made a second", &pairs);
    sites.extend(busy.iter().map(|&(n, i)| (n as i64, i)));
    for &(_, i) in &sites {
        if SAID[i].swap(true, Relaxed) {
            continue;
        }
        let s = &SITE[i];
        let frames: Vec<String> = (0..FRAMES)
            .map(|k| s.frames[k].load(Relaxed))
            .take_while(|&f| f != 0)
            .map(|f| if f >= base && f < base + size { format!("{:x}", f - base) } else { format!("x{f:x}") })
            .collect();
        tracing::info!("memory report: t={t:.0} stack s{:016x}: {}", s.hash.load(Relaxed), frames.join(","));
    }
}

/// The executable's image: its base and size.
#[cfg(not(feature = "diagnostics"))]
fn exe_range() -> (usize, usize) {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    // SAFETY: the executable's own handle, its headers read in place.
    unsafe {
        let base = GetModuleHandleW(std::ptr::null()) as usize;
        let pe = base + *((base + 0x3c) as *const u32) as usize;
        // The optional header's SizeOfImage: 24 bytes of signature and file
        // header, then 56 bytes in.
        let size = *((pe + 24 + 56) as *const u32) as usize;
        (base, size)
    }
}

/// Counts for the report: `(name, value)` pairs a module adds about its
/// tables. A helper for `mem_lens` functions.
pub(crate) fn push(out: &mut Vec<(&'static str, u64)>, name: &'static str, n: usize) {
    out.push((name, n as u64));
}
