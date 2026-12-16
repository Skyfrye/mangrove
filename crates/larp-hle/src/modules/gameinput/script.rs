//! Scripted gamepad input, `LARP_INPUT_SCRIPT=<path>`: timed steps that
//! press host pad slot 0's buttons, sticks and triggers, for runs nobody
//! plays. Slot 0 is then always connected: the script's state on top of the
//! host pad there (buttons added, a stick or trigger the script sets taking
//! its value), or the script's alone with none there. The steps run in the
//! poll thread, so a reading is made per change of the merged state.
//!
//! One step a line, `#` starts a comment:
//!
//! ```text
//! <when> <what>
//! <when>: <seconds>s since the process started | f<frame> (frames begun)
//!         | d<draws>: once the host has drawn <draws> a frame or more over
//!           a second (the frame line's draws/frame; the world, not a
//!           loading screen)
//!         | +<after>[,<after>]: once every step above it has happened, and
//!           <after> (f<frames> frames begun, <seconds>s) since the last
//!           step happened; both must pass where both are given
//!         | <when>!d<draws>: as <when>, but left out if by then the host
//!           draws <draws> a frame, or has at any time before (the world is
//!           up, or was: its draws dip for a second or two when the title
//!           cuts to its opening camera, and a press that got through there
//!           changed how the game started): start-screen presses that must
//!           not reach the world
//! <what>: press <button> [<ms>]   down, held <ms> (150), up
//!         tap <button>            down, up once two frames more have
//!                                 begun: held through one whole frame of
//!                                 the title's at any frame rate
//!         down <button> | up <button>
//!         stick <l|r> <x> <y>     -1 to 1, up positive; held until the
//!                                 next; 0 0 hands it back to the host
//!         trigger <l|r> <v>       0 to 1; 0 hands it back to the host
//! ```
//!
//! Buttons: A, B, X, Y, MENU, VIEW, UP, DOWN, LEFT, RIGHT, LEFT_SHOULDER,
//! RIGHT_SHOULDER, LEFT_STICK, RIGHT_STICK (any case). Each step happens
//! once, at the first poll at or after its moment; steps due at the same
//! poll happen in file order. A bad line refuses the whole script.

use std::fmt;
use std::time::{Duration, Instant};

use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, Source, UP, VIEW, X, Y,
};

const BUTTONS: [(&str, u32); 14] = [
    ("A", A),
    ("B", B),
    ("X", X),
    ("Y", Y),
    ("MENU", MENU),
    ("VIEW", VIEW),
    ("UP", UP),
    ("DOWN", DOWN),
    ("LEFT", LEFT),
    ("RIGHT", RIGHT),
    ("LEFT_SHOULDER", LEFT_SHOULDER),
    ("RIGHT_SHOULDER", RIGHT_SHOULDER),
    ("LEFT_STICK", LEFT_STICK),
    ("RIGHT_STICK", RIGHT_STICK),
];

const PRESS: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq)]
enum When {
    Seconds(Duration),
    Frame(u64),
    /// Once the host draws this many a frame.
    Draws(u64),
    /// After the step above it, by frames begun and time since the last
    /// step happened.
    After(u64, Duration),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum What {
    Press(u32, Duration),
    Tap(u32),
    Down(u32),
    Up(u32),
    /// Left (0) or right (1), x, y.
    Stick(usize, f32, f32),
    Trigger(usize, f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Step {
    when: When,
    what: What,
    /// Left out if, when due, the host draws this many a frame or has
    /// before.
    unless: Option<u64>,
}

/// Why a due step with a `!d<draws>` guard is left out.
#[derive(Clone, Copy, Debug, PartialEq)]
enum LeftOut {
    /// The host draws that many a frame now.
    Now,
    /// It did before and draws fewer now: the world has been up.
    Before,
}

/// Whether a due step guarded by `unless` is left out, and why: by the
/// host's draws a frame `now`, or by the `most` it has drawn so far.
fn left_out(unless: Option<u64>, now: f64, most: f64) -> Option<LeftOut> {
    let draws = unless? as f64;
    if now >= draws {
        Some(LeftOut::Now)
    } else if most >= draws {
        Some(LeftOut::Before)
    } else {
        None
    }
}

fn button_name(bit: u32) -> &'static str {
    BUTTONS.iter().find(|b| b.1 == bit).map_or("?", |b| b.0)
}

fn side_name(side: usize) -> &'static str {
    if side == 0 { "l" } else { "r" }
}

impl fmt::Display for What {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            What::Press(b, held) => write!(f, "press {} {} ms", button_name(b), held.as_millis()),
            What::Tap(b) => write!(f, "tap {}", button_name(b)),
            What::Down(b) => write!(f, "down {}", button_name(b)),
            What::Up(b) => write!(f, "up {}", button_name(b)),
            What::Stick(s, x, y) => write!(f, "stick {} {x} {y}", side_name(s)),
            What::Trigger(s, v) => write!(f, "trigger {} {v}", side_name(s)),
        }
    }
}

