//! The title's own view modes while driving: a probe of them and the bench's commands.
//!
//! The camera component the first-person key works on ([`super::firstperson`]: vtable image
//! +0x65B7D70, caught at the view-mode switch) also keeps the title's view per context:
//!
//! - `+0x98` the mode (0 third person, 2 first person), `+0x9C` the one before;
//! - `+0xAC` the third-person distance step (0, 1, 2; the title's cycle at +0x42245C0 raises it);
//! - `+0xBC..+0xCC` five stored views, one per context (`view_context()`, image +0xD47B40:
//!   0 on foot, 1 to 4 by the class byte of the vehicle the player is in); a stored view is
//!   0 first person, 1, 2, 3 the three third-person distances (`apply_view`, image +0x5710FC0);
//! - `+0xE8` whether the contexts are kept apart (the high byte of the global at +0xA945100).
//!
//! Seen in a moving car (run cam-explore-b3): stored views 1, 2, 3 put the title's chase camera
//! 6.3, 7.4 and 9.2 m behind the driver, 0 gives its own cockpit view (hands on the wheel, the
//! dashboard, the HUD as ever).
//!
//! The vehicle views (settings row `vehicle_views`, `LARP_VEHICLE_VIEWS=1`; off by default):
//! while the player is in a vehicle the first-person key steps the vehicle context's stored
//! view through [`ORDER`], applied by the title's own routine, so the cameras, their
//! collision, shake and speed effects are the title's. Each context keeps its view for the
//! run. Where the title refuses first person (bytes `+0xD3`, `+0xDE`: a seat or vehicle
//! without a cockpit view) the step leaves it out. On the pad the step is the title's own
//! view action: the View button once the title's View Button setting is "toggle camera view"
//! (by itself that steps the three distances only; run cam-pad-toggle-1). In a vehicle the first-person key's own
//! request ([`super::firstperson`]) stands back; on foot it is as before.
//!
//! `LARP_VEHCAM_PROBE=1` logs the fields when they change. The bench's `drive` steps send
//! [`bench`] commands. With the row off and neither of the two, nothing here runs.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// The order the key steps through: close, medium, far, first person.
pub const ORDER: [i32; 4] = [1, 2, 3, 0];
const FIRST_PERSON: i32 = 0;

/// The view after `view`; first person left out where the title refuses it.
pub fn next(view: i32, first_person_allowed: bool) -> i32 {
    let at = ORDER.iter().position(|v| *v == view).unwrap_or(0);
    let to = ORDER[(at + 1) % ORDER.len()];
    if to == FIRST_PERSON && !first_person_allowed { ORDER[0] } else { to }
}

/// What the views remember, and the step that decides what to apply.
#[derive(Debug, Default, PartialEq)]
pub struct Views {
    /// The view wanted per context (none until the player is in such a vehicle).
    wanted: [Option<i32>; CONTEXTS],
    /// The third-person view last wanted per context, shown while first person is refused.
    third: [Option<i32>; CONTEXTS],
    /// The player was in a vehicle at the last update.
    driving: bool,
}

/// What an update reads from the component.
#[derive(Debug, Clone, Copy)]
pub struct Seen {
    pub context: usize,
    /// The title's mode is first person.
    pub first_person: bool,
    /// The distance step, 0 to 2.
    pub zoom: i32,
    /// The context's stored view.
    pub stored: i32,
    /// The title refuses first person here.
    pub refused: bool,
    /// The first-person key's own wish on foot.
    pub foot_first_person: bool,
}

