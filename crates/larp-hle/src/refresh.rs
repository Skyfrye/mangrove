//! The display's refresh rate, chosen in the menu ("Refresh rate",
//! `LARP_REFRESH_RATE`): the primary display's mode is changed for this run
//! alone (`CDS_FULLSCREEN`: Windows puts the desktop's own mode back when
//! the game ends), at the same size and colour depth. 0 is the desktop's
//! own rate. An asked rate the display does not list takes the nearest it
//! does.
//!
//! Why: on a display without G-SYNC / VRR active, each frame stays up a
//! whole number of refreshes. At 170 Hz a 38 fps game alternates 3, 4 and 5
//! refreshes a frame (judder in camera turns); at 120 Hz a 40 or 60 fps cap
//! shows every frame for the same 3 or 2 refreshes.

use std::sync::Mutex;

use windows_sys::Win32::Graphics::Gdi::{
    CDS_FULLSCREEN, ChangeDisplaySettingsExW, DEVMODEW, DISP_CHANGE_SUCCESSFUL, DM_BITSPERPEL, DM_DISPLAYFREQUENCY,
    DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS, ENUM_REGISTRY_SETTINGS, EnumDisplaySettingsW,
};

/// What was asked, the rate now set by us (None: the desktop's), and the
/// last failure.
struct State {
    asked: u32,
    set: Option<u32>,
    failed: Option<String>,
}

static STATE: Mutex<State> = Mutex::new(State { asked: 0, set: None, failed: None });

fn blank() -> DEVMODEW {
    // SAFETY: DEVMODEW is plain data; its size is set as the calls ask.
    let mut mode: DEVMODEW = unsafe { std::mem::zeroed() };
    mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
    mode
}

/// The primary display's mode by `which` (current, the registry's, or a
/// listed mode's index).
fn mode(which: u32) -> Option<DEVMODEW> {
    let mut m = blank();
    // SAFETY: a query of the primary display's mode into `m`.
    (unsafe { EnumDisplaySettingsW(std::ptr::null(), which, &mut m) } != 0).then_some(m)
}

/// The rates the primary display lists at `width` x `height` and `bits`.
fn rates(width: u32, height: u32, bits: u32) -> Vec<u32> {
    let mut out: Vec<u32> = (0..4096u32)
        .map_while(mode)
        .filter(|m| m.dmPelsWidth == width && m.dmPelsHeight == height && m.dmBitsPerPel == bits && m.dmDisplayFrequency > 1)
        .map(|m| m.dmDisplayFrequency)
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The rate of `list` nearest `hz` (the lower one of two as near).
fn nearest(list: &[u32], hz: u32) -> Option<u32> {
    list.iter().copied().min_by_key(|&r| (r.abs_diff(hz), r))
}

/// Puts the display at `hz` (0: the desktop's own rate) for this run.
pub fn ask(hz: u32) {
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    s.asked = hz;
    s.failed = None;
    if hz == 0 {
        if s.set.take().is_some() {
            // SAFETY: back to the registry's mode (the desktop's own).
            let r = unsafe { ChangeDisplaySettingsExW(std::ptr::null(), std::ptr::null(), std::ptr::null_mut(), 0, std::ptr::null()) };
            tracing::info!(result = r, "refresh rate: the desktop's own again");
        }
        return;
    }
    let Some(current) = mode(ENUM_CURRENT_SETTINGS) else {
        s.failed = Some("the display's mode could not be read".to_owned());
        return;
    };
    let list = rates(current.dmPelsWidth, current.dmPelsHeight, current.dmBitsPerPel);
    let Some(rate) = nearest(&list, hz) else {
        s.failed = Some(format!("the display lists no rate at {}x{}", current.dmPelsWidth, current.dmPelsHeight));
        return;
    };
    if rate == current.dmDisplayFrequency {
        s.set = Some(rate);
        tracing::info!(asked = hz, rate, listed = ?list, "refresh rate: the display already runs at it");
        return;
    }
    let mut m = current;
    m.dmDisplayFrequency = rate;
    m.dmFields = DM_DISPLAYFREQUENCY | DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL;
    // SAFETY: a mode of the primary display that it lists, for this
    // process alone (CDS_FULLSCREEN).
    let r = unsafe { ChangeDisplaySettingsExW(std::ptr::null(), &m, std::ptr::null_mut(), CDS_FULLSCREEN, std::ptr::null()) };
    if r == DISP_CHANGE_SUCCESSFUL {
        s.set = Some(rate);
        tracing::info!(asked = hz, rate, was = current.dmDisplayFrequency, listed = ?list, "refresh rate: the display set for this run");
    } else {
        s.failed = Some(format!("Windows refused {rate} Hz ({r})"));
        tracing::warn!(asked = hz, rate, result = r, listed = ?list, "refresh rate: the display's mode was not changed");
    }
}

/// A line for the menu: the rate the display runs at and what it lists.
pub fn status() -> String {
    let s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let now = mode(ENUM_CURRENT_SETTINGS);
    let desktop = mode(ENUM_REGISTRY_SETTINGS).map(|m| m.dmDisplayFrequency);
    let listed = now.map(|m| rates(m.dmPelsWidth, m.dmPelsHeight, m.dmBitsPerPel)).unwrap_or_default();
    let mut line = match now {
        Some(m) => format!("The display runs at {} Hz", m.dmDisplayFrequency),
        None => "The display's rate could not be read".to_owned(),
    };
    if let Some(d) = desktop {
        line.push_str(&format!(" (desktop: {d} Hz)"));
    }
    if !listed.is_empty() {
        let l: Vec<String> = listed.iter().map(u32::to_string).collect();
        line.push_str(&format!("; it lists {} Hz", l.join(", ")));
    }
    if let Some(why) = &s.failed {
        line.push_str(&format!("; not changed: {why}"));
    } else if s.asked != 0 && s.set.is_some_and(|r| r != s.asked) {
        line.push_str(&format!("; {} Hz asked, the nearest listed taken", s.asked));
    }
    line.push('.');
    line
}

#[cfg(test)]
mod tests {
    use super::nearest;

    #[test]
    fn nearest_rate() {
        let list = [60, 100, 120, 144, 165, 170];
        assert_eq!(nearest(&list, 120), Some(120));
        assert_eq!(nearest(&list, 240), Some(170));
        assert_eq!(nearest(&list, 75), Some(60));
        assert_eq!(nearest(&list, 110), Some(100));
        assert_eq!(nearest(&[], 60), None);
    }
}