fn when(word: &str) -> Result<When, String> {
    if let Some(after) = word.strip_prefix('+') {
        let (mut frames, mut secs) = (0, Duration::ZERO);
        for part in after.split(',') {
            match when(part)? {
                When::Frame(n) => frames = n,
                When::Seconds(d) => secs = d,
                When::Draws(_) | When::After(..) => return Err(format!("bad time `{word}`")),
            }
        }
        Ok(When::After(frames, secs))
    } else if let Some(draws) = word.strip_prefix('d') {
        draws.parse().map(When::Draws).map_err(|_| format!("bad draw count `{word}`"))
    } else if let Some(frame) = word.strip_prefix('f') {
        frame
            .parse()
            .map(When::Frame)
            .map_err(|_| format!("bad frame `{word}`"))
    } else if let Some(seconds) = word.strip_suffix('s') {
        seconds
            .parse::<f64>()
            .ok()
            .filter(|s| *s >= 0.0)
            .and_then(|s| Duration::try_from_secs_f64(s).ok())
            .map(When::Seconds)
            .ok_or_else(|| format!("bad time `{word}`"))
    } else {
        Err(format!("`{word}` is no time (`<seconds>s` or `f<frame>`)"))
    }
}

fn button(word: &str) -> Result<u32, String> {
    BUTTONS
        .iter()
        .find(|b| b.0.eq_ignore_ascii_case(word))
        .map(|b| b.1)
        .ok_or_else(|| format!("unknown button `{word}`"))
}

fn side(word: &str) -> Result<usize, String> {
    match word {
        "l" | "L" => Ok(0),
        "r" | "R" => Ok(1),
        _ => Err(format!("`{word}` is neither l nor r")),
    }
}

fn level(word: &str, low: f32) -> Result<f32, String> {
    word.parse::<f32>()
        .ok()
        .filter(|v| (low..=1.0).contains(v))
        .ok_or_else(|| format!("`{word}` is not a number from {low} to 1"))
}

fn what(words: &[&str]) -> Result<What, String> {
    Ok(match words {
        ["press", b] => What::Press(button(b)?, PRESS),
        ["press", b, ms] => {
            let ms = ms
                .parse::<u64>()
                .ok()
                .filter(|&ms| ms > 0)
                .ok_or_else(|| format!("`{ms}` is no hold in milliseconds"))?;
            What::Press(button(b)?, Duration::from_millis(ms))
        }
        ["tap", b] => What::Tap(button(b)?),
        ["down", b] => What::Down(button(b)?),
        ["up", b] => What::Up(button(b)?),
        ["stick", s, x, y] => What::Stick(side(s)?, level(x, -1.0)?, level(y, -1.0)?),
        ["trigger", s, v] => What::Trigger(side(s)?, level(v, 0.0)?),
        _ => return Err("not a step (press, down, up, stick, trigger)".into()),
    })
}

/// The steps of a script, or the first bad line (from 1) and what is wrong.
fn parse(text: &str) -> Result<Vec<Step>, (usize, String)> {
    let mut steps = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default();
        let words: Vec<&str> = line.split_whitespace().collect();
        let Some((first, rest)) = words.split_first() else {
            continue;
        };
        let (first, unless) = match first.split_once('!') {
            Some((w, u)) => match u.strip_prefix('d').and_then(|d| d.parse().ok()) {
                Some(d) => (w, Some(d)),
                None => {
                    return Err((i + 1, format!("bad `!d<draws>` in `{first}`")));
                }
            },
            None => (*first, None),
        };
        let step = when(first).and_then(|when| what(rest).map(|what| Step { when, what, unless }));
        steps.push(step.map_err(|e| (i + 1, e))?);
    }
    Ok(steps)
}

/// The host's input with the script's pad on host slot 0.
struct Scripted {
    host: Box<dyn Source>,
    started: Instant,
    /// Steps still to happen, in file order.
    pending: Vec<Step>,
    buttons: u32,
    /// A press's release: when, and the button.
    releases: Vec<(Instant, u32)>,
    /// A tap's release: at which frame begun, and the button.
    tap_releases: Vec<(u64, u32)>,
    /// When the last step happened, and the frames begun then.
    last: Option<(Instant, u64)>,
    /// The host's draws a frame over the last second or more, and when,
    /// with the draws and frames then, it was last measured.
    draw_rate: (f64, Instant, u64, u64),
    /// The most of those measured so far: once the world has been drawn, a
    /// guarded step stays out through the seconds it is not.
    most_draws: f64,
    sticks: [Option<(f32, f32)>; 2],
    triggers: [Option<f32>; 2],
}

