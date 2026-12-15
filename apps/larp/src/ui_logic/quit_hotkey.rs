// Ported from Ignition's QuitHotkey.cs, (c) 2026 zro, MIT License
//! QuitHotkey.cs: the quit hotkey and the hide-cursor hotkey. While the game runs, a key
//! combination (Alt+F4 unless changed) pressed in the game's window closes it the gentle way
//! (`WM_CLOSE`, as Stop does), so Mangrove writes the pipelines it compiled before it ends. Only
//! watched while the game runs, and only taken from the game's own window: the same keys elsewhere
//! do what they always do. Windows' own hotkeys (`RegisterHotKey`) are registered only while the
//! game's window is in front and given back the moment another window comes forward; keys another
//! program already has are reported once through `on_taken`.
//!
//! Key names are Mangrove's own (`larp_pc_icons::bindings::vk` / `key_name`), so the text kept in
//! options.ini reads the same as bindings.ini.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use larp_pc_icons::bindings;
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey};
use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetForegroundWindow, GetWindowThreadProcessId, MSG, PM_REMOVE, PeekMessageW, PostMessageW, WM_CLOSE, WM_HOTKEY};

pub const DEFAULT: &str = "Alt+F4";
pub const HIDE_CURSOR_DEFAULT: &str = "Ctrl+H";

/// A key with Control, Alt and Shift. `vk` 0 is "off".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hotkey {
    pub vk: u8,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Hotkey {
    pub fn off(&self) -> bool {
        self.vk == 0
    }
}

/// Whether a virtual key is a modifier (Ctrl, Alt, Shift, Windows keys), which cannot be the key.
pub fn is_modifier_key(vk: u8) -> bool {
    matches!(vk, 0x10 | 0x11 | 0x12 | 0xA0..=0xA5 | 0x5B | 0x5C)
}

/// "Alt+F4" as keys. Off (`vk` 0) for "off", empty text or nonsense.
pub fn parse(text: &str) -> Hotkey {
    let t = text.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("off") {
        return Hotkey::default();
    }
    let mut h = Hotkey::default();
    for part in t.split('+').map(str::trim) {
        if part.eq_ignore_ascii_case("ctrl") || part.eq_ignore_ascii_case("control") {
            h.ctrl = true;
        } else if part.eq_ignore_ascii_case("alt") {
            h.alt = true;
        } else if part.eq_ignore_ascii_case("shift") {
            h.shift = true;
        } else if let Some(v) = bindings::vk(part)
            && !is_modifier_key(v)
            && !bindings::is_mouse_button(v)
        {
            h.vk = v;
        } else {
            return Hotkey::default();
        }
    }
    if h.vk == 0 { Hotkey::default() } else { h }
}

/// Keys as options.ini keeps them and Settings shows them: "Alt+F4", "Ctrl+Shift+Q", or "off".
pub fn format(h: Hotkey) -> String {
    if h.vk == 0 {
        return "off".to_owned();
    }
    let mut s = String::new();
    if h.ctrl {
        s += "Ctrl+";
    }
    if h.alt {
        s += "Alt+";
    }
    if h.shift {
        s += "Shift+";
    }
    s + &bindings::key_name(h.vk)
}

fn mods(h: Hotkey) -> u32 {
    let mut m = MOD_NOREPEAT;
    if h.alt {
        m |= MOD_ALT;
    }
    if h.ctrl {
        m |= MOD_CONTROL;
    }
    if h.shift {
        m |= MOD_SHIFT;
    }
    m
}

/// Whether the window in front belongs to this process.
pub fn game_in_front(pid: u32) -> bool {
    // SAFETY: plain queries.
    unsafe {
        let mut p = 0u32;
        GetWindowThreadProcessId(GetForegroundWindow(), &mut p);
        p != 0 && p == pid
    }
}

/// The gentle close: `WM_CLOSE` to the process's top-level windows, as the close button does.
/// Returns how many windows were asked.
pub fn close_gently(pid: u32) -> usize {
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> i32 {
        // SAFETY: `l` is the pair set up by close_gently below.
        let (pid, n) = unsafe { &mut *(l as *mut (u32, usize)) };
        let mut p = 0u32;
        // SAFETY: a window handle from EnumWindows.
        unsafe {
            GetWindowThreadProcessId(h, &mut p);
            if p == *pid && windows_sys::Win32::UI::WindowsAndMessaging::GetWindow(h, windows_sys::Win32::UI::WindowsAndMessaging::GW_OWNER).is_null() {
                PostMessageW(h, WM_CLOSE, 0, 0);
                *n += 1;
            }
        }
        1
    }
    let mut state = (pid, 0usize);
    // SAFETY: `state` outlives the call.
    unsafe { EnumWindows(Some(each), &mut state as *mut _ as LPARAM) };
    state.1
}

pub type Action = Box<dyn Fn() + Send + Sync>;

/// Watches for each binding's keys while the game runs; its action runs (on the watcher's thread)
/// when they are pressed in the game's window and the game does not see them. Dropping it stops
/// the watch and gives the keys back.
pub struct Watch {
    stop: Arc<AtomicBool>,
}