impl Views {
    /// One camera update with `presses` of the key since the last: the stored view to set
    /// and apply for the context, if the title's view is not the wanted one.
    pub fn step(&mut self, seen: Seen, presses: u32) -> Option<i32> {
        let ctx = seen.context;
        let shown = if seen.first_person { FIRST_PERSON } else { seen.zoom.clamp(0, 2) + 1 };
        if ctx == 0 || ctx >= CONTEXTS {
            // Out of the vehicle: a cockpit view does not stay on foot unless the player's
            // first-person key asks for it there.
            let left = std::mem::take(&mut self.driving);
            return (left && seen.first_person && !seen.foot_first_person).then_some(seen.stored.clamp(1, 3));
        }
        self.driving = true;
        let mut want = self.wanted[ctx].unwrap_or_else(|| seen.stored.clamp(0, 3));
        for _ in 0..presses {
            want = next(want, !seen.refused);
        }
        self.wanted[ctx] = Some(want);
        if want != FIRST_PERSON {
            self.third[ctx] = Some(want);
        }
        let target = if want == FIRST_PERSON && seen.refused { self.third[ctx].unwrap_or(2) } else { want };
        (target != shown).then_some(target)
    }
}

/// The row's state: 0 off, 1 on, 2 not set yet (the environment decides).
static ON: AtomicU8 = AtomicU8::new(2);
/// The player is in a vehicle (as of the last camera update) and the views are in charge.
static DRIVING: AtomicBool = AtomicBool::new(false);
/// Presses of the key not yet stepped.
static PRESSES: AtomicU32 = AtomicU32::new(0);

/// Whether the vehicle views are on (`vehicle_views`, `LARP_VEHICLE_VIEWS=1`).
pub fn on() -> bool {
    match ON.load(Ordering::Relaxed) {
        2 => {
            let on = std::env::var("LARP_VEHICLE_VIEWS").is_ok_and(|v| v.trim() == "1");
            ON.store(u8::from(on), Ordering::Relaxed);
            on
        }
        v => v == 1,
    }
}

/// The settings row.
pub fn set_on(on: bool) {
    if ON.swap(u8::from(on), Ordering::Relaxed) != u8::from(on) {
        println!("vehcam         vehicle views {} (vehicle_views)", if on { "on" } else { "off" });
    }
}

/// The row's line in the settings.
pub fn status() -> String {
    if !on() {
        "off".into()
    } else if super::firstperson::key_ready() {
        "on: the first-person key steps the views while driving".into()
    } else {
        "on, but the view switch is not in this run (see the start): the key does nothing".into()
    }
}

/// The first-person key went down: taken as "next view" (true) while the views are on and the
/// player drives.
pub fn key() -> bool {
    if !(on() && DRIVING.load(Ordering::Relaxed) && super::firstperson::key_ready()) {
        return false;
    }
    PRESSES.fetch_add(1, Ordering::Relaxed);
    true
}

/// The component's fields.
pub const MODE: usize = 0x98;
pub const ZOOM: usize = 0xAC;
pub const STORE: usize = 0xBC;
pub const CONTEXTS: usize = 5;
/// `int view_context()`: no arguments, reads the player's vehicle.
const VIEW_CONTEXT: usize = 0xD4_7B40;
/// `apply_view(component, stored view, zoom for other values)`.
const APPLY_VIEW: usize = 0x571_0FC0;
/// The title's per-class switches read by the first-person block (image +0x9AC5A0): four bytes.
const CLASS_SWITCHES: usize = 0xA94_51A0;
/// The global whose high byte is "contexts kept apart".
const SPLIT_GLOBAL: usize = 0xA94_5100;

/// A command of the bench, done at the next camera update.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Nothing: the view as the title has it.
    AsIs,
    /// The first-person key.
    Key,
    /// The stored view of the current context set and applied by the title's own routine.
    View(i32),
    /// The third-person distance step written.
    Zoom(i32),
    /// A button of the scripted pad pressed for 200 ms.
    Pad(String),
    /// A button of the scripted pad held for 1.2 s.
    Hold(String),
    /// The first-person field of view row set (`first_person_fov`: 0 the game's own).
    Fov(u32),
}

