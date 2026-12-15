// Ported from Ignition's MouseLock.cs, (c) 2026 zro, MIT License
//! MouseLock.cs: once the pointer is over the game's picture while the game's window is in front (a
//! click into the game), it stays inside that picture, so it cannot slip onto another screen or out
//! of a window the game draws in. Another window in front (Alt+Tab, the Windows key), the game
//! minimized or ended, or Mangrove closing lets it go. options.ini's `mouse_lock` (on unless set to
//! 0) turns it off. Mangrove's game process also captures the mouse itself for first person and
//! mouse look (`larp_hle::mouselook::set_captured`); this follower is for the launcher side and
//! uses plain `ClipCursor`, as Ignition did.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::WindowsAndMessaging::{ClipCursor, GetClientRect, GetClipCursor, GetCursorPos, GetForegroundWindow, IsIconic};

use super::quit_hotkey::game_in_front;

/// Whether options.ini asks for the lock (on unless `mouse_lock = 0`).
pub fn wanted(options_value: Option<&str>) -> bool {
    !matches!(options_value.map(str::trim), Some("0" | "off" | "no" | "false"))
}

pub struct MouseLock {
    stop: Arc<AtomicBool>,
    /// Whether the lock is wanted; off lets the pointer go at the next tick.
    pub enabled: Arc<AtomicBool>,
}

impl MouseLock {
    /// Follows the game's window while it runs (a tick each 100 ms).
    pub fn start(game_pid: u32, enabled: bool) -> MouseLock {
        let stop = Arc::new(AtomicBool::new(false));
        let on = Arc::new(AtomicBool::new(enabled));
        let (s, e) = (Arc::clone(&stop), Arc::clone(&on));
        let _ = std::thread::Builder::new().name("mouse lock".into()).spawn(move || {
            let mut clipped = false;
            while !s.load(Ordering::Relaxed) {
                clipped = apply(game_pid, e.load(Ordering::Relaxed), clipped);
                std::thread::sleep(Duration::from_millis(100));
            }
            release(clipped);
        });
        MouseLock { stop, enabled: on }
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
    }
}

impl Drop for MouseLock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The picture's rectangle on screen: the front window's client area, or None when it cannot be used.
fn want_rect() -> Option<RECT> {
    // SAFETY: plain window queries with out values.
    unsafe {
        let w = GetForegroundWindow();
        let mut r: RECT = std::mem::zeroed();
        if IsIconic(w) != 0 || GetClientRect(w, &mut r) == 0 || r.right <= 0 || r.bottom <= 0 {
            return None;
        }
        let mut corner = POINT { x: 0, y: 0 };
        if ClientToScreen(w, &mut corner) == 0 {
            return None;
        }
        Some(RECT { left: corner.x, top: corner.y, right: corner.x + r.right, bottom: corner.y + r.bottom })
    }
}

fn same(a: &RECT, b: &RECT) -> bool {
    (a.left, a.top, a.right, a.bottom) == (b.left, b.top, b.right, b.bottom)
}

fn apply(pid: u32, enabled: bool, clipped: bool) -> bool {
    if !enabled || !game_in_front(pid) {
        release(clipped);
        return false;
    }
    let Some(want) = want_rect() else {
        release(clipped);
        return false;
    };
    // SAFETY: out values only.
    unsafe {
        if !clipped {
            // only once the pointer is over the picture: a click on the title bar leaves it free to move the window
            let mut p = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut p) == 0 || p.x < want.left || p.x >= want.right || p.y < want.top || p.y >= want.bottom {
                return false;
            }
        }
        // again when the window moved or changed size, or something else let the pointer go
        let mut now: RECT = std::mem::zeroed();
        if !clipped || GetClipCursor(&mut now) == 0 || !same(&now, &want) {
            return ClipCursor(&want) != 0;
        }
    }
    true
}

fn release(clipped: bool) {
    if clipped {
        // SAFETY: null releases the clip.
        unsafe { ClipCursor(std::ptr::null()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_option_is_on_unless_set_to_zero() {
        assert!(wanted(None) && wanted(Some("1")) && wanted(Some("")));
        assert!(!wanted(Some("0")) && !wanted(Some(" off ")));
    }

    #[test]
    fn no_game_in_front_clips_nothing() {
        // Process id 0 is never in front.
        assert!(!apply(0, true, false));
    }
}
