//! The graphics driver's shader cache files, mapped into the process, kept
//! out of its working set.
//!
//! NVIDIA's driver maps its disk cache of compiled shaders
//! (`%LOCALAPPDATA%\NVIDIA\DXCache\*.nvph`) whole into the process, and the
//! pages it has read stay in the process's working set: in one run at 1440p,
//! views of 8 and 2 GB with 6.9 GB of them in memory, of a working set of
//! 17.5 GB, while the PC had under 1 GB available and paged the layer's own
//! memory out (hundreds of reads from disk a second). They are pages of a
//! file, shared, so a task manager's private column never shows them.
//!
//! The driver reads its whole cache file in at the start (5 of the 8 GB in
//! the first two minutes, stale entries of earlier shader builds included)
//! and afterwards only the entries of the pipelines it makes. So each view
//! is taken out of the working set once, at the first look that finds it,
//! and never again: what the start-up read and nothing used since leaves,
//! and every page the driver reads after that stays where it is. A thread of
//! its own looks every [`every`] seconds for the whole run: the driver maps
//! one of its files only once loading is under way, and a tester's (12-07,
//! RTX 5050 8 GB) mapped another 3.6-4.3 GB 8-18 minutes into the world, at
//! its first slow pipeline creation there, after the five looks this thread
//! used to make had ended (PC in use 31.1 of 32 GB).
//! `VirtualUnlock` on memory that is not locked takes the pages out. They are
//! clean pages of a file, never in the page file: they go to the standby
//! list, still in memory and counted as available, and one read again is a
//! soft fault (or a read of the cache file, if the system has reused it).
//! Pieces of [`PIECE`] bytes with a pause between keep page faults of other
//! threads from waiting on the working set's lock for long.
//!
//! `LARP_DRIVER_CACHE_TRIM`: seconds between looks, 0 for none (default
//! [`DEFAULT_EVERY`]).
//! `LARP_DRIVER_CACHE_RETRIM_MB`: when an already-seen DXCache view faults at
//! least this many MiB back into the process working set (e.g. NVIDIA faulting
//! 3.6–4.3 GB into an earlier-mapped `.nvph` view minutes into gameplay), trim
//! it again; 0 restores the old trim-once behavior (default
//! [`DEFAULT_RETRIM_MB`]).
//!
//! This matters more where the driver profile step (`LARP_NV_PROFILE=1`,
//! `crate::nvprofile`; earlier builds by default) raised the driver's
//! shader cache limit to 100 GB: the cache file, and so its mapped views,
//! can grow past 16 GB.
//!
//! `LARP_DRIVER_CACHE_OPEN=1` ([`open_ahead`]): the driver opens that file only at the first
//! pipeline it has to compile or look up itself, and reads it whole behind a lock every other
//! compile waits for. In a session whose pipelines all came from our own blobs that is the
//! first new one in the world: an RTX 5050 laptop (build 66, 12-22) mapped 4,096 MB there and
//! read 3.3 GB of them, 13 pipelines waited over 4 s and two frames took 2 s each. With the
//! switch a program of ours, new in every run, asks for it as soon as the device is made, on a
//! thread of its own, and the file's pages then leave the working set at once.
//!
//! From DelusionFix 0c140ef (`drivercache.rs`, DelusionalWizard), with
//! sampled working-set re-trimming for late-faulted views.

use std::time::Duration;

const DEFAULT_EVERY: u64 = 60;
const DEFAULT_RETRIM_MB: u64 = 256;
const PIECE: usize = 64 << 20;
const PAGE: usize = 4096;
/// Upper bound on pages sampled per view by [`sampled_resident_bytes`]:
/// 8192 entries = 128 KiB buffer, ~1 MiB stride on an 8 GiB view (< 1 ms).
const MAX_RESIDENT_SAMPLES: usize = 8192;

/// Seconds between looks, 0 for none.
fn every() -> u64 {
    std::env::var("LARP_DRIVER_CACHE_TRIM")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_EVERY)
}

/// Resident-bytes threshold for re-trimming an already-seen DXCache view
/// (`LARP_DRIVER_CACHE_RETRIM_MB`, default 256 MiB; `0` disables re-trim).
fn retrim_min_bytes() -> Option<u64> {
    parse_retrim_min_bytes(std::env::var("LARP_DRIVER_CACHE_RETRIM_MB").ok().as_deref())
}

fn parse_retrim_min_bytes(value: Option<&str>) -> Option<u64> {
    let mb = match value {
        Some(v) => v.trim().parse::<u64>().unwrap_or(DEFAULT_RETRIM_MB),
        None => DEFAULT_RETRIM_MB,
    };
    (mb > 0).then(|| mb.saturating_mul(1 << 20))
}

