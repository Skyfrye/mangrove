// Ported from Ignition's GameWindow.cs, (c) 2026 zro, MIT License
//! GameWindow.cs: the game's window as Windows shows it. The game names its window after its
//! codename, "Americas". While the game runs this gives the window the game's name (keeping what
//! follows the codename: the engine adds its frame rate to the title it first read, and keeps
//! doing so), and unless the player keeps it, the frame rate part goes again as soon as it is there
//! ([`clean_title`]). Mangrove's exe carries the game's name and icon itself (`exe_identity`), so
//! the icon swap and the taskbar identity of the C# (for runtimes whose exe had none) are not
//! ported. Everything runs on a thread of its own until the game ends.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GW_OWNER, GetWindow, GetWindowTextW, GetWindowThreadProcessId, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTEXT};

use super::process_list;

pub const CODENAME: &str = "Americas";
pub const NAME: &str = "Grand Theft Auto VI";

/// The title with the game's name for its codename, keeping what follows. None when the title is
/// not the game's own window (the console and other windows are left as they are).
pub fn renamed(title: &str) -> Option<String> {
    title.strip_prefix(CODENAME).map(|rest| format!("{NAME}{rest}"))
}

/// The title without the frame rate the engine adds after it (" | ... 60 fps 16.7 ms/frame ..."). None
/// when there is nothing to take off or it is not the game's window.
pub fn clean_title(title: &str) -> Option<String> {
    if !title.starts_with(NAME) && !title.starts_with(CODENAME) {
        return None;
    }
    let low = title.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = low[from..].find(" | ") {
        let at = from + i;
        let tail = &low[at..];
        let hit = |w: &str| tail.match_indices(w).any(|(p, _)| {
            let before = tail[..p].chars().next_back();
            let after = tail[p + w.len()..].chars().next();
            !before.is_some_and(|c| c.is_alphanumeric() || c == '_') && !after.is_some_and(|c| c.is_alphanumeric() || c == '_')
        });
        if hit("fps") || hit("ms/frame") {
            return Some(title[..at].trim_end().to_owned());
        }
        from = at + 3;
    }
    None
}

/// The process and the ones it may run the game in: those started after it, from an exe in its
/// folder or below.
pub fn family(root: u32) -> Vec<u32> {
    let mut set = vec![root];
    let (Some(since), Some(exe)) = (process_list::start_time(root), process_list::exe_path(root)) else { return set };
    let Some(dir) = exe.parent() else { return set };
    let since = since.checked_sub(Duration::from_secs(1)).unwrap_or(SystemTime::UNIX_EPOCH);
    for pid in process_list::started_since(since, None) {
        if pid != root && process_list::exe_path(pid).is_some_and(|p| starts_in(&p, dir)) {
            set.push(pid);
        }
    }
    set
}

fn starts_in(p: &Path, dir: &Path) -> bool {
    p.to_string_lossy().to_ascii_lowercase().starts_with(&dir.to_string_lossy().to_ascii_lowercase())
}

struct Found<'a> {
    pids: &'a [u32],
    out: Vec<HWND>,
}

/// The top-level windows of these processes.
pub fn windows_of(pids: &[u32]) -> Vec<HWND> {
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> i32 {
        // SAFETY: `l` is the Found set up below.
        let f = unsafe { &mut *(l as *mut Found) };
        let mut pid = 0u32;
        // SAFETY: a window handle from EnumWindows.
        unsafe {
            GetWindowThreadProcessId(h, &mut pid);
            if f.pids.contains(&pid) && GetWindow(h, GW_OWNER).is_null() {
                f.out.push(h);
            }
        }
        1
    }
    let mut f = Found { pids, out: Vec::new() };
    // SAFETY: `f` outlives the call.
    unsafe { EnumWindows(Some(each), &mut f as *mut _ as LPARAM) };
    f.out
}

fn text_of(h: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: the buffer's length is passed.
    let n = unsafe { GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn set_text(h: HWND, text: &str) {
    let w: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let mut r = 0usize;
    // SAFETY: a NUL-ended wide string; the timeout keeps a hung window from holding us.
    unsafe { SendMessageTimeoutW(h, WM_SETTEXT, 0, w.as_ptr() as LPARAM, SMTO_ABORTIFHUNG, 250, &mut r) };
}

fn alive(pid: u32) -> bool {
    process_list::exe_path(pid).is_some()
}

pub struct Watch {
    stop: Arc<AtomicBool>,
    /// Whether the frame rate the engine writes after the title stays there.
    pub show_title_stats: Arc<AtomicBool>,
}

impl Watch {
    /// Watches the windows of the game and of the processes it starts until it ends. `log` is
    /// called once when a window was renamed.
    pub fn start(game_pid: u32, show_title_stats: bool, log: Option<Box<dyn Fn(String) + Send>>) -> Watch {
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(AtomicBool::new(show_title_stats));
        let (s, st) = (Arc::clone(&stop), Arc::clone(&stats));
        let _ = std::thread::Builder::new().name("game window".into()).spawn(move || {
            let began = Instant::now();
            let mut said = false;
            let mut pids = family(game_pid);
            let mut read = Instant::now();
            while !s.load(Ordering::Relaxed) && alive(game_pid) {
                if read.elapsed() >= Duration::from_secs(2) {
                    pids = family(game_pid);
                    read = Instant::now();
                }
                for h in windows_of(&pids) {
                    let title = text_of(h);
                    if let Some(n) = renamed(&title) {
                        set_text(h, &n);
                        if !said {
                            said = true;
                            if let Some(l) = &log {
                                l(format!("game window: \"{title}\" shown as {NAME}"));
                            }
                        }
                    } else if !st.load(Ordering::Relaxed)
                        && let Some(c) = clean_title(&title)
                    {
                        set_text(h, &c);
                    }
                }
                // quickly at first, so the name is in before the engine first reads the title
                std::thread::sleep(Duration::from_millis(if began.elapsed() < Duration::from_secs(90) { 100 } else { 1000 }));
            }
        });
        Watch { stop, show_title_stats: stats }
    }

    pub fn set_show_title_stats(&self, on: bool) {
        self.show_title_stats.store(on, Ordering::Relaxed);
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_codename_becomes_the_game_name_and_the_stats_go() {
        assert_eq!(renamed("Americas | 60 fps").as_deref(), Some("Grand Theft Auto VI | 60 fps"));
        assert_eq!(renamed("Mangrove console"), None);
        assert_eq!(clean_title("Grand Theft Auto VI | mangrove 60 fps 16.7 ms/frame").as_deref(), Some("Grand Theft Auto VI"));
        assert_eq!(clean_title("Americas | 12 ms/frame").as_deref(), Some("Americas"));
        assert_eq!(clean_title("Grand Theft Auto VI"), None);
        assert_eq!(clean_title("Grand Theft Auto VI | a coffee shop"), None);
        assert_eq!(clean_title("Other | 60 fps"), None);
    }

    #[test]
    fn this_process_has_a_family_of_itself() {
        let me = std::process::id();
        assert!(family(me).contains(&me));
    }
}