/// Presses asked for from code (the bench's `pad` command): button and how long it is held.
static ASKED: std::sync::Mutex<Vec<(u32, Duration)>> = std::sync::Mutex::new(Vec::new());

/// Presses `name` on the scripted pad for `ms`; false for a name that is no button. Only with
/// an input script playing (the pad is the script's).
pub fn press(name: &str, ms: u64) -> bool {
    let Ok(bit) = button(name) else { return false };
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).push((bit, Duration::from_millis(ms)));
    true
}

impl Scripted {
    /// Brings the script up to now: releases first, so a press made in this
    /// poll is seen down by at least one reading.
    fn advance(&mut self) {
        let now = Instant::now();
        let frame = larp_gpu::frame::current();
        for (bit, held) in std::mem::take(&mut *ASKED.lock().unwrap_or_else(|e| e.into_inner())) {
            self.buttons |= bit;
            self.releases.push((now + held, bit));
        }
        let buttons = &mut self.buttons;
        self.releases.retain(|&(at, bit)| {
            let due = at <= now;
            if due {
                *buttons &= !bit;
            }
            !due
        });
        self.tap_releases.retain(|&(at, bit)| {
            let due = at <= frame;
            if due {
                *buttons &= !bit;
            }
            !due
        });
        if self.pending.is_empty() {
            return;
        }
        let (_, since, drawn, frames) = self.draw_rate;
        if now.saturating_duration_since(since) >= Duration::from_secs(1) {
            let draws = larp_gpu::frame::draws();
            let rate = draws.saturating_sub(drawn) as f64 / frame.saturating_sub(frames).max(1) as f64;
            self.draw_rate = (rate, now, draws, frame);
            self.most_draws = self.most_draws.max(rate);
        }
        let elapsed = now.saturating_duration_since(self.started);
        let mut left: Vec<Step> = Vec::new();
        for step in std::mem::take(&mut self.pending) {
            let due = match step.when {
                When::Seconds(at) => elapsed >= at,
                When::Frame(at) => frame >= at,
                When::Draws(at) => self.draw_rate.0 >= at as f64,
                When::After(frames, after) => {
                    let (at, at_frame) = self.last.unwrap_or((self.started, 0));
                    left.is_empty() && frame >= at_frame + frames && now >= at + after
                }
            };
            if !due {
                left.push(step);
                continue;
            }
            match left_out(step.unless, self.draw_rate.0, self.most_draws) {
                Some(LeftOut::Now) => {
                    tracing::info!(
                        "input script: left out (the host draws {:.0} a frame), {:.1} s: {}",
                        self.draw_rate.0,
                        elapsed.as_secs_f64(),
                        step.what
                    );
                    continue;
                }
                Some(LeftOut::Before) => {
                    tracing::info!(
                        "input script: left out (the host drew {:.0} a frame before, {:.0} now: the world has been up), {:.1} s: {}",
                        self.most_draws,
                        self.draw_rate.0,
                        elapsed.as_secs_f64(),
                        step.what
                    );
                    continue;
                }
                None => {}
            }
            self.last = Some((now, frame));
            if let When::Draws(at) = step.when {
                tracing::info!(
                    "input script: the host draws {:.0} a frame (at least {at}), frame {frame}, {:.1} s: {}",
                    self.draw_rate.0,
                    elapsed.as_secs_f64(),
                    step.what
                );
            }
            tracing::debug!(
                "input script: frame {frame}, {:.1} s: {}",
                elapsed.as_secs_f64(),
                step.what
            );
            match step.what {
                What::Press(bit, held) => {
                    self.buttons |= bit;
                    self.releases.push((now + held, bit));
                }
                What::Tap(bit) => {
                    self.buttons |= bit;
                    self.tap_releases.push((frame + 2, bit));
                }
                What::Down(bit) => self.buttons |= bit,
                What::Up(bit) => self.buttons &= !bit,
                What::Stick(s, x, y) => self.sticks[s] = (x != 0.0 || y != 0.0).then_some((x, y)),
                What::Trigger(s, v) => self.triggers[s] = (v != 0.0).then_some(v),
            }
        }
        self.pending = left;
    }

    /// The host pad with the script's state on top.
    fn over(&self, pad: PadState) -> PadState {
        // The settings sweep's camera nudge, over everything
        // (`crate::settings::sweep`).
        let [(left_x, left_y), (right_x, right_y)] = [
            self.sticks[0].unwrap_or((pad.left_x, pad.left_y)),
            crate::settings::sweep::right_stick()
                .or(self.sticks[1])
                .unwrap_or((pad.right_x, pad.right_y)),
        ];
        PadState {
            buttons: pad.buttons | self.buttons,
            left_trigger: self.triggers[0].unwrap_or(pad.left_trigger),
            right_trigger: self.triggers[1].unwrap_or(pad.right_trigger),
            left_x,
            left_y,
            right_x,
            right_y,
        }
    }
}