/// Whether a mapped file is the driver's shader cache, by its path as the
/// system gives it (`\Device\HarddiskVolume3\Users\...\NVIDIA\DXCache\x.nvph`).
fn is_driver_cache(path: &str) -> bool {
    path.to_ascii_lowercase().contains("\\nvidia\\dxcache\\")
}

/// `LARP_DRIVER_CACHE_OPEN=1` (off by default): see the module's words.
fn open_ahead_from(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// A program no run made before, so that no cache answers for it ahead of the driver's file.
fn new_program(salt: u64) -> String {
    format!(
        "RWByteAddressBuffer o : register(u0);\n[numthreads(8, 1, 1)]\nvoid main(uint3 i : SV_DispatchThreadID) {{ \
         o.Store(i.x * 4, i.x * {}u + {}u); }}\n",
        salt as u32 | 1,
        (salt >> 32) as u32 | 1,
    )
}

/// Has the driver open and read its cache file now, on the calling thread: a compute pipeline of
/// [`new_program`] is made and dropped.
fn open_now(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> windows::core::Result<()> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_ROOT_PARAMETER_TYPE_UAV, D3D12_SHADER_BYTECODE, ID3D12PipelineState,
    };
    let salt = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
    let code = crate::host::compile(&new_program(salt), windows::core::s!("main"), windows::core::s!("cs_5_1"))?;
    let root = crate::host::root_signature_from_params(
        device,
        &[crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0)],
    )?;
    // SAFETY: the bytes and the signature outlive the call.
    unsafe {
        let _made: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        })?;
    }
    Ok(())
}

/// Starts [`open_now`] once on a thread of its own, when asked for (`LARP_DRIVER_CACHE_OPEN=1`).
pub(crate) fn open_ahead(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        if !open_ahead_from(std::env::var("LARP_DRIVER_CACHE_OPEN").ok().as_deref()) {
            return;
        }
        let device = device.clone();
        let _ = std::thread::Builder::new().name("larp driver cache open".into()).spawn(move || {
            let mb = |v: &[(usize, usize)]| v.iter().map(|v| v.1 as u64).sum::<u64>() >> 20;
            let (views, before) = (find(), working_set());
            let began = std::time::Instant::now();
            let made = open_now(&device);
            let ms = began.elapsed().as_millis() as u64;
            let (opened, after) = (find(), working_set());
            if every() != 0 && mb(&opened) > mb(&views) {
                for &(base, len) in &opened {
                    take_out(base, len, Duration::from_millis(2));
                }
            }
            tracing::info!(
                ms,
                made = made.is_ok(),
                "driver shader cache: opened ahead of the first pipeline the driver must make itself \
                 (LARP_DRIVER_CACHE_OPEN=1): its files mapped {} -> {} MB, the working set {} -> {} MB, then {} MB",
                mb(&views),
                mb(&opened),
                before >> 20,
                after >> 20,
                working_set() >> 20,
            );
        });
    });
}

/// Starts the thread once (the frame line's second calls this).
pub(crate) fn second() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let every = every();
        if every == 0 {
            tracing::info!(
                "driver shader cache: left in the working set (LARP_DRIVER_CACHE_TRIM=0)"
            );
            return;
        }
        let retrim_min = retrim_min_bytes();
        let _ = std::thread::Builder::new()
            .name("larp driver cache trim".into())
            .spawn(move || run(every, retrim_min));
    });
}

fn run(every: u64, retrim_min: Option<u64>) {
    let mut done: Vec<(usize, usize)> = Vec::new();
    loop {
        std::thread::sleep(Duration::from_secs(every));
        let found = find();
        // Drop entries for unmapped views so a later view mapped at the same
        // base address is treated as fresh.
        done.retain(|&(base, _)| found.iter().any(|&(b, _)| b == base));
        let (views, retrimmed, resident_est) =
            select_to_trim(&found, &done, retrim_min, sampled_resident_bytes);
        if views.is_empty() {
            continue;
        }
        let before = working_set();
        for &(base, len) in &views {
            take_out(base, len, Duration::from_millis(2));
        }
        let after = working_set();
        for &(base, len) in &views {
            if let Some(slot) = done.iter_mut().find(|(b, _)| *b == base) {
                slot.1 = len;
            } else {
                done.push((base, len));
            }
        }
        let mb = |b: u64| b >> 20;
        tracing::info!(
            "driver shader cache: {} views of {} MB taken out of the working set ({} re-trimmed, ~{} MB resident); the working set {} -> {} MB",
            views.len(),
            mb(views.iter().map(|v| v.1 as u64).sum()),
            retrimmed,
            mb(resident_est),
            mb(before),
            mb(after),
        );
    }
}

