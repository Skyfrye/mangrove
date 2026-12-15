// Ported from Ignition's ProcessList.cs, (c) 2026 zro, MIT License
//! ProcessList.cs: the processes that started after a given time, and a process's program.
//! Ignition used .NET's `Process` class because a lower-level listing made Windows Defender flag
//! its program; here `EnumProcesses` and `GetProcessTimes` (the documented calls, no snapshot of
//! parents and no WMI) do the same.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
use windows_sys::Win32::System::ProcessStatus::EnumProcesses;
use windows_sys::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};

/// Seconds from 1601 (FILETIME's start) to 1970.
const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;

fn filetime_to_system(ft: &FILETIME) -> SystemTime {
    let t = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    UNIX_EPOCH + Duration::from_nanos(t.saturating_sub(EPOCH_DIFF_100NS).saturating_mul(100))
}

fn pids() -> Vec<u32> {
    let mut buf = vec![0u32; 4096];
    let mut bytes = 0u32;
    // SAFETY: the buffer is as long as it is told.
    let ok = unsafe { EnumProcesses(buf.as_mut_ptr(), (buf.len() * 4) as u32, &mut bytes) };
    if ok == 0 {
        return Vec::new();
    }
    buf.truncate(bytes as usize / 4);
    buf
}

/// The full path of a process's program, or None when Windows will not say (another user's
/// process, or one that ended).
pub fn exe_path(pid: u32) -> Option<PathBuf> {
    // SAFETY: a query-only handle, closed; the buffer is as long as it is told.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        (ok != 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

/// When a process started, or None.
pub fn start_time(pid: u32) -> Option<SystemTime> {
    // SAFETY: as in `exe_path`.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut a, mut b, mut c) = (zero, zero, zero, zero);
        let ok = GetProcessTimes(h, &mut created, &mut a, &mut b, &mut c);
        CloseHandle(h);
        (ok != 0).then(|| filetime_to_system(&created))
    }
}

/// The ids of the processes (named `exe_name`, "powershell.exe", or every process when None) that
/// started at or after `since` and still run.
pub fn started_since(since: SystemTime, exe_name: Option<&str>) -> Vec<u32> {
    pids()
        .into_iter()
        .filter(|&pid| pid != 0)
        .filter(|&pid| start_time(pid).is_some_and(|t| t >= since))
        .filter(|&pid| match exe_name {
            None => true,
            Some(n) => exe_path(pid).and_then(|p| p.file_name().map(|f| f.to_string_lossy().eq_ignore_ascii_case(n))).unwrap_or(false),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_found_by_its_start_and_its_program() {
        let me = std::process::id();
        let exe = exe_path(me).expect("own path");
        assert_eq!(std::fs::canonicalize(&exe).unwrap(), std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap());
        let started = start_time(me).expect("own start");
        assert!(started <= SystemTime::now());
        let name = exe.file_name().unwrap().to_string_lossy().into_owned();
        assert!(started_since(started - Duration::from_secs(1), Some(&name)).contains(&me));
        assert!(!started_since(SystemTime::now() + Duration::from_secs(3600), None).contains(&me));
    }
}