impl Watch {
    /// `on_taken` is called once for each key another program already has.
    pub fn start(binds: Vec<(Hotkey, Action)>, game_pid: u32, on_taken: Option<Box<dyn Fn(Hotkey) + Send>>) -> Option<Watch> {
        let binds: Vec<(Hotkey, Action)> = binds.into_iter().filter(|(h, _)| !h.off()).collect();
        if binds.is_empty() {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let s = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("quit hotkey".into())
            .spawn(move || {
                let mut registered = false;
                let mut told: Vec<Hotkey> = Vec::new();
                while !s.load(Ordering::Relaxed) {
                    let front = game_in_front(game_pid);
                    if front && !registered {
                        for (i, (h, _)) in binds.iter().enumerate() {
                            // SAFETY: thread-level hotkey (no window), id unique per binding.
                            let ok = unsafe { RegisterHotKey(std::ptr::null_mut(), i as i32 + 1, mods(*h), h.vk as u32) };
                            if ok == 0 && !told.contains(h) {
                                told.push(*h);
                                if let Some(f) = &on_taken {
                                    f(*h);
                                }
                            }
                        }
                        registered = true;
                    } else if !front && registered {
                        unregister(binds.len());
                        registered = false;
                    }
                    // SAFETY: a zeroed MSG is a valid out value.
                    let mut m: MSG = unsafe { std::mem::zeroed() };
                    // SAFETY: only this thread's WM_HOTKEY messages.
                    while unsafe { PeekMessageW(&mut m, std::ptr::null_mut(), WM_HOTKEY, WM_HOTKEY, PM_REMOVE) } != 0 {
                        let i = m.wParam as usize;
                        if i >= 1 && i <= binds.len() && game_in_front(game_pid) {
                            (binds[i - 1].1)();
                        }
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                if registered {
                    unregister(binds.len());
                }
            })
            .ok()?;
        Some(Watch { stop })
    }
}

fn unregister(n: usize) {
    for i in 0..n {
        // SAFETY: the ids registered above.
        unsafe { UnregisterHotKey(std::ptr::null_mut(), i as i32 + 1) };
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

// ------------------------------------------------------------------ HiddenCursor

/// The hide-cursor hotkey: pressed in the game, the pointer is hidden while the game's window is in
/// front, and pressed again it shows. Windows' own pointers are swapped for a blank one (the game
/// is another process, so its pointer cannot be hidden any other way) and put back the moment
/// another window comes to the front, the game ends, or Mangrove starts after a crash left them blank.
pub mod hidden_cursor {
    use super::*;
    use std::sync::Mutex;
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateCursor, DestroyCursor, SPI_SETCURSORS, SetSystemCursor, SystemParametersInfoW};

    const KINDS: [u32; 16] = [32512, 32513, 32514, 32515, 32516, 32640, 32641, 32642, 32643, 32644, 32645, 32646, 32648, 32649, 32650, 32651];

    struct State {
        wanted: bool,
        blank: bool,
    }
    static STATE: Mutex<State> = Mutex::new(State { wanted: false, blank: false });

    /// Marks that Windows' pointers are blank, so a crash can be undone at the next start.
    fn marker() -> PathBuf {
        crate::ui_logic::home().join("cursor-hidden")
    }

    /// Toggles the wish; the follower ([`apply`]) does the rest.
    pub fn toggle(game_pid: u32) {
        if let Ok(mut s) = STATE.lock() {
            s.wanted = !s.wanted;
        }
        apply(game_pid);
    }

    /// Hides while wanted and the game is in front, shows otherwise. Call it every ~200 ms while the game runs.
    pub fn apply(game_pid: u32) {
        let wanted = STATE.lock().map(|s| s.wanted).unwrap_or(false);
        if wanted && game_in_front(game_pid) { hide() } else { show() }
    }

    /// The game ended: the wish goes and the pointers come back.
    pub fn stop() {
        if let Ok(mut s) = STATE.lock() {
            s.wanted = false;
        }
        show();
    }

    fn hide() {
        let Ok(mut s) = STATE.lock() else { return };
        if s.blank {
            return;
        }
        let _ = std::fs::create_dir_all(marker().parent().unwrap_or(&PathBuf::new()));
        let _ = std::fs::write(marker(), "");
        let and = [0xFFu8; 32 * 4];
        let xor = [0u8; 32 * 4];
        for kind in KINDS {
            // SAFETY: 32x32 monochrome masks of the sizes CreateCursor reads; SetSystemCursor takes the cursor over.
            unsafe {
                let c = CreateCursor(std::ptr::null_mut(), 0, 0, 32, 32, and.as_ptr().cast(), xor.as_ptr().cast());
                if !c.is_null() && SetSystemCursor(c, kind) == 0 {
                    DestroyCursor(c);
                }
            }
        }
        s.blank = true;
    }

    /// Puts Windows' own pointers back, if Mangrove blanked them (now, or before a crash).
    pub fn show() {
        let Ok(mut s) = STATE.lock() else { return };
        if !s.blank && !marker().is_file() {
            return;
        }
        // SAFETY: SPI_SETCURSORS reloads the user's scheme.
        unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, std::ptr::null_mut(), 0) };
        s.blank = false;
        let _ = std::fs::remove_file(marker());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_parse_and_format_round_trip() {
        let h = parse("Alt+F4");
        assert!(h.alt && !h.ctrl && !h.shift && h.vk != 0);
        assert_eq!(format(h), "Alt+F4");
        assert_eq!(format(parse("shift+ctrl+q")), "Ctrl+Shift+Q");
        assert_eq!(format(parse("Ctrl+5")), "Ctrl+5");
        for off in ["off", "", "  ", "Alt", "Alt+Alt", "Ctrl+Nonsense", "Ctrl+Shift"] {
            assert!(parse(off).off(), "{off}");
        }
        assert_eq!(format(Hotkey::default()), "off");
        assert_eq!(parse(DEFAULT), parse("alt + f4"));
        assert!(!parse(HIDE_CURSOR_DEFAULT).off());
    }

    #[test]
    fn a_watch_with_no_keys_does_not_start() {
        assert!(Watch::start(vec![(Hotkey::default(), Box::new(|| {}))], 1, None).is_none());
    }
}