/// A bench command from its text: `asis`, `key`, `view <0..3>`, `zoom <0..3>`.
pub fn parse(text: &str) -> Result<Command, String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let num = || -> Result<i32, String> {
        let n: i32 = words.get(1).ok_or("a number is missing")?.parse().map_err(|_| "not a number".to_string())?;
        if (0..=3).contains(&n) { Ok(n) } else { Err("0 to 3".into()) }
    };
    match words.first().copied() {
        Some("asis") if words.len() == 1 => Ok(Command::AsIs),
        Some("key") if words.len() == 1 => Ok(Command::Key),
        Some("view") if words.len() == 2 => Ok(Command::View(num()?)),
        Some("zoom") if words.len() == 2 => Ok(Command::Zoom(num()?)),
        Some("pad") if words.len() == 2 => Ok(Command::Pad(words[1].to_owned())),
        Some("hold") if words.len() == 2 => Ok(Command::Hold(words[1].to_owned())),
        Some("fov") if words.len() == 2 => words[1].parse().map(Command::Fov).map_err(|_| "not a number".to_string()),
        _ => Err(format!("a camera command is asis, key, view <0..3>, zoom <0..3>, pad <button>, hold <button> or fov <degrees>: `{text}`")),
    }
}

static QUEUE: Mutex<Vec<Command>> = Mutex::new(Vec::new());
static ACTIVE: AtomicBool = AtomicBool::new(false);

fn probe() -> bool {
    static P: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *P.get_or_init(|| std::env::var("LARP_VEHCAM_PROBE").is_ok_and(|v| v.trim() == "1"))
}

/// The bench's command for the next camera update (and the probe on from here).
pub fn bench(command: Command) {
    ACTIVE.store(true, Ordering::Relaxed);
    println!("vehcam         bench command {command:?}");
    if command == Command::Key {
        if !key() {
            super::firstperson::toggle();
        }
        return;
    }
    if let Command::Fov(degrees) = command {
        super::firstperson::set_fov(degrees);
        println!("vehcam         first-person field of view row: {}", super::firstperson::fov_status());
        return;
    }
    if let Command::Pad(button) | Command::Hold(button) = &command {
        let ms = if matches!(command, Command::Hold(_)) { 1200 } else { 200 };
        if !crate::modules::gameinput::script::press(button, ms) {
            println!("vehcam         no pad button `{button}`");
        }
        return;
    }
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push(command);
}