/// Picks views from `found` that should be trimmed: any view not yet in `done`,
/// any view whose mapped length grew, or (when `retrim_min` is `Some`) any
/// already-seen view whose estimated resident bytes meet or exceed `retrim_min`.
/// Returns `(selected_views, retrimmed_count, total_estimated_resident_bytes)`.
fn select_to_trim(
    found: &[(usize, usize)],
    done: &[(usize, usize)],
    retrim_min: Option<u64>,
    mut resident_fn: impl FnMut(usize, usize) -> Option<u64>,
) -> (Vec<(usize, usize)>, usize, u64) {
    let mut out = Vec::new();
    let mut retrimmed = 0usize;
    let mut resident_total = 0u64;
    for &(base, len) in found {
        match done.iter().find(|&&(b, _)| b == base) {
            None => out.push((base, len)),
            Some(&(_, prev_len)) if len > prev_len => out.push((base, len)),
            Some(_) => {
                if let Some(min_bytes) = retrim_min
                    && let Some(est) = resident_fn(base, len)
                    && est >= min_bytes
                {
                    out.push((base, len));
                    retrimmed += 1;
                    resident_total = resident_total.saturating_add(est);
                }
            }
        }
    }
    (out, retrimmed, resident_total)
}

/// Estimates how many bytes of `[base, base + len)` are currently resident in
/// the process working set by querying up to [`MAX_RESIDENT_SAMPLES`] evenly
/// spaced 4 KiB pages via `K32QueryWorkingSetEx`.
fn sampled_resident_bytes(base: usize, len: usize) -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let pages = len / PAGE;
    if pages == 0 {
        return Some(0);
    }
    let stride_pages = (pages / MAX_RESIDENT_SAMPLES).max(1);
    let sample_count = pages.div_ceil(stride_pages);
    let mut q: Vec<[usize; 2]> = (0..sample_count)
        .map(|i| [base + i * stride_pages * PAGE, 0])
        .collect();
    // SAFETY: our own process; `q` holds `sample_count` PSAPI_WORKING_SET_EX_INFORMATION
    // entries (each two pointer-sized words: VirtualAddress + VirtualAttributes).
    let ok = unsafe {
        K32QueryWorkingSetEx(
            GetCurrentProcess(),
            q.as_mut_ptr().cast(),
            std::mem::size_of_val(q.as_slice()) as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    let valid = q.iter().filter(|e| e[1] & 1 != 0).count() as u64;
    let est = valid
        .saturating_mul(stride_pages as u64)
        .saturating_mul(PAGE as u64);
    Some(est.min(len as u64))
}

/// The views of the driver's shader cache in the process: base and length.
fn find() -> Vec<(usize, usize)> {
    use windows_sys::Win32::System::Memory::{MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery};
    use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut views = Vec::new();
    let mut at = 0usize;
    let mut name = [0u16; 1024];
    loop {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        let base = m.BaseAddress as usize;
        // One entry per view: its first region (a view's regions share its allocation base).
        if m.Type == MEM_MAPPED && m.AllocationBase as usize == base {
            // SAFETY: our own process; `name` holds that many characters.
            let n = unsafe {
                K32GetMappedFileNameW(
                    GetCurrentProcess(),
                    base as *const _,
                    name.as_mut_ptr(),
                    name.len() as u32,
                )
            };
            if n > 0 && is_driver_cache(&String::from_utf16_lossy(&name[..n as usize])) {
                views.push((base, view_len(base)));
            }
        }
        match base.checked_add(m.RegionSize) {
            Some(next) if next > at => at = next,
            _ => break,
        }
    }
    views
}

/// The length of the view at `base`: its regions while they share it as
/// their allocation base.
fn view_len(base: usize) -> usize {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut at = base;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0
            || m.AllocationBase as usize != base
        {
            return at - base;
        }
        at = m.BaseAddress as usize + m.RegionSize;
    }
}

/// Takes `[base, base + len)` out of the working set, [`PIECE`] bytes at a
/// time with `pause` between.
fn take_out(base: usize, len: usize, pause: Duration) {
    use windows_sys::Win32::System::Memory::VirtualUnlock;
    let mut at = base;
    while at < base + len {
        let n = PIECE.min(base + len - at);
        // SAFETY: a view of the process's own; on memory that is not locked the call
        // fails with ERROR_NOT_LOCKED and has taken the pages out of the working set.
        unsafe { VirtualUnlock(at as *const _, n) };
        at += n;
        std::thread::sleep(pause);
    }
}

