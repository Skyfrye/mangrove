//! `LARP_PAD_KEEPS_DISPLAY=1` (off by default): playing with a controller keeps the display on.
//!
//! Windows turns the display off after its timeout without a key or the mouse; it is not seen to
//! count a controller, and we start SDL for its gamepads only, which leaves the display's timer
//! alone. The title asks for the display itself only at times (`display.rs`, its deferrals). A
//! display that goes off or on also holds the game up: a frame of 154 ms came 5 s before Windows
//! logged one going off in a run with no key pressed (so-day 12-22), and frames of 300 ms and
//! more within half a second of the three that came on during a run.
//!
//! So while the title's window is in front, a button, a trigger or a stick pushed past half way
//! holds a power request for the display, until [`HOLD`] after the last one.

use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// How long after the pad's last use the display is still asked for.
const HOLD: Duration = Duration::from_secs(300);
/// How often the window in front is looked at and the request changed.
const LOOK: Duration = Duration::from_secs(1);

/// When to ask for the display; times are since the start.
#[derive(Default)]
struct Awake {
    /// The pad was used since the last look.
    used: bool,
    /// The last look that found it used, with the title in front.
    last: Option<Duration>,
    next: Duration,
    held: bool,
}

impl Awake {
    /// A read of the pad at `now`. `Some` when the request is to be set or cleared.
    fn step(&mut self, now: Duration, used: bool, in_front: impl FnOnce() -> bool) -> Option<bool> {
        self.used |= used;
        if now < self.next {
            return None;
        }
        self.next = now + LOOK;
        if std::mem::take(&mut self.used) && in_front() {
            self.last = Some(now);
        }
        let want = self.last.is_some_and(|last| now - last < HOLD);
        (want != self.held).then(|| {
            self.held = want;
            want
        })
    }
}

/// After each read of the host's pads, joined.
pub(super) fn polled(pad: &super::PadState) {
    static ON: LazyLock<bool> =
        LazyLock::new(|| std::env::var("LARP_PAD_KEEPS_DISPLAY").is_ok_and(|v| v == "1"));
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    static STATE: LazyLock<Mutex<Awake>> = LazyLock::new(Mutex::default);
    if !*ON {
        return;
    }
    let sticks = [pad.left_x, pad.left_y, pad.right_x, pad.right_y];
    let used = pad.buttons_pressed() || sticks.iter().any(|v| v.abs() > 0.5);
    let change = super::lock(&STATE).step(START.elapsed(), used, super::host::focused);
    if let Some(on) = change {
        ask(on);
    }
}

/// Sets or clears our power request for the display.
fn ask(on: bool) {
    use windows_sys::Win32::System::Power::{
        PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired, PowerSetRequest,
    };
    use windows_sys::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT};
    /// The request's handle, kept for good; `None` where Windows gave none.
    static REQUEST: LazyLock<Option<usize>> = LazyLock::new(|| {
        let mut reason: Vec<u16> = "Playing with a controller\0".encode_utf16().collect();
        let mut context = REASON_CONTEXT { Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING, ..Default::default() };
        context.Reason.SimpleReasonString = reason.as_mut_ptr();
        // SAFETY: a valid context; the string is copied by the call.
        let request = unsafe { PowerCreateRequest(&context) };
        (request as isize != -1 && !request.is_null()).then_some(request as usize)
    });
    let done = REQUEST.is_some_and(|request| {
        // SAFETY: our own request, never closed.
        unsafe {
            if on {
                PowerSetRequest(request as _, PowerRequestDisplayRequired) != 0
            } else {
                PowerClearRequest(request as _, PowerRequestDisplayRequired) != 0
            }
        }
    });
    if done {
        tracing::info!(on, "display kept on while the controller is used (LARP_PAD_KEEPS_DISPLAY=1)");
    } else {
        tracing::warn!(on, "display kept on while the controller is used: Windows refused the request");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: fn(u64) -> Duration = Duration::from_secs;

    #[test]
    fn a_press_holds_the_display_until_the_hold_is_over() {
        let mut a = Awake::default();
        assert_eq!(a.step(S(0), false, || true), None);
        // Between two looks: kept for the next.
        assert_eq!(a.step(Duration::from_millis(500), true, || true), None);
        assert_eq!(a.step(S(1), false, || true), Some(true));
        assert_eq!(a.step(S(200), true, || true), None);
        assert_eq!(a.step(S(499), false, || true), None);
        assert_eq!(a.step(S(500), false, || true), Some(false));
        assert_eq!(a.step(S(501), false, || true), None);
        assert_eq!(a.step(S(502), true, || true), Some(true));
    }

    #[test]
    fn a_pad_used_behind_another_window_holds_nothing() {
        let mut a = Awake::default();
        assert_eq!(a.step(S(1), true, || false), None);
        assert_eq!(a.step(S(2), false, || true), None);
        assert_eq!(a.step(S(3), true, || true), Some(true));
    }
}