/// At the view-mode switch's entry, each camera update: the vehicle views, the bench's queued
/// commands, then the probe. True while the vehicle views are in charge of the view (the
/// first-person key's own request stands back).
///
/// # Safety
/// `c` is the camera component of the image at `base` (its vtable checked by the caller), on the
/// title's thread inside the component's update.
pub(super) unsafe fn at_switch(c: usize, base: usize) -> bool {
    let views = on();
    if !views && !ACTIVE.load(Ordering::Relaxed) && !probe() {
        return false;
    }
    // SAFETY: the title's own routine of this build (the caller checked the build's switch and
    // vtable), no arguments, called where the component's update calls it.
    let ctx = unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn() -> u32>(base + VIEW_CONTEXT)() } as usize;
    let mut managed = false;
    if views {
        // SAFETY: the component's fields (0x100 bytes).
        let seen = unsafe {
            let int = |at: usize| ((c + at) as *const i32).read_volatile();
            let byte = |at: usize| ((c + at) as *const u8).read_volatile();
            Seen {
                context: ctx,
                first_person: int(MODE) == 2,
                zoom: int(ZOOM),
                stored: int(STORE + 4 * ctx.min(CONTEXTS - 1)),
                refused: byte(0xD3) != 0 || byte(0xDE) != 0,
                foot_first_person: super::firstperson::on(),
            }
        };
        managed = ctx != 0 && ctx < CONTEXTS;
        DRIVING.store(managed, Ordering::Relaxed);
        static VIEWS: Mutex<(Views, Option<Instant>)> = Mutex::new((
            Views { wanted: [None; CONTEXTS], third: [None; CONTEXTS], driving: false },
            None,
        ));
        let mut v = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
        // The pad: the title's own view actions (the View button with its View Button setting
        // at "toggle camera view"; byte +0xDF is set in the update an action was pressed in).
        // In third person the title has stepped its distance already; in first person it does
        // nothing. Either way the press is one step of ours.
        static PAD_DOWN: AtomicBool = AtomicBool::new(false);
        // SAFETY: the component's byte.
        let pad = unsafe { ((c + 0xDF) as *const u8).read_volatile() } != 0;
        let pad_press = u32::from(managed && pad && !PAD_DOWN.swap(pad, Ordering::Relaxed));
        if !pad {
            PAD_DOWN.store(false, Ordering::Relaxed);
        }
        let presses = if managed { PRESSES.swap(0, Ordering::Relaxed) + pad_press } else { 0 };
        // Without a press the title's view is corrected at most twice a second (its own
        // cameras, a cut-scene's or a mission's, are not fought frame by frame).
        let now = Instant::now();
        let due = presses > 0 || v.1.is_none_or(|t| now.duration_since(t) >= Duration::from_millis(500));
        if due && let Some(view) = v.0.step(seen, presses) {
            v.1 = Some(now);
            // SAFETY: the stored view of the context, then the routine the title's update
            // applies a stored view with.
            unsafe {
                ((c + STORE + 4 * ctx.min(CONTEXTS - 1)) as *mut i32).write_volatile(view);
                std::mem::transmute::<usize, unsafe extern "win64" fn(usize, i32, i32) -> u64>(base + APPLY_VIEW)(c, view, 1);
            }
            larp_gpu::framewarp::set_first_person(if managed { view == FIRST_PERSON } else { seen.foot_first_person });
            println!(
                "vehcam         view {view} ({}) in context {ctx}{}",
                ["first person", "close", "medium", "far"][view.clamp(0, 3) as usize],
                if presses > 0 { " (the key)" } else { "" }
            );
        }
    }
    let commands: Vec<Command> = std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner()));
    for command in commands {
        match command {
            Command::View(v) if ctx < CONTEXTS => {
                // SAFETY: the component's stored view of this context; then the routine the
                // title's update applies a stored view with, with its own arguments.
                unsafe {
                    ((c + STORE + 4 * ctx) as *mut i32).write_volatile(v);
                    std::mem::transmute::<usize, unsafe extern "win64" fn(usize, i32, i32) -> u64>(base + APPLY_VIEW)(c, v, 1);
                }
                println!("vehcam         stored view of context {ctx} set to {v} and applied");
            }
            Command::Zoom(v) => {
                // SAFETY: the component's distance step.
                unsafe { ((c + ZOOM) as *mut i32).write_volatile(v) };
                println!("vehcam         distance step set to {v}");
            }
            _ => {}
        }
    }
    // SAFETY: the component (0x100 bytes) and two globals of the image.
    let line = unsafe {
        let int = |at: usize| ((c + at) as *const i32).read_volatile();
        let bytes: Vec<String> = (0xD0..0xEA).map(|at| format!("{:x}", ((c + at) as *const u8).read_volatile())).collect();
        let class = ((base + CLASS_SWITCHES) as *const u32).read_volatile();
        let split = ((base + SPLIT_GLOBAL) as *const u32).read_volatile();
        format!(
            "context {ctx} mode {} before {} request {} zoom {} stored {:?} bytes d0.. {} class switches {class:08x} split {split:08x}",
            int(MODE),
            int(0x9C),
            int(0xA8),
            int(ZOOM),
            (0..CONTEXTS).map(|i| int(STORE + 4 * i)).collect::<Vec<_>>(),
            bytes.join(" ")
        )
    };
    static LAST: Mutex<String> = Mutex::new(String::new());
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if (ACTIVE.load(Ordering::Relaxed) || probe()) && *last != line {
        println!("vehcam         {line}");
        *last = line;
    }
    managed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(context: usize, shown: i32, stored: i32) -> Seen {
        Seen { context, first_person: shown == 0, zoom: (shown - 1).max(0), stored, refused: false, foot_first_person: false }
    }

    #[test]
    fn the_key_steps_close_medium_far_first_person() {
        let mut order = vec![2];
        for _ in 0..5 {
            order.push(next(*order.last().unwrap(), true));
        }
        assert_eq!(order, [2, 3, 0, 1, 2, 3]);
        // Where the title refuses first person the step leaves it out.
        assert_eq!(next(3, false), 1);
        assert_eq!(next(7, true), 2);
    }

    #[test]
    fn without_a_press_the_title_view_is_left_as_it_is() {
        let mut v = Views::default();
        // In a car showing the stored medium view: nothing to do, press or no press.
        assert_eq!(v.step(seen(1, 2, 2), 0), None);
        assert_eq!(v.step(seen(1, 2, 2), 0), None);
        // On foot, never having driven: nothing, in either mode.
        let mut v = Views::default();
        assert_eq!(v.step(seen(0, 2, 2), 0), None);
        assert_eq!(v.step(seen(0, 0, 2), 3), None);
    }

    #[test]
    fn each_context_keeps_its_view() {
        let mut v = Views::default();
        assert_eq!(v.step(seen(1, 2, 2), 1), Some(3));
        assert_eq!(v.step(seen(1, 3, 3), 1), Some(0));
        assert_eq!(v.step(seen(1, 0, 0), 0), None);
        // Another kind of vehicle begins from its own stored view.
        assert_eq!(v.step(seen(3, 2, 2), 0), None);
        assert_eq!(v.step(seen(3, 2, 2), 2), Some(0));
        // Back in the car: its cockpit view again, though the title shows medium.
        assert_eq!(v.step(seen(1, 2, 0), 0), Some(0));
    }

    #[test]
    fn a_cockpit_view_does_not_stay_on_foot() {
        let mut v = Views::default();
        assert_eq!(v.step(seen(1, 2, 2), 2), Some(0));
        // Out of the car still in first person: the on-foot stored view (third person).
        assert_eq!(v.step(seen(0, 0, 2), 0), Some(2));
        assert_eq!(v.step(seen(0, 2, 2), 0), None);
        // Unless the first-person key wants first person on foot.
        let mut v = Views::default();
        assert_eq!(v.step(seen(1, 2, 2), 2), Some(0));
        assert_eq!(v.step(Seen { foot_first_person: true, ..seen(0, 0, 2) }, 0), None);
    }

    #[test]
    fn a_refused_cockpit_view_shows_the_last_third_person_view() {
        let mut v = Views::default();
        assert_eq!(v.step(seen(1, 2, 2), 1), Some(3));
        assert_eq!(v.step(seen(1, 3, 3), 1), Some(0));
        // The title refuses (a passenger seat without a cockpit view): far, the last one.
        assert_eq!(v.step(Seen { refused: true, ..seen(1, 0, 0) }, 0), Some(3));
        assert_eq!(v.step(Seen { refused: true, ..seen(1, 3, 3) }, 0), None);
        // A press while refused goes on from first person to close.
        assert_eq!(v.step(Seen { refused: true, ..seen(1, 3, 3) }, 1), Some(1));
    }

    #[test]
    fn off_unless_asked_for() {
        // The row's default (no environment variable in the test run): off, and the key is not taken.
        if std::env::var_os("LARP_VEHICLE_VIEWS").is_none() {
            assert!(!on());
            assert!(!key());
        }
    }

    #[test]
    fn bench_commands_parse() {
        assert_eq!(parse("asis"), Ok(Command::AsIs));
        assert_eq!(parse("key"), Ok(Command::Key));
        assert_eq!(parse("view 0"), Ok(Command::View(0)));
        assert_eq!(parse(" zoom  2 "), Ok(Command::Zoom(2)));
        assert!(parse("view 4").is_err());
        assert!(parse("view").is_err());
        assert!(parse("orbit 1").is_err());
        assert_eq!(parse("pad view"), Ok(Command::Pad("view".into())));
        assert_eq!(parse("fov 110"), Ok(Command::Fov(110)));
    }
}
