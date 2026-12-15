//! One Mangrove at a time. A tester's RTX 5050 laptop ran two copies of the game at once (12-13: the
//! second started 5 s after the first and both ran for 100 s): Windows split the card's memory
//! between them (a budget of 3.2 GB each where one copy had 6.6 GB the day before), and both ran
//! at 10 fps with long stalls; their logs and saves wrote over each other. A launcher that seemed
//! slow to open was clicked twice.
//!
//! A start takes a name (a small named memory section in the session's `Local\` namespace, which
//! holds the process id of the one that took it, and goes when that process ends however it ends).
//! The launcher takes [`LAUNCHER`] for as long as it runs, the game [`GAME`]; a second start finds
//! the name taken, brings the running copy's window to the front and ends, before it opens or
//! rotates any log. A start handed over by another build (`MANGROVE_HANDED_OFF`) skips the
//! launcher's name (the build that handed over waits for it); a title that relaunched itself takes
//! the game's name after the old process is gone (`wait_for_previous`).

use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible, SW_RESTORE, SetForegroundWindow, ShowWindow};

/// Taken by the game (`run --execute`) while it runs.
pub const GAME: &str = "Mangrove-game";
/// Taken by the launcher (`mangrove.exe`, `play`) while it runs, the game it started included.
pub const LAUNCHER: &str = "Mangrove-launcher";

fn wide(name: &str) -> Vec<u16> {
    format!("Local\\{name}").encode_utf16().chain(Some(0)).collect()
}

/// The process id in a section, waiting a little while the one that made it has not written it
/// yet. 0: none written.
fn pid_in(section: HANDLE) -> u32 {
    for _ in 0..20 {
        // SAFETY: a section of 4 bytes or more, mapped for reading and unmapped here.
        let pid = unsafe {
            let view = MapViewOfFile(section, FILE_MAP_READ, 0, 0, 4);
            if view.Value.is_null() {
                return 0;
            }
            let pid = std::ptr::read_volatile(view.Value as *const u32);
            UnmapViewOfFile(view);
            pid
        };
        if pid != 0 {
            return pid;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    0
}

/// Takes `name` for this process until it ends. `None`: it is this process's now (or the system
/// would not make it: no guard then, as before). `Some(pid)`: another process has it (0 when that
/// one has not said its id yet).
pub fn take(name: &str) -> Option<u32> {
    let w = wide(name);
    // SAFETY: a page-file backed section of 4 bytes with a NUL-ended name; the handle is kept
    // open on purpose (the name lasts as long as this process).
    unsafe {
        let section = CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, 4, w.as_ptr());
        if section.is_null() {
            return None;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let pid = pid_in(section);
            windows_sys::Win32::Foundation::CloseHandle(section);
            if pid == GetCurrentProcessId() {
                return None;
            }
            return Some(pid);
        }
        let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 4);
        if !view.Value.is_null() {
            std::ptr::write_volatile(view.Value as *mut u32, GetCurrentProcessId());
            UnmapViewOfFile(view);
        }
    }
    None
}

/// The process that has `name`, without taking it. `Some(0)`: taken, its id not said yet.
pub fn holder(name: &str) -> Option<u32> {
    let w = wide(name);
    // SAFETY: opens an existing section by its NUL-ended name, read and closed here.
    unsafe {
        let section = OpenFileMappingW(FILE_MAP_READ, 0, w.as_ptr());
        if section.is_null() {
            return None;
        }
        let pid = pid_in(section);
        windows_sys::Win32::Foundation::CloseHandle(section);
        (pid != GetCurrentProcessId()).then_some(pid)
    }
}

/// Brings the visible top-level windows of `pid` to the front (restored when minimized). This
/// process was just started by the player, so Windows lets it hand the front over.
pub fn to_front(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let mut shown = false;
    for h in crate::ui_logic::game_window::windows_of(&[pid]) {
        // SAFETY: window handles from EnumWindows; a window gone in between makes the calls fail.
        unsafe {
            if IsWindowVisible(h) == 0 {
                continue;
            }
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_RESTORE);
            }
            shown |= SetForegroundWindow(h) != 0;
        }
    }
    shown
}

/// The launcher's check, before it opens or rotates any log: `true` when another copy of Mangrove
/// runs (its game or its launcher window was brought to the front) and this one should end.
pub fn launcher_should_end() -> bool {
    if crate::builds::handed_off() {
        return false;
    }
    // Settings' RESTART MANGROVE starts the new launcher a moment before the old one closes.
    if let Some(old) = std::env::var(RESTARTED_FROM).ok().and_then(|p| p.parse::<u32>().ok()) {
        wait_gone(old, 10_000);
    }
    if let Some(pid) = holder(GAME) {
        // The game first: the launcher that started it only waits for it.
        to_front(pid);
        return true;
    }
    if let Some(pid) = take(LAUNCHER) {
        to_front(pid);
        return true;
    }
    false
}

/// Set by Settings' RESTART MANGROVE on the launcher it starts: the process id of the one closing.
pub const RESTARTED_FROM: &str = "MANGROVE_RESTARTED_FROM";

/// Waits (at most `ms`) for process `pid` to end.
fn wait_gone(pid: u32, ms: u32) {
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    // SAFETY: a handle opened for waiting only, closed here.
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !h.is_null() {
            WaitForSingleObject(h, ms);
            windows_sys::Win32::Foundation::CloseHandle(h);
        }
    }
}

/// The game's check, after a relaunched title's old process is gone: `true` when another copy of
/// the game runs (its window was brought to the front) and this one should end.
pub fn game_should_end() -> bool {
    match take(GAME) {
        None => false,
        Some(pid) => {
            println!("once           another copy of the game is running (process {pid}): its window is brought to the front and this start ends; two copies split the card's memory between them");
            to_front(pid);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_taken_once_and_its_holder_is_this_process() {
        let name = format!("Mangrove-test-once-{}", std::process::id());
        assert_eq!(holder(&name), None, "nothing holds a fresh name");
        assert_eq!(take(&name), None, "the first take is ours");
        assert_eq!(take(&name), None, "taking it again in the same process is still ours");
        assert_eq!(holder(&name), None, "this process is not 'another' holder");
    }
}