/// The process's working set in bytes.
fn working_set() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.WorkingSetSize as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_new_grown_and_refaulted_views() {
        let found = vec![(0x1000_0000, 8 << 30), (0x9000_0000, 2 << 30)];
        // First pass: both views are new.
        let (sel, retrims, _) = select_to_trim(&found, &[], Some(256 << 20), |_, _| Some(0));
        assert_eq!(sel, found);
        assert_eq!(retrims, 0);

        // Already trimmed and low resident bytes: skipped.
        let done = found.clone();
        let (sel, retrims, _) = select_to_trim(&found, &done, Some(256 << 20), |_, _| Some(64 << 20));
        assert!(sel.is_empty());
        assert_eq!(retrims, 0);

        // One view faults >= 256 MiB back into RAM (the tester's 3.6-4.3 GB late fault): re-trimmed.
        let (sel, retrims, est) = select_to_trim(&found, &done, Some(256 << 20), |base, _| {
            Some(if base == 0x1000_0000 { 3600 << 20 } else { 0 })
        });
        assert_eq!(sel, vec![(0x1000_0000, 8 << 30)]);
        assert_eq!(retrims, 1);
        assert_eq!(est, 3600 << 20);

        // Re-trim disabled (LARP_DRIVER_CACHE_RETRIM_MB=0): ignored even when resident is huge.
        let (sel, retrims, _) = select_to_trim(&found, &done, None, |_, _| Some(4000 << 20));
        assert!(sel.is_empty());
        assert_eq!(retrims, 0);

        // View whose mapped length grew is always trimmed even with re-trim disabled.
        let grown = vec![(0x1000_0000, 10 << 30), (0x9000_0000, 2 << 30)];
        let (sel, retrims, _) = select_to_trim(&grown, &done, None, |_, _| Some(0));
        assert_eq!(sel, vec![(0x1000_0000, 10 << 30)]);
        assert_eq!(retrims, 0);

        assert_eq!(parse_retrim_min_bytes(None), Some(256 << 20));
        assert_eq!(parse_retrim_min_bytes(Some("0")), None);
        assert_eq!(parse_retrim_min_bytes(Some("512")), Some(512 << 20));
    }

    #[test]
    fn opens_ahead_only_when_asked_with_a_program_of_its_own_each_time() {
        for (v, on) in [(None, false), (Some("0"), false), (Some(" 1 "), true), (Some("yes"), false)] {
            assert_eq!(open_ahead_from(v), on, "{v:?}");
        }
        assert_ne!(new_program(5 << 32 | 8), new_program(5 << 32 | 10));
        assert_ne!(new_program(5 << 33 | 8), new_program(7 << 33 | 8));
        // It compiles.
        for salt in [0, 1, u64::MAX] {
            assert!(crate::host::compile(&new_program(salt), windows::core::s!("main"), windows::core::s!("cs_5_1")).is_ok());
        }
    }

    #[test]
    fn names_the_driver_cache() {
        assert!(is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\NVIDIA\DXCache\408da91c99a368bd.nvph"
        ));
        assert!(is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\NVIDIA\DxCache\0002a91c.nvph"
        ));
        assert!(!is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\D3DSCache\31ef\a.dxcache-shm"
        ));
        assert!(!is_driver_cache(
            r"\Device\HarddiskVolume3\Windows\System32\locale.nls"
        ));
    }

    /// A touched view of a section is in the working set, and out of it
    /// after `take_out`; its bytes stay readable.
    #[test]
    fn takes_a_view_out_of_the_working_set() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            PAGE_READWRITE, UnmapViewOfFile,
        };
        use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const LEN: usize = 8 << 20;
        let resident = |base: usize| {
            let mut q: Vec<[usize; 2]> = (0..LEN / 4096).map(|i| [base + i * 4096, 0]).collect();
            // SAFETY: our own process; `q` holds that many entries of two words.
            assert!(
                unsafe {
                    K32QueryWorkingSetEx(
                        GetCurrentProcess(),
                        q.as_mut_ptr().cast(),
                        (q.len() * 16) as u32,
                    )
                } != 0
            );
            q.iter().filter(|e| e[1] & 1 != 0).count()
        };
        // SAFETY: a section of ours, mapped, written, read and unmapped here.
        unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                LEN as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, LEN).Value as *mut u8;
            assert!(!view.is_null());
            for i in (0..LEN).step_by(4096) {
                view.add(i).write(i as u8 | 1);
            }
            let base = view as usize;
            assert_eq!(resident(base), LEN / 4096);
            assert_eq!(sampled_resident_bytes(base, LEN), Some(LEN as u64));
            assert_eq!(view_len(base), LEN);
            take_out(base, LEN, Duration::ZERO);
            assert!(
                resident(base) < LEN / 4096 / 8,
                "{} pages still in the working set",
                resident(base)
            );
            assert!(
                sampled_resident_bytes(base, LEN).unwrap_or(u64::MAX) < (LEN as u64) / 8,
                "sampled_resident_bytes stayed high after take_out"
            );
            assert!(
                (0..LEN)
                    .step_by(4096)
                    .all(|i| view.add(i).read() == i as u8 | 1)
            );
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.cast() });
            CloseHandle(section);
        }
    }
}