impl Source for Scripted {
    fn pad(&mut self, slot: usize) -> Option<PadState> {
        let host = self.host.pad(slot);
        if slot != 0 {
            return host;
        }
        self.advance();
        Some(self.over(host.unwrap_or_default()))
    }
    fn keys(&mut self) -> Vec<super::KeyState> {
        self.host.keys()
    }
    fn rumbler(&self) -> super::Rumbler {
        self.host.rumbler()
    }
}

/// When the process was created (for `super::vkeys`).
pub(super) fn started() -> Instant {
    process_start()
}

/// When the process was created; the script's seconds count from it.
fn process_start() -> Instant {
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: our own process and four valid out pointers.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    let now = Instant::now();
    // FILETIME: 100 ns units since 1601, 11,644,473,600 s before 1970.
    let created = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    let created = Duration::from_nanos(created.saturating_mul(100));
    let since_1601 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        + Duration::from_secs(11_644_473_600);
    let start = since_1601
        .checked_sub(created)
        .filter(|_| ok != 0 && created != Duration::ZERO)
        .and_then(|age| now.checked_sub(age));
    match start {
        Some(start) => start,
        None => {
            tracing::warn!("input script: no process start time; seconds count from now");
            now
        }
    }
}

/// The host's input, with the script `LARP_INPUT_SCRIPT` names played on
/// slot 0; the host's alone when it is unset, unreadable or has a bad line.
pub(super) fn wrap(host: Box<dyn Source>) -> Box<dyn Source> {
    let Some(path) = std::env::var_os("LARP_INPUT_SCRIPT").filter(|p| !p.is_empty()) else {
        return host;
    };
    let path = std::path::PathBuf::from(path);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => {
            tracing::warn!(path = %path.display(), %e, "input script: not read, none is played");
            return host;
        }
    };
    match parse(&text) {
        Ok(steps) => {
            let started = process_start();
            tracing::info!(
                path = %path.display(),
                steps = steps.len(),
                process_age_s = format_args!("{:.1}", started.elapsed().as_secs_f64()),
                "input script: played on pad slot 0, which is connected from now on"
            );
            Box::new(Scripted {
                host,
                started,
                pending: steps,
                buttons: 0,
                releases: Vec::new(),
                tap_releases: Vec::new(),
                last: None,
                draw_rate: (0.0, started, 0, 0),
                most_draws: 0.0,
                sticks: [None; 2],
                triggers: [None; 2],
            })
        }
        Err((line, e)) => {
            tracing::warn!(path = %path.display(), line, "input script: refused, none is played: {e}");
            host
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_steps_and_taps() {
        let steps = parse("110s press MENU\n+f6,0.4s tap DOWN\n+2s tap A # in\n+f3 down B\n").unwrap();
        assert_eq!(steps[0].when, When::Seconds(Duration::from_secs(110)));
        assert_eq!(steps[1], Step { when: When::After(6, Duration::from_millis(400)), what: What::Tap(DOWN), unless: None });
        assert_eq!(steps[2], Step { when: When::After(0, Duration::from_secs(2)), what: What::Tap(A), unless: None });
        assert_eq!(steps[3].when, When::After(3, Duration::ZERO));
        assert_eq!(parse("d1000 up MENU").unwrap()[0].when, When::Draws(1000));
        assert!(parse("+d1000 up MENU").is_err());
        assert!(parse("++f3 tap A").is_err());
        assert!(parse("+x tap A").is_err());
        let s = parse("60s!d1000 press A").unwrap()[0];
        assert_eq!((s.when, s.unless), (When::Seconds(Duration::from_secs(60)), Some(1000)));
        assert!(parse("60s!x press A").is_err());
    }

    #[test]
    fn a_draw_guard_stays_shut_once_the_world_was_up() {
        // The start screen and the loading screen: few draws, none before.
        assert_eq!(left_out(Some(1000), 12.0, 12.0), None);
        // The world.
        assert_eq!(left_out(Some(1000), 11048.0, 11048.0), Some(LeftOut::Now));
        // The second after the title cuts to its opening camera.
        assert_eq!(left_out(Some(1000), 310.0, 11048.0), Some(LeftOut::Before));
        // At the count itself, now and before.
        assert_eq!(left_out(Some(1000), 1000.0, 1000.0), Some(LeftOut::Now));
        assert_eq!(left_out(Some(1000), 999.0, 1000.0), Some(LeftOut::Before));
        // A step with no guard is never left out.
        assert_eq!(left_out(None, 11048.0, 11048.0), None);
    }
}
