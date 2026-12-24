//! Mouse and keyboard as a pad, from `bindings.ini` (`LARP_MNK_BINDINGS`,
//! the file's path; unset or a file that does not read: off). Ported from
//! Darner's `mnk.rs` (v2026.12.04.01): keys and mouse buttons press the
//! pad's buttons, triggers and left stick as the file binds them; the
//! mouse's motion is the right stick (the cursor kept at the window's
//! centre and hidden while the game window has the focus) where the native
//! look (`crate::mouselook`) is not in; each wheel notch is a short press of
//! `WheelUp` or `WheelDown`.
//!
//! The file is `larp_pc_icons::bindings`' (one model for this poll, the PC
//! key icons and the keybinding page): GTA V's PC keys on the title's
//! Default control scheme, a line per button or stick way, and sections
//! that change lines where the player is ([`Context`]: on foot, aiming, in
//! a vehicle, flying, on a menu). The context is told at every poll from
//! the title's state: its menus, pause, map and loading screens
//! (`mouselook::title_paused`, `map_active`, the menus' cursor), the seat
//! (`mouselook::vehicle::seat`) and, on foot, an aim key held. A key held
//! across a change of context whose button differs there is ignored until
//! let go: Esc pauses on foot and goes back on a menu, so held it does not
//! close the menu it opened; Shift runs on foot and sounds the horn in a
//! car, so held into the car it does not. A former stock file of larp's
//! (CNF's, or the icons' first) reads as the new defaults with its settings.
//!
//! The keybinding page's side: [`actions`], [`set_binding`],
//! [`set_setting`] and [`reload`] (a changed file applied while the game
//! runs).
//!
//! Getting into a vehicle (a carjack, a break-in at a locked door, a
//! hotwire: `mouselook::vehicle::entry`, read as the title's own natives
//! read it) asks for the right stick on a pad. On the keyboard, holding
//! `MoveRight` (D) while getting in gives the mouse to the right stick and
//! holds the camera (user 12-09: "when d is clicked camera is blocked and
//! instead of moving it move the carjacking"); let go, the mouse looks
//! again. Nothing holds the camera without D held. While `RightStickDrag` / `LeftStickDrag` is held (the game's stick
//! puzzles) the mouse moves a stick and the camera holds: the
//! stick stays where the mouse leaves it, inside its rim, and centres when
//! that ends ([`Drag`]). The look keys (`LookLeft`.., I J K L) are the right
//! stick from the keyboard, a diagonal on its rim.
//!
//! Keys are read from the keyboard state the poll already has, so the F10
//! menu, which takes the keys while open, takes these too; the mouse's look
//! rests while it is open. For tests, `LARP_MNK_SCRIPT=<file>` holds keys
//! on a timetable ([`KeyScript`]).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::{Duration, Instant};

use larp_pc_icons::bindings::{self as model, Chord, ChordState, SprintMode};
pub use larp_pc_icons::bindings::{ActionKeys, Context, SettingInfo};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use super::menumouse::UiMode;
use super::{
    A, B, DOWN, KeyState, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER, RIGHT_STICK, UP,
    VIEW, X, Y,
};
use crate::mouselook::vehicle::{AutoCenter, Seat};

/// The settings menu (F10) takes the input: the mouse rests and the cursor
/// is left free. Set by the poll (`menu_input`).
pub(super) static MENU_OPEN: AtomicBool = AtomicBool::new(false);

/// The mouse buttons the window's message loop has seen down, a bit per
/// virtual key: a press the 8 ms poll races with is still seen, and a
/// release is the real button-up.
static LATCHED: AtomicU32 = AtomicU32::new(0);

fn latched(vk: u8) -> bool {
    LATCHED.load(Relaxed) & (1 << vk) != 0
}

/// Forgets every button: the focus is gone, so no button-up is coming.
pub(crate) fn forget_buttons() {
    LATCHED.store(0, Relaxed);
}

/// A mouse message from the window's loop. Returns whether it was a button's.
pub(crate) fn note_button(message: u32, wparam: usize) -> bool {
    let (vk, held) = match message {
        wm::WM_LBUTTONDOWN => (1u8, true),
        wm::WM_LBUTTONUP => (1u8, false),
        wm::WM_RBUTTONDOWN => (2, true),
        wm::WM_RBUTTONUP => (2, false),
        wm::WM_MBUTTONDOWN => (4, true),
        wm::WM_MBUTTONUP => (4, false),
        // The high word of `wparam`: XBUTTON1 is Mouse4, XBUTTON2 Mouse5.
        wm::WM_XBUTTONDOWN | wm::WM_XBUTTONUP => {
            let which = ((wparam >> 16) & 0xffff) as u16;
            (if which == 2 { 6 } else { 5 }, message == wm::WM_XBUTTONDOWN)
        }
        _ => return false,
    };
    if held {
        LATCHED.fetch_or(1 << vk, Relaxed);
    } else {
        LATCHED.fetch_and(!(1 << vk), Relaxed);
    }
    true
}

const BUTTONS: &[(&str, u32)] = &[
    ("A", A),
    ("B", B),
    ("X", X),
    ("Y", Y),
    ("LB", LEFT_SHOULDER),
    ("RB", RIGHT_SHOULDER),
    ("LS", LEFT_STICK),
    ("RS", RIGHT_STICK),
    ("Menu", MENU),
    ("View", VIEW),
    ("DpadUp", UP),
    ("DpadDown", DOWN),
    ("DpadLeft", LEFT),
    ("DpadRight", RIGHT),
];
/// The triggers, the left stick's four ways and the right stick's (look,
/// beside the mouse).
const AXES: [&str; 10] =
    ["LT", "RT", "MoveLeft", "MoveRight", "MoveDown", "MoveUp", "LookLeft", "LookRight", "LookDown", "LookUp"];

/// The wheel as two pseudo virtual keys (0x0E and 0x0F are unassigned).
const WHEEL_UP: u8 = 0x0E;
const WHEEL_DOWN: u8 = 0x0F;
/// One notch, as `WM_MOUSEWHEEL` counts.
const WHEEL_DELTA: i32 = 120;
/// A notch presses its key this long, then lets go this long.
const WHEEL_PULSE_MS: u64 = 70;
const WHEEL_GAP_MS: u64 = 40;
/// Notches waiting, at most.
const WHEEL_QUEUE_MAX: usize = 16;

/// Wheel deltas as presses: each whole notch one short press, one after
/// another.
#[derive(Default)]
struct Wheel {
    /// Delta short of a whole notch.
    rest: i32,
    queue: VecDeque<u8>,
    /// Whole notches since the last [`Wheel::take_steps`] (up positive): a held trigger's steps.
    steps: i32,
    /// The key being pressed, and until when (ms).
    now: Option<(u8, u64)>,
    /// No new press before this (ms).
    free_at: u64,
}

impl Wheel {
    /// A delta (positive: up); a turn the other way drops what was left.
    fn scroll(&mut self, delta: i32) {
        if delta != 0 && self.rest != 0 && (delta < 0) != (self.rest < 0) {
            self.rest = 0;
        }
        self.rest = self.rest.saturating_add(delta);
        let key = if self.rest > 0 { WHEEL_UP } else { WHEEL_DOWN };
        let n = (self.rest / WHEEL_DELTA).unsigned_abs() as usize;
        self.steps = self.steps.saturating_add(if key == WHEEL_UP { n as i32 } else { -(n as i32) });
        self.rest %= WHEEL_DELTA;
        for _ in 0..n {
            if self.queue.len() < WHEEL_QUEUE_MAX {
                self.queue.push_back(key);
            }
        }
    }

    /// The whole notches turned since the last call (up positive).
    fn take_steps(&mut self) -> i32 {
        std::mem::take(&mut self.steps)
    }

    /// The pseudo key pressed at `ms`, if any.
    fn poll(&mut self, ms: u64) -> Option<u8> {
        if let Some((key, until)) = self.now {
            if ms < until {
                return Some(key);
            }
            self.now = None;
            self.free_at = until + WHEEL_GAP_MS;
        }
        if ms >= self.free_at
            && let Some(key) = self.queue.pop_front()
        {
            self.now = Some((key, ms + WHEEL_PULSE_MS));
            return Some(key);
        }
        None
    }
}

fn wheel() -> MutexGuard<'static, Wheel> {
    static WHEEL: OnceLock<Mutex<Wheel>> = OnceLock::new();
    WHEEL.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// A trigger's pressure from the wheel (user 12-19, a drill whose gauge is on the right button, LT:
/// "clicking on mouse is either on or off no slow work"). A key held on a trigger presses it
/// fully, as before; while it is held each wheel notch also sets that trigger's pressure
/// [`LEVEL_STEP`] up or down (RT's when both are held). The wheel still presses what it is bound
/// to (aiming: the scope's zoom). Never on the menus. A press within [`LEVEL_KEEP`] of the release
/// goes on at the level it left; later, fully. `LARP_MNK_TRIGGER_WHEEL=0`: off.
#[derive(Clone, Copy, Debug, PartialEq)]
struct TriggerWheel {
    level: [f32; 2],
    held: [bool; 2],
    released: [Option<Instant>; 2],
    /// The trigger the next poll's notches set (0 LT, 1 RT).
    target: Option<usize>,
}

/// A notch's step of a trigger's pressure, and the least pressure.
const LEVEL_STEP: f32 = 0.05;
const LEVEL_MIN: f32 = 0.05;
/// A let-go trigger keeps its level this long for the next press.
const LEVEL_KEEP: Duration = Duration::from_secs(3);

impl Default for TriggerWheel {
    fn default() -> Self {
        TriggerWheel { level: [1.0; 2], held: [false; 2], released: [None; 2], target: None }
    }
}

impl TriggerWheel {
    /// `notches` (up positive) on trigger `i`: its new level.
    fn nudge(&mut self, i: usize, notches: i32) -> f32 {
        let l = (self.level[i] + notches as f32 * LEVEL_STEP).clamp(LEVEL_MIN, 1.0);
        self.level[i] = (l / LEVEL_STEP).round() * LEVEL_STEP;
        self.level[i]
    }

    /// The triggers' keys held at this poll (`held`) in `ctx`, at `now`: the levels to press them
    /// with, and the trigger the next poll's notches go to.
    fn update(&mut self, held: [bool; 2], ctx: Context, now: Instant) -> [f32; 2] {
        for i in 0..2 {
            if held[i] && !self.held[i] {
                let kept = self.released[i].is_some_and(|t| now.saturating_duration_since(t) <= LEVEL_KEEP);
                if !kept {
                    self.level[i] = 1.0;
                }
            } else if !held[i] && self.held[i] {
                self.released[i] = Some(now);
            }
        }
        self.held = held;
        self.target = if ctx == Context::Menu {
            None
        } else if held[1] {
            Some(1)
        } else if held[0] {
            Some(0)
        } else {
            None
        };
        [if held[0] { self.level[0] } else { 0.0 }, if held[1] { self.level[1] } else { 0.0 }]
    }
}

fn trigger_wheel() -> MutexGuard<'static, TriggerWheel> {
    static STATE: OnceLock<Mutex<TriggerWheel>> = OnceLock::new();
    STATE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// `LARP_MNK_TRIGGER_WHEEL` (on; `0` off): [`TriggerWheel`].
fn trigger_wheel_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_MNK_TRIGGER_WHEEL").map_or(true, |v| v.trim() != "0");
        tracing::info!(on, "LARP_MNK_TRIGGER_WHEEL: the wheel sets a held trigger's pressure (=0: off)");
        on
    })
}

/// A `WM_MOUSEWHEEL` delta from the window procedure: counted while mouse
/// and keyboard is on, the window has the focus and F10 is closed.
pub(crate) fn wheel_scroll(hwnd: HWND, delta: i32) {
    if enabled() && !MENU_OPEN.load(Relaxed) && unsafe { wm::GetForegroundWindow() } == hwnd {
        wheel().scroll(delta);
    }
}

/// The native look's settings (`crate::mouselook`): `NativeAim` (1, or 0
/// for the right stick only), `AimSensitivity` (radians per mouse count,
/// unset: 0.0015), `InvertY` (0 or 1), `MenuMouse` (1, or 0 for the pad's
/// way on menus and the map), `VehicleCamera` (auto, on or off: the
/// driving camera's centring, `mouselook::vehicle`), `EntryMouse` (off,
/// mouse or jack: the mouse as the right stick while getting into a vehicle)
/// and `StickDragRange` (mouse counts from a dragged stick's centre to its
/// rim, 400).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AimSettings {
    pub native: bool,
    pub sensitivity: Option<f32>,
    pub invert_y: bool,
    pub menus: bool,
    pub vehicle_camera: AutoCenter,
    pub entry_mouse: EntryMouse,
    pub drag_range: f32,
}

impl Default for AimSettings {
    fn default() -> Self {
        Self {
            native: true,
            sensitivity: None,
            invert_y: false,
            menus: true,
            vehicle_camera: AutoCenter::Auto,
            entry_mouse: EntryMouse::Off,
            drag_range: DRAG_RANGE,
        }
    }
}

/// When getting into a vehicle gave the mouse to the right stick and held
/// the camera (`EntryMouse`). Read from a bindings file and no longer used since
/// build 17 (user 12-08: "remove the car jacking part"; testers' camera stayed
/// locked after carjacks): getting in holds the camera only while `MoveRight`
/// (D) is held (user 12-09).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum EntryMouse {
    /// The whole of getting in: walking to the door, a carjack, a break-in, a
    /// hotwire (the title's enter-vehicle task). `mouse` in the file.
    Entry,
    /// Only while pulling a driver out (`IS_PED_JACKING`).
    Jack,
    /// Never: the mouse looks around as elsewhere.
    #[default]
    Off,
}

impl EntryMouse {
    /// `entry` (and `auto`, `on`, `1`), the default every player's file was
    /// given before build 16, reads as off: no file keeps the old lock but
    /// one that names `mouse`.
    fn parse(v: &str) -> Option<Self> {
        match v.trim().to_ascii_lowercase().as_str() {
            "mouse" => Some(Self::Entry),
            "jack" => Some(Self::Jack),
            "off" | "0" | "no" | "entry" | "1" | "on" | "auto" => Some(Self::Off),
            _ => None,
        }
    }
}

/// `StickDragRange`'s default, its least and most.
const DRAG_RANGE: f32 = 400.0;
const DRAG_RANGE_MIN: f32 = 100.0;
const DRAG_RANGE_MAX: f32 = 2000.0;

/// The native look's settings; `None` while mouse and keyboard is off.
pub(crate) fn aim_settings() -> Option<AimSettings> {
    config().map(|b| b.aim)
}

fn flag(input: &str) -> Option<bool> {
    match input.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn positive(input: &str) -> Option<f32> {
    input.trim().parse::<f32>().ok().filter(|s| s.is_finite() && *s > 0.0)
}

/// What a key does in a context: the buttons it presses, the axes it
/// pushes (a bit per [`AXES`] entry) and whether it runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Outputs {
    buttons: u32,
    axes: u16,
    sprint: bool,
}

/// One context's keys, as the poll uses them.
#[derive(Clone, Debug, Default, PartialEq)]
struct Table {
    buttons: Vec<(u8, u32)>,
    axes: [Vec<u8>; 10],
    /// Keys that run: the left stick clicked as the player starts moving
    /// with one held (`SprintMode`); on foot only.
    sprint: Vec<u8>,
    /// Keys that switch the game's own first-person view (`FirstPerson`,
    /// larp's: no pad button; `crate::settings::firstperson::toggle`).
    first_person: Vec<u8>,
    /// Keys that, held, give the mouse to the right or the left stick
    /// (`RightStickDrag`, `LeftStickDrag`; larp's, no pad button).
    right_drag: Vec<u8>,
    left_drag: Vec<u8>,
    /// The combos (`Shift+X`) of each of the above, with the button each presses. A combo fires
    /// when its last key goes down with its modifiers held and stays until that key is let go;
    /// while it is down, its last key's single keys do nothing ([`ChordState`]).
    chord_buttons: Vec<(Chord, u32)>,
    chord_axes: [Vec<Chord>; 10],
    chord_sprint: Vec<Chord>,
    chord_first_person: Vec<Chord>,
    chord_right_drag: Vec<Chord>,
    chord_left_drag: Vec<Chord>,
}

/// What a table's keys and combos make of the keys held now ([`Table::resolve`]).
#[derive(Clone, Debug, Default, PartialEq)]
struct Resolved {
    /// The buttons keys and combos press (the run key's not among them).
    buttons: u32,
    /// Each of [`AXES`]: down or not.
    axes: [bool; 10],
    sprint: bool,
    first_person: bool,
    right_drag: bool,
    left_drag: bool,
}

impl Table {
    fn of(b: &model::Bindings, ctx: Context) -> Self {
        let mut t = Table::default();
        for (name, bit) in BUTTONS {
            t.buttons.extend(b.keys(ctx, name).into_iter().map(|k| (k, *bit)));
        }
        for (i, name) in AXES.iter().enumerate() {
            t.axes[i] = b.keys(ctx, name);
        }
        t.sprint = b.keys(ctx, "Sprint");
        t.first_person = b.keys(ctx, "FirstPerson");
        t.right_drag = b.keys(ctx, "RightStickDrag");
        t.left_drag = b.keys(ctx, "LeftStickDrag");
        for (name, bit) in BUTTONS {
            t.chord_buttons.extend(b.chords(ctx, name).into_iter().map(|c| (c, *bit)));
        }
        for (i, name) in AXES.iter().enumerate() {
            t.chord_axes[i] = b.chords(ctx, name);
        }
        t.chord_sprint = b.chords(ctx, "Sprint");
        t.chord_first_person = b.chords(ctx, "FirstPerson");
        t.chord_right_drag = b.chords(ctx, "RightStickDrag");
        t.chord_left_drag = b.chords(ctx, "LeftStickDrag");
        t
    }

    /// Every combo of the table, each once.
    fn chords(&self) -> Vec<Chord> {
        let mut all: Vec<Chord> = Vec::new();
        let lists = self
            .chord_axes
            .iter()
            .chain([&self.chord_sprint, &self.chord_first_person, &self.chord_right_drag, &self.chord_left_drag]);
        for c in self.chord_buttons.iter().map(|(c, _)| c).chain(lists.flatten()) {
            if !all.contains(c) {
                all.push(c.clone());
            }
        }
        all
    }

    /// What the keys `held` (as virtual keys; Shift, Ctrl and Alt by side or not) and the combos
    /// down in `cs` do here. A single key does nothing while a combo with it as its last key is
    /// down.
    /// Whether a binding of this context uses key `k` alone.
    fn uses(&self, k: u8) -> bool {
        self.buttons.iter().any(|(b, _)| *b == k)
            || self.axes.iter().flatten().any(|a| *a == k)
            || [&self.sprint, &self.first_person, &self.right_drag, &self.left_drag].iter().any(|v| v.contains(&k))
    }

    fn resolve(&self, held: &[u8], cs: &ChordState) -> Resolved {
        let on = |k: u8| held.iter().any(|h| model::overlaps(k, *h)) && !cs.blocks(k);
        let any = |keys: &[u8], chords: &[Chord]| keys.iter().any(|k| on(*k)) || chords.iter().any(|c| cs.active(c));
        let mut r = Resolved {
            buttons: self.buttons.iter().filter(|(k, _)| on(*k)).fold(0, |v, (_, bit)| v | bit)
                | self.chord_buttons.iter().filter(|(c, _)| cs.active(c)).fold(0, |v, (_, bit)| v | bit),
            sprint: any(&self.sprint, &self.chord_sprint),
            first_person: any(&self.first_person, &self.chord_first_person),
            right_drag: any(&self.right_drag, &self.chord_right_drag),
            left_drag: any(&self.left_drag, &self.chord_left_drag),
            ..Resolved::default()
        };
        for (i, keys) in self.axes.iter().enumerate() {
            r.axes[i] = any(keys, &self.chord_axes[i]);
        }
        r
    }

    /// [`Table::outputs`] with the combos down in `cs`: what `vk`, held, does here.
    fn outputs_with(&self, vk: u8, cs: &ChordState) -> Outputs {
        let mut o = if cs.blocks(vk) { Outputs::default() } else { self.outputs(vk) };
        for c in cs.latched().iter().filter(|c| model::overlaps(c.key, vk)) {
            o.buttons |= self.chord_buttons.iter().filter(|(k, _)| k == c).fold(0, |v, (_, bit)| v | bit);
            for (i, list) in self.chord_axes.iter().enumerate() {
                if list.contains(c) {
                    o.axes |= 1 << i;
                }
            }
            o.sprint |= self.chord_sprint.contains(c);
        }
        o
    }

    /// What `vk`, a key as held (Shift, Ctrl and Alt by side or not), does here.
    fn outputs(&self, vk: u8) -> Outputs {
        let hits = |keys: &[u8]| keys.iter().any(|k| model::overlaps(*k, vk));
        Outputs {
            buttons: self.buttons.iter().filter(|(k, _)| model::overlaps(*k, vk)).fold(0, |v, (_, bit)| v | bit),
            axes: self.axes.iter().enumerate().filter(|(_, keys)| hits(keys)).fold(0, |v, (i, _)| v | 1 << i),
            sprint: hits(&self.sprint),
        }
    }
}

/// `bindings.ini` read: its text, a table per context and the settings.
struct Config {
    /// As read ([`actions`]).
    #[allow(dead_code)]
    text: String,
    tables: [Table; 5],
    sensitivity: f32,
    sprint_mode: SprintMode,
    aim: AimSettings,
    /// A former stock file read as the new defaults.
    upgraded: bool,
}

impl Config {
    /// The file's text as larp reads it: a bad line, name, key, setting or
    /// setting's value refuses the whole file.
    fn parse(text: String) -> Result<Config, String> {
        let (text, upgraded) = match model::upgrade_stock(&text) {
            Some(new) => (new, true),
            None => (text, false),
        };
        let b = model::read(&text)?;
        let mut aim = AimSettings::default();
        let mut sensitivity = 0.045;
        for (n, v) in &b.settings {
            let bad = || format!("{n} = {v}: not a value it takes");
            match *n {
                "Sensitivity" => sensitivity = positive(v).ok_or_else(bad)?,
                "AimSensitivity" => aim.sensitivity = Some(positive(v).ok_or_else(bad)?),
                "NativeAim" => aim.native = flag(v).ok_or_else(bad)?,
                "InvertY" => aim.invert_y = flag(v).ok_or_else(bad)?,
                "MenuMouse" => aim.menus = flag(v).ok_or_else(bad)?,
                "VehicleCamera" => aim.vehicle_camera = AutoCenter::parse(v).ok_or_else(bad)?,
                "EntryMouse" => aim.entry_mouse = EntryMouse::parse(v).ok_or_else(bad)?,
                "StickDragRange" => {
                    aim.drag_range = positive(v).ok_or_else(bad)?.clamp(DRAG_RANGE_MIN, DRAG_RANGE_MAX)
                }
                "SprintMode" => {
                    SprintMode::parse(v).ok_or_else(bad)?;
                }
                _ => {}
            }
        }
        Ok(Config {
            tables: Context::ALL.map(|c| Table::of(&b, c)),
            sensitivity,
            sprint_mode: b.sprint_mode(),
            aim,
            upgraded,
            text,
        })
    }

    /// [`Config::parse`] for the start: what does not read is left out, a line on each such place,
    /// and the rest holds. (A file read again in play is still refused whole: the keys of before stay.)
    fn parse_at_start(text: String) -> Result<(Config, Vec<String>), String> {
        if let Ok(c) = Config::parse(text.clone()) {
            return Ok((c, Vec::new()));
        }
        let (kept, mut said) = model::without_bad_lines(&text);
        let mut good = String::new();
        for line in kept.lines() {
            match Config::parse(line.to_owned()) {
                Ok(_) => good.push_str(line),
                Err(e) => said.push(e),
            }
            good.push('\n');
        }
        Config::parse(good).map(|c| (c, said))
    }

    fn table(&self, ctx: Context) -> &Table {
        &self.tables[ctx as usize]
    }
}

/// The bindings now; `None`: off. Read at the first use, again at [`reload`].
static CONFIG: RwLock<Option<Arc<Config>>> = RwLock::new(None);
static LOADED: OnceLock<Option<AimSettings>> = OnceLock::new();
/// Keys held at a reload: ignored until let go.
static RELOADED: AtomicBool = AtomicBool::new(false);

/// The file larp reads (`LARP_MNK_BINDINGS`).
fn active_path() -> Option<PathBuf> {
    std::env::var_os("LARP_MNK_BINDINGS").filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn read_config(path: &Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Config::parse(text)
}

fn config() -> Option<Arc<Config>> {
    LOADED.get_or_init(|| {
        let path = active_path()?;
        let read = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display())).and_then(Config::parse_at_start);
        match read {
            Ok((c, said)) => {
                for s in said {
                    tracing::warn!("mouse and keyboard: bindings.ini: left out: {s}");
                }
                tracing::info!(
                    file = %path.display(),
                    sensitivity = c.sensitivity,
                    sprint = ?c.sprint_mode,
                    vehicle_camera = c.aim.vehicle_camera.as_str(),
                    "mouse and keyboard: on, as bindings.ini binds them (GTA V's keys; on foot, aiming, vehicle, \
                     aircraft and menu contexts)"
                );
                if c.upgraded {
                    tracing::info!("mouse and keyboard: the file is a former stock one: the new defaults, its settings kept");
                }
                let aim = c.aim;
                *CONFIG.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(c));
                Some(aim)
            }
            Err(e) => {
                tracing::warn!("mouse and keyboard: off, bindings.ini does not read: {e}");
                None
            }
        }
    });
    CONFIG.read().unwrap_or_else(|e| e.into_inner()).clone()
}

pub(crate) fn enabled() -> bool {
    config().is_some()
}

/// The cursor is hidden: mouse and keyboard on, F10 closed, the cursor held
/// at the window's centre for the look.
pub(crate) fn hides_cursor() -> bool {
    enabled() && !MENU_OPEN.load(Relaxed) && (crate::mouselook::captured() || mouse().centered)
}

#[derive(Default)]
struct Mouse {
    window: usize,
    velocity: [f32; 2],
    stick: [f32; 2],
    last: Option<Instant>,
    last_motion: Option<Instant>,
    centered: bool,
}

fn mouse() -> MutexGuard<'static, Mouse> {
    static STATE: OnceLock<Mutex<Mouse>> = OnceLock::new();
    STATE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// The cursor's displacement from the client area's centre, and the cursor
/// put back there; `None` without the focus, or with the cursor outside
/// the client area before the look has it.
fn recenter(hwnd: HWND, centered: bool) -> Option<[i32; 2]> {
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let mut cursor = POINT { x: 0, y: 0 };
    // SAFETY: plain Win32 queries on a window of this process.
    unsafe {
        if wm::GetClientRect(hwnd, &mut rect) == 0 || rect.right <= 0 || rect.bottom <= 0 {
            return None;
        }
        let mut top_left = POINT { x: 0, y: 0 };
        let mut bottom_right = POINT { x: rect.right, y: rect.bottom };
        if windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut top_left) == 0
            || windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut bottom_right) == 0
            || wm::GetCursorPos(&mut cursor) == 0
            || wm::GetForegroundWindow() != hwnd
        {
            return None;
        }
        // Not pulled from the title bar or outside before the look has it.
        if !centered
            && (cursor.x < top_left.x || cursor.x >= bottom_right.x || cursor.y < top_left.y || cursor.y >= bottom_right.y)
        {
            return None;
        }
        let center = POINT {
            x: top_left.x + (bottom_right.x - top_left.x) / 2,
            y: top_left.y + (bottom_right.y - top_left.y) / 2,
        };
        let delta = [cursor.x - center.x, cursor.y - center.y];
        if delta != [0, 0] && wm::SetCursorPos(center.x, center.y) == 0 {
            return None;
        }
        Some(delta)
    }
}

impl Mouse {
    fn update_look(&mut self, delta: [i32; 2], now: Instant, elapsed: Duration, sensitivity: f32) {
        if delta != [0, 0] {
            self.last_motion = Some(now);
            crate::mouselook::vehicle::note_mouse_motion();
        }
        if self.last_motion.is_none_or(|t| now.duration_since(t) >= Duration::from_millis(40)) {
            self.velocity = [0.0; 2];
            self.stick = [0.0; 2];
            return;
        }
        let seconds = elapsed.as_secs_f32().max(0.001);
        let weight = 1.0 - (-seconds / 0.020).exp();
        // Velocity filtered before it is limited: clamping bursts first
        // loses motion at low frame rates.
        for (v, d) in self.velocity.iter_mut().zip([delta[0] as f32, -(delta[1] as f32)]) {
            let target = d * sensitivity * 0.008 / seconds;
            *v += weight * (target - *v);
        }
        let length = self.velocity[0].hypot(self.velocity[1]);
        if length <= 0.001 {
            self.stick = [0.0; 2];
        } else {
            // Small movements past the controller's dead zone, direction kept.
            let gain = (0.24 + 0.76 * length.min(1.0)) / length;
            self.stick = self.velocity.map(|v| v * gain);
        }
    }
}

/// A dragged stick's output is lifted past the pad's dead zone (as the
/// mouse look's is); nearer the centre than `DRAG_REST` it rests.
const DRAG_DEAD_ZONE: f32 = 0.24;
const DRAG_REST: f32 = 0.02;
/// Getting in (a break-in and its hotwire, a carjack) holds the mouse at
/// most this long; past it the mouse looks again until that ends (a task the
/// log says ran on, never a camera stuck).
const ENTRY_MOUSE_MAX: Duration = Duration::from_secs(60);

/// A stick the mouse moves and leaves where it is (upstream larp's puzzle
/// drag, larpcity/larp 83cf82f): its position inside the rim, the mouse's
/// counts over `StickDragRange` from the centre to the rim.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Drag {
    position: [f32; 2],
    /// The furthest from the centre since it was centred, for the log.
    reach: f32,
}

impl Drag {
    /// The mouse moved `dx` right and `dy` down (counts); up is the stick's up.
    fn add(&mut self, dx: i32, dy: i32, range: f32) {
        let range = range.max(1.0);
        let p = [self.position[0] + dx as f32 / range, self.position[1] - dy as f32 / range];
        let length = p[0].hypot(p[1]);
        self.position = if length > 1.0 { p.map(|v| v / length) } else { p };
        self.reach = self.reach.max(length.min(1.0));
    }

    /// The stick as the pad gives it.
    fn stick(&self) -> [f32; 2] {
        let length = self.position[0].hypot(self.position[1]);
        if length < DRAG_REST {
            return [0.0; 2];
        }
        let lifted = DRAG_DEAD_ZONE + (1.0 - DRAG_DEAD_ZONE) * length.min(1.0);
        self.position.map(|v| v / length * lifted)
    }
}

/// What the mouse moves at a poll.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MouseOn {
    /// The camera (the look, or the right stick with `NativeAim = 0`).
    #[default]
    Look,
    /// The right stick, getting into a vehicle (`EntryMouse`).
    Entry,
    /// The right stick, `RightStickDrag` held.
    RightStick,
    /// The left stick, `LeftStickDrag` held.
    LeftStick,
}

impl MouseOn {
    /// What the mouse moves: a drag key held over getting in, the left's
    /// over the right's (getting in, held for a stick of each hand).
    fn of(entry: bool, right_key: bool, left_key: bool) -> Self {
        if left_key {
            Self::LeftStick
        } else if right_key {
            Self::RightStick
        } else if entry {
            Self::Entry
        } else {
            Self::Look
        }
    }
}

/// How long gas or brake is held during the hotwire before it counts as driving off.
const HOTWIRE_DRIVE_HOLD: Duration = Duration::from_millis(300);

/// The dragged sticks and getting in, between polls.
#[derive(Default)]
struct Drags {
    right: Drag,
    left: Drag,
    /// Since when getting in has held the mouse, and whether it ran past
    /// [`ENTRY_MOUSE_MAX`].
    entry_since: Option<Instant>,
    entry_spent: bool,
    /// The hotwire at the last poll (its sticks start at the centre).
    hotwiring: bool,
    on: MouseOn,
}

fn drags() -> MutexGuard<'static, Drags> {
    static DRAGS: OnceLock<Mutex<Drags>> = OnceLock::new();
    DRAGS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

impl Drags {
    /// The hotwire at this poll: where it starts, both dragged sticks start
    /// at the centre (not where the mouse left them on the way to the door).
    fn hotwire(&mut self, hotwiring: bool) {
        if hotwiring && !self.hotwiring {
            tracing::info!(
                right = format_args!("{:.2}", self.right.reach),
                "mouse and keyboard: the hotwire: the mouse moves the right stick from the centre, the camera holds"
            );
            self.right = Drag::default();
            self.left = Drag::default();
        }
        self.hotwiring = hotwiring;
    }

    /// Getting in now (`entering`, as `EntryMouse` takes it), held to
    /// [`ENTRY_MOUSE_MAX`].
    fn entry(&mut self, entering: bool, now: Instant) -> bool {
        match (entering, self.entry_since) {
            (false, _) => {
                self.entry_since = None;
                self.entry_spent = false;
            }
            (true, None) => self.entry_since = Some(now),
            (true, Some(since)) => {
                if !self.entry_spent && now.saturating_duration_since(since) >= ENTRY_MOUSE_MAX {
                    self.entry_spent = true;
                    tracing::warn!(
                        "mouse and keyboard: getting in has held the mouse {} s: it looks again until that ends",
                        ENTRY_MOUSE_MAX.as_secs()
                    );
                }
            }
        }
        entering && !self.entry_spent
    }

    /// One poll: the mouse's `counts` to the stick `on` names; each stick
    /// held while getting in (`entry`) or its key is, else centred. Returns
    /// the right and the left stick where dragged (`None`: not).
    fn step(
        &mut self,
        on: MouseOn,
        entry: bool,
        keys: [bool; 2],
        counts: (i32, i32),
        range: f32,
    ) -> (Option<[f32; 2]>, Option<[f32; 2]>) {
        match on {
            MouseOn::Entry | MouseOn::RightStick => self.right.add(counts.0, counts.1, range),
            MouseOn::LeftStick => self.left.add(counts.0, counts.1, range),
            MouseOn::Look => {}
        }
        if on != self.on {
            tracing::info!(from = ?self.on, to = ?on, "mouse and keyboard: the mouse moves {}", match on {
                MouseOn::Look => "the camera again",
                MouseOn::Entry => "the right stick while getting in with D held (a break-in, its hotwire, a carjack), the camera holds",
                MouseOn::RightStick => "the right stick (RightStickDrag), the camera holds",
                MouseOn::LeftStick => "the left stick (LeftStickDrag), the camera holds",
            });
            self.on = on;
        }
        let held = [entry || keys[0], entry || keys[1]];
        for (drag, held, name) in [(&mut self.right, held[0], "right"), (&mut self.left, held[1], "left")] {
            if !held && *drag != Drag::default() {
                tracing::info!(stick = name, reached = format_args!("{:.2}", drag.reach), "mouse and keyboard: a dragged stick centred");
                *drag = Drag::default();
            }
        }
        (held[0].then(|| self.right.stick()), held[1].then(|| self.left.stick()))
    }
}

/// Keys' stick ways (-1, 0 or 1 each) inside the rim: a diagonal on it.
fn on_rim(v: [f32; 2]) -> [f32; 2] {
    let length = v[0].hypot(v[1]);
    if length > 1.0 { v.map(|x| x / length) } else { v }
}

/// Where the player is, from the title's state: on a menu (its menus, map,
/// pause and loading screens), else by the seat, else on foot (aiming with
/// `aiming`).
///
/// A passenger (a mission's ride, a gunner's seat) aims and shoots as on
/// foot: the triggers are free of driving there, so the title aims on LT and
/// shoots on RT, and the left mouse button must be RT, not the driver's
/// drive-by RB (`[Vehicle]`), with which mouse fire did nothing in a
/// passenger seat. Darner's mouse (passenger: left RT, right LT) and the
/// vodka fork (only the driver's seat drives) do the same.
fn context_of(menu: bool, seat: Seat, aiming: bool) -> Context {
    if menu {
        return Context::Menu;
    }
    match seat {
        Seat::AircraftPilot => Context::Aircraft,
        Seat::Driver => Context::Vehicle,
        Seat::None | Seat::Passenger if aiming => Context::Aiming,
        Seat::None | Seat::Passenger => Context::OnFoot,
    }
}

/// The keys of `held` to ignore from a change of context (`from` to `to`)
/// until let go: those that press a button there, or run, that they did not
/// before. A stick way or trigger carries over (W held into a car drives).
fn swallowed_at_change(from: &Table, to: &Table, held: &[u8], cs: &ChordState) -> Vec<u8> {
    held.iter()
        .copied()
        .filter(|&k| {
            // A combo down carries over where the new table has it (its key then does the same
            // there); one it does not have is gone, and its key's single keys press anew.
            let (a, b) = (from.outputs_with(k, cs), to.outputs_with(k, &cs.carried(&to.chords())));
            (b.buttons != 0 || b.sprint) && (a.buttons, a.sprint) != (b.buttons, b.sprint)
        })
        .collect()
}

/// The poll's own state: the context of the last poll and the keys it
/// ignores until let go, and the combos down.
#[derive(Default)]
struct Poll {
    context: Option<Context>,
    swallowed: Vec<u8>,
    chords: ChordState,
}

fn poll_state() -> MutexGuard<'static, Poll> {
    static POLL: OnceLock<Mutex<Poll>> = OnceLock::new();
    POLL.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// The context of the last poll (`None`: off, or none yet).
#[allow(dead_code)] // The keybinding page's (crate::settings), wired on its own branch.
pub fn context() -> Option<Context> {
    poll_state().context
}

/// The pad mouse and keyboard make now, `keys` the keyboard's held keys as
/// the poll has them; `None` while off.
pub(super) fn sample(keys: &[KeyState]) -> Option<PadState> {
    let b = config()?;
    let now = Instant::now();
    let script = key_script_held(now);
    let mut m = mouse();
    // SAFETY: plain Win32 queries.
    let hwnd = unsafe { wm::GetForegroundWindow() };
    let mut pid = 0;
    unsafe { wm::GetWindowThreadProcessId(hwnd, &mut pid) };
    let live = !MENU_OPEN.load(Relaxed) && !hwnd.is_null() && pid == std::process::id();
    // The mouse buttons held now, a bit per virtual key, as the player's
    // primary and secondary (`GetAsyncKeyState` reads them unswapped).
    // SAFETY: plain Win32 queries.
    let physical = logical_buttons(
        [1u8, 2, 4, 5, 6]
            .into_iter()
            .filter(|vk| unsafe { GetAsyncKeyState((*vk).into()) } < 0)
            .fold(0u32, |v, vk| v | 1 << vk),
        unsafe { wm::GetSystemMetrics(wm::SM_SWAPBUTTON) } != 0,
    );
    let fire_keys = &b.table(Context::OnFoot).axes[1];
    let fire_down = fire_keys.iter().any(|&k| {
        keys.iter().any(|p| model::overlaps(k, p.virtual_key))
            || (k < 8 && (physical | LATCHED.load(Relaxed)) & (1 << k) != 0)
    });
    let fire_pressed = FIRE_HELD.swap(fire_down, Relaxed) != fire_down && fire_down;
    note_capture(live && crate::mouselook::installed() && crate::mouselook::menu_or_paused().is_none(), live, now);
    if !live {
        if fire_pressed {
            fire_lost(
                now,
                if MENU_OPEN.load(Relaxed) {
                    Some("F10's menu is open (it takes the input)".into())
                } else if cursor_over_ours() {
                    Some("the game window does not have the focus (another window is in front, the click is its)".into())
                } else {
                    None
                },
            );
        }
        crate::mouselook::set_captured(hwnd, false);
        *m = Mouse::default();
        *wheel() = Wheel::default();
        // A test's script goes on without the focus (not with F10 open).
        if MENU_OPEN.load(Relaxed) || script.is_none() {
            crate::mouselook::set_mouse_on_stick(false);
            *drags() = Drags::default();
            return Some(PadState::default());
        }
    }
    // The title's look takes the mouse 1:1 in the world.
    let look_hooked = crate::mouselook::installed() && crate::mouselook::menu_or_paused().is_none();
    // The cursor's displacement and the time since the last (the mouse as
    // the right stick: `NativeAim = 0`, the weapon wheel).
    let mut cursor: Option<([i32; 2], Duration)> = None;
    let ui = crate::mouselook::ui_mode();
    let mut ui_pad = PadState::default();
    // The keys and mouse buttons held now, as virtual keys.
    let mut pressed: Vec<u8> = Vec::new();
    if live {
        if m.window != hwnd as usize {
            *m = Mouse { window: hwnd as usize, ..Default::default() };
        }
        // The title's look takes the mouse 1:1 in the world; on its menus the
        // cursor is free, and on the weapon wheel the mouse is the stick.
        let native = look_hooked;
        crate::mouselook::set_captured(hwnd, native);
        let native = native && !crate::mouselook::radial_wheel_active();
        let elapsed = m.last.map_or(Duration::from_millis(8), |last| now.duration_since(last));
        if native {
            m.velocity = [0.0; 2];
            m.stick = [0.0; 2];
            m.centered = false;
            m.last = Some(now);
        } else if crate::mouselook::installed() && !crate::mouselook::captured() {
            // A menu: the cursor is the title's and the player's, not the look's.
            *m = Mouse { window: hwnd as usize, ..Default::default() };
        } else if elapsed >= Duration::from_millis(8) {
            let displacement = recenter(hwnd, m.centered);
            let delta = if m.centered { displacement.unwrap_or_default() } else { [0, 0] };
            m.centered = displacement.is_some();
            cursor = Some((delta, elapsed));
            m.last = Some(now);
        }
        // On the title's menus and map the mouse is theirs (`menumouse`): its
        // buttons and wheel are not the bindings'. Back in the world, a button
        // still held from a menu's click does nothing until let go; not after
        // a menu state shorter than [`UI_BLIP`] (no click was the menu's
        // there): a held fire goes on through a blink of the title's flags.
        let was_ui = UI_WAS_ON.swap(ui != UiMode::None, Relaxed);
        let mut ui_since = UI_SINCE.lock().unwrap_or_else(|e| e.into_inner());
        if ui != UiMode::None && !was_ui {
            forget_buttons();
            *wheel() = Wheel::default();
            *ui_since = Some(now);
        } else if ui == UiMode::None && was_ui {
            if swallow_after_ui(ui_since.take(), now) {
                SWALLOWED.store(physical, Relaxed);
            }
            forget_buttons();
        }
        drop(ui_since);
        let swallowed = SWALLOWED.fetch_and(physical, Relaxed) & physical;
        ui_pad = super::menumouse::pad(ui, physical);
        static START: OnceLock<Instant> = OnceLock::new();
        let ms = now.duration_since(*START.get_or_init(|| now)).as_millis() as u64;
        // A held trigger's pressure steps with the notches (`TriggerWheel`): the last poll's target.
        let steps = wheel().take_steps();
        if let Some(i) = trigger_wheel_on().then(|| trigger_wheel().target).flatten()
            && steps != 0
        {
            let level = trigger_wheel().nudge(i, steps);
            if let Some(skipped) = log_gate(&TRIGGER_LOG, now) {
                tracing::info!(trigger = if i == 0 { "LT" } else { "RT" }, level, skipped, "mouse and keyboard: trigger pressure from the wheel");
            }
        }
        let wheel_key = wheel().poll(ms);
        pressed.extend(keys.iter().map(|k| k.virtual_key));
        if ui == UiMode::None {
            pressed.extend([1u8, 2, 4, 5, 6].into_iter().filter(|&vk| {
                swallowed & (1 << vk) == 0 && (latched(vk) || physical & (1 << vk) != 0)
            }));
            pressed.extend(wheel_key);
        }
    }
    for k in script.unwrap_or_default() {
        if !pressed.contains(&k) {
            pressed.push(k);
        }
    }
    // Where the player is, and the keys held across a change of it that now
    // press another button: ignored until let go.
    let menu = ui != UiMode::None || crate::mouselook::title_paused().is_some() || crate::mouselook::map_active();
    let seat = if menu { Seat::None } else { crate::mouselook::vehicle::seat() };
    // The wheelchair: seated as its driver, played as on foot (`LARP_WHEELCHAIR_ON_FOOT`).
    let seat = if seat == Seat::Driver && crate::mouselook::vehicle::wheelchair_on_foot() && crate::mouselook::vehicle::in_wheelchair() {
        Seat::None
    } else {
        seat
    };
    let mut poll = poll_state();
    if RELOADED.swap(false, Relaxed) {
        poll.swallowed = pressed.clone();
        poll.chords.clear();
    }
    poll.swallowed.retain(|k| pressed.contains(k));
    let held_keys: Vec<u8> = pressed.iter().copied().filter(|k| !poll.swallowed.contains(k)).collect();
    let on_foot = b.table(Context::OnFoot);
    let aim_keys = &on_foot.axes[0];
    // The aim's own combos (`Shift+Mouse2`) count as the poll will find them.
    let down_combos = poll.chords.peek(&on_foot.chords(), &held_keys);
    let aiming = held_keys.iter().any(|p| {
        aim_keys.iter().any(|k| model::overlaps(*k, *p))
            && !down_combos.iter().any(|c| model::overlaps(c.key, *p))
    }) || on_foot.chord_axes[0].iter().any(|c| down_combos.contains(c));
    let ctx = context_of(menu, seat, aiming);
    let held_keys = match poll.context {
        Some(prev) if prev != ctx => {
            let new = swallowed_at_change(b.table(prev), b.table(ctx), &held_keys, &poll.chords);
            if matches!((prev, ctx), (Context::OnFoot, Context::Aiming) | (Context::Aiming, Context::OnFoot)) {
                tracing::debug!(from = ?prev, to = ?ctx, "mouse and keyboard: context");
            } else if let Some(skipped) = log_gate(&CONTEXT_LOG, now) {
                // Why a menu (the title's flag the layer read), and whether the title's
                // look still ran (a menu read while the title plays: the look runs on).
                let why = if ctx == Context::Menu { menu_why(ui) } else { "" };
                tracing::info!(
                    from = ?prev,
                    to = ?ctx,
                    ?seat,
                    why,
                    look_ran_ms_ago = ?crate::mouselook::look_ran_ms_ago(),
                    held_ignored = ?new.iter().map(|k| model::key_name(*k)).collect::<Vec<_>>(),
                    skipped,
                    "mouse and keyboard: context"
                );
            }
            poll.swallowed.extend(&new);
            held_keys.into_iter().filter(|k| !new.contains(k)).collect()
        }
        _ => held_keys,
    };
    if poll.context.is_none() {
        tracing::info!(context = ?ctx, ?seat, "mouse and keyboard: first context");
    }
    poll.context = Some(ctx);
    let table_chords = b.table(ctx).chords();
    poll.chords.step(&table_chords, &held_keys);
    let chords = poll.chords.clone();
    // Fire pressed where it does nothing: why, for the log.
    if fire_pressed {
        let fire_key = fire_keys.iter().copied().find(|&k| pressed.iter().any(|p| model::overlaps(k, *p)));
        // A click on a real menu is the menu's: logged only where the menu may be a
        // flag read in play (the title's look still running, or a flag not of a
        // pause or the map).
        let menu_in_play = || {
            let why = menu_why(ui);
            crate::mouselook::look_ran_ms_ago().is_some_and(|ms| ms <= 500)
                || !matches!(why, "pause_menu" | "frontend" | "user_pause" | "menu_pause" | "map" | "no_local_player")
        };
        let why = if ui != UiMode::None {
            menu_in_play().then(|| {
                format!("the title's {} has the mouse ({})", if ui == UiMode::Map { "map" } else { "menu" }, menu_why(ui))
            })
        } else if ctx == Context::Menu {
            menu_in_play().then(|| format!("the menu context ({})", menu_why(ui)))
        } else {
            match fire_key {
                None => Some("the fire button is held from a menu, ignored until let go".into()),
                Some(k) if poll.swallowed.contains(&k) => {
                    Some(format!("{} is held from before a change of context, ignored until let go", model::key_name(k)))
                }
                Some(k) if b.table(ctx).outputs_with(k, &chords) == Outputs::default() => {
                    Some(format!("{} is bound to nothing in {ctx:?}", model::key_name(k)))
                }
                Some(_) => None,
            }
        };
        if let Some(why) = why {
            fire_lost_in(now, why, ctx, seat, ui);
        }
    }
    drop(poll);
    let held = |vk: u8| held_keys.iter().any(|p| model::overlaps(vk, *p));
    let t = b.table(ctx);
    let r = t.resolve(&held_keys, &chords);
    let axes = r.axes.map(|a| f32::from(u8::from(a)));
    let trigger_levels = if trigger_wheel_on() {
        trigger_wheel().update([axes[0] != 0.0, axes[1] != 0.0], ctx, now)
    } else {
        [axes[0], axes[1]]
    };
    let moving = axes[2..6].iter().any(|a| *a != 0.0);
    let sprint_wanted = ctx.on_foot() && moving && r.sprint;
    // The first-person key: each press switches the view (not on the
    // title's menus, where no context binds it by default).
    static FIRST_PERSON_HELD: AtomicBool = AtomicBool::new(false);
    let mut first_person = ctx != Context::Menu && r.first_person;
    // Vehicle views (off by default): while driving, the on-foot first-person key is the
    // next-view key, unless the vehicle's own bindings use that key for something.
    if !first_person && matches!(ctx, Context::Vehicle | Context::Aircraft) && crate::settings::vehcam::on() {
        let foot = b.table(Context::OnFoot);
        if !foot.first_person.iter().any(|k| t.uses(*k)) {
            first_person = foot.resolve(&held_keys, &chords).first_person;
        }
    }
    if FIRST_PERSON_HELD.swap(first_person, Relaxed) != first_person && first_person && !crate::settings::vehcam::key() {
        crate::settings::firstperson::toggle();
    }
    let sprint_buttons = lock_sprint().step(sprint_wanted, now, b.sprint_mode);
    // Getting into a vehicle, and the drag keys: the mouse moves a stick and
    // the camera holds (the look takes none of the mouse and holds the
    // title's own look still).
    // Read for D's hold of the mouse while getting in.
    let mut vehicle_entry = if menu {
        crate::mouselook::vehicle::Entry::default()
    } else {
        crate::mouselook::vehicle::entry()
    };
    // Gas or brake held a moment while getting in is still read (a hotwire's task stays all
    // drive long in a hotwired car; a carjack's flag can too): the player drives, so this
    // seating's hold is over and the mouse moves the camera.
    {
        static PEDALS_SINCE: Mutex<Option<Instant>> = Mutex::new(None);
        let mut since = PEDALS_SINCE.lock().unwrap_or_else(|e| e.into_inner());
        if vehicle_entry.active() && ctx == Context::Vehicle && (axes[0] != 0.0 || axes[1] != 0.0) {
            if now.saturating_duration_since(*since.get_or_insert(now)) >= HOTWIRE_DRIVE_HOLD {
                crate::mouselook::vehicle::hotwire_over();
                vehicle_entry.hotwiring = false;
                vehicle_entry.entering = false;
                vehicle_entry.jacking = false;
            }
        } else {
            *since = None;
        }
    }
    // Getting in (a carjack, a break-in, its hotwire) holds the camera and gives the mouse
    // to the right stick only while `MoveRight` (D) is held (user 12-09: "when d is clicked
    // camera is blocked and instead of moving it move the carjacking"). D still pushes the
    // left stick as ever (the hotwire's left gauge: pl1 "mouse + D"). An `EntryMouse` left in
    // a bindings file by an older build is read, not used.
    let entry_key = axes[3] != 0.0;
    let entering = !menu && vehicle_entry.active() && entry_key;
    let drag_keys = [!menu && r.right_drag, !menu && r.left_drag];
    let mut d = drags();
    d.hotwire(entering && vehicle_entry.hotwiring);
    let entry = d.entry(entering, now);
    let on = if crate::mouselook::radial_wheel_active() {
        MouseOn::Look
    } else {
        MouseOn::of(entry, drag_keys[0], drag_keys[1])
    };
    let counts = if look_hooked {
        crate::mouselook::set_mouse_on_stick(on != MouseOn::Look);
        if on != MouseOn::Look { crate::mouselook::take_stick_counts() } else { (0, 0) }
    } else {
        crate::mouselook::set_mouse_on_stick(false);
        match cursor {
            Some((delta, _)) if on != MouseOn::Look => (delta[0], delta[1]),
            _ => (0, 0),
        }
    };
    if let Some((delta, elapsed)) = cursor {
        m.update_look(if on == MouseOn::Look { delta } else { [0, 0] }, now, elapsed, b.sensitivity);
    }
    let (right_drag, left_drag) = d.step(on, entry, drag_keys, counts, b.aim.drag_range);
    drop(d);
    // Keys over the mouse while one is held.
    let move_keys = [axes[3] - axes[2], axes[5] - axes[4]];
    let left = if move_keys != [0.0; 2] { move_keys } else { left_drag.unwrap_or_default() };
    let look_keys = [axes[7] - axes[6], axes[9] - axes[8]];
    let right = if look_keys != [0.0; 2] {
        on_rim(look_keys)
    } else {
        right_drag.unwrap_or(m.stick)
    };
    let keyed = r.buttons;
    // Focus: Ctrl+C or Shift+C press both sticks in (L3 + R3).
    let modifier = held(0x10) || held(0x11);
    let stick_key = r.buttons & RIGHT_STICK != 0;
    let modifier_bits = t
        .buttons
        .iter()
        .filter(|(vk, _)| held(*vk) && !chords.blocks(*vk) && (model::overlaps(*vk, 0x10) || model::overlaps(*vk, 0x11)))
        .fold(0, |v, (_, bit)| v | bit);
    let keyed = lock_focus().step(keyed, modifier_bits, modifier, !menu && stick_key, now);
    let sprint_buttons = if focus_latched() { 0 } else { sprint_buttons };
    Some(PadState {
        buttons: ui_pad.buttons | keyed | sprint_buttons,
        left_trigger: trigger_levels[0].max(ui_pad.left_trigger),
        right_trigger: trigger_levels[1].max(ui_pad.right_trigger),
        left_x: left[0],
        left_y: left[1],
        right_x: right[0],
        right_y: right[1],
    })
}

/// Focus (L3 + R3, both sticks in) from the keyboard: a modifier (Ctrl or Shift)
/// with the right stick's key (C). User 12-09: a tester was stuck in a quest
/// that asks for focus; on foot Shift only runs while moving and Ctrl is B, so no
/// key pressed the left stick standing still.
///
/// Both sticks go in together, after [`FOCUS_GAP`] with neither (C held alone
/// first is the right stick already in; the title wants both pressed at once).
/// A modifier's own buttons (Ctrl's B) wait [`FOCUS_WAIT`] after it goes down,
/// so Ctrl then C does not crouch first, and stay out until the modifier is let
/// go once it made focus.
#[derive(Default)]
struct Focus {
    /// Since when the modifier has been held.
    modifier_since: Option<Instant>,
    /// Since when the chord has been held.
    chord_since: Option<Instant>,
    /// The chord was made while this modifier hold lasts.
    latched: bool,
}

const FOCUS_GAP: Duration = Duration::from_millis(60);
const FOCUS_WAIT: Duration = Duration::from_millis(150);

static FOCUS_LATCHED: AtomicBool = AtomicBool::new(false);

impl Focus {
    /// The keyed buttons with focus applied: `keyed` (all held keys' buttons),
    /// `modifier_bits` (those of held Ctrl / Shift keys), `modifier` (Ctrl or
    /// Shift held), `stick_key` (the right stick's key held, not on a menu).
    fn step(&mut self, keyed: u32, modifier_bits: u32, modifier: bool, stick_key: bool, now: Instant) -> u32 {
        if !modifier {
            *self = Focus::default();
            FOCUS_LATCHED.store(false, Relaxed);
            return keyed;
        }
        let since = *self.modifier_since.get_or_insert(now);
        if stick_key {
            self.latched = true;
            FOCUS_LATCHED.store(true, Relaxed);
            let chord = *self.chord_since.get_or_insert(now);
            let rest = keyed & !modifier_bits & !(LEFT_STICK | RIGHT_STICK);
            return if now.saturating_duration_since(chord) < FOCUS_GAP { rest } else { rest | LEFT_STICK | RIGHT_STICK };
        }
        self.chord_since = None;
        if self.latched || now.saturating_duration_since(since) < FOCUS_WAIT {
            keyed & !modifier_bits
        } else {
            keyed
        }
    }
}

fn lock_focus() -> MutexGuard<'static, Focus> {
    static FOCUS: OnceLock<Mutex<Focus>> = OnceLock::new();
    FOCUS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Focus took this modifier hold: Shift's run stays out too.
fn focus_latched() -> bool {
    FOCUS_LATCHED.load(Relaxed)
}

/// A sprint click starts this long after the player starts moving (the
/// stick already pushed when the game sees it in), and holds this long.
const SPRINT_DELAY: Duration = Duration::from_millis(60);
const SPRINT_CLICK: Duration = Duration::from_millis(120);
/// `tap`: A pressed this long, then let go this long, over and over.
const SPRINT_TAP_ON: Duration = Duration::from_millis(70);
const SPRINT_TAP_OFF: Duration = Duration::from_millis(90);

/// Sprint as the pad does it, while the player moves with a sprint key held
/// (never standing still, where the stick's click is another action).
#[derive(Default)]
struct Sprint {
    /// Since when sprint has been wanted.
    since: Option<Instant>,
}

impl Sprint {
    /// The pad buttons sprint presses now.
    fn step(&mut self, wanted: bool, now: Instant, mode: SprintMode) -> u32 {
        if !wanted {
            self.since = None;
            return 0;
        }
        let since = *self.since.get_or_insert(now);
        let t = now.duration_since(since);
        match mode {
            SprintMode::Click => {
                if t >= SPRINT_DELAY && t < SPRINT_DELAY + SPRINT_CLICK {
                    LEFT_STICK
                } else {
                    0
                }
            }
            SprintMode::HoldLs => LEFT_STICK,
            SprintMode::HoldA => A,
            SprintMode::TapA => {
                let period = (SPRINT_TAP_ON + SPRINT_TAP_OFF).as_micros();
                if t.as_micros() % period < SPRINT_TAP_ON.as_micros() { A } else { 0 }
            }
        }
    }
}

fn lock_sprint() -> MutexGuard<'static, Sprint> {
    static SPRINT: OnceLock<Mutex<Sprint>> = OnceLock::new();
    SPRINT.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// The mouse was the menus' at the last poll.
static UI_WAS_ON: AtomicBool = AtomicBool::new(false);
/// Since when the mouse has been the menus'.
static UI_SINCE: Mutex<Option<Instant>> = Mutex::new(None);
/// A menu state shorter than this lets a held mouse button go on in the world.
const UI_BLIP: Duration = Duration::from_millis(150);

/// Whether the mouse buttons held as the menus (since `since`) let the mouse
/// go at `now` are ignored until let go: only after a menu that lasted, where
/// the click was the menu's; not after a blink of the title's flags, where a
/// held fire is the player's in the world.
fn swallow_after_ui(since: Option<Instant>, now: Instant) -> bool {
    since.is_none_or(|t| now.saturating_duration_since(t) >= UI_BLIP)
}

/// The mouse buttons as the player's primary and secondary: with the
/// buttons swapped in Windows (a left-handed mouse) the physical right one is
/// `Mouse1`, as the window's messages already have it.
fn logical_buttons(physical: u32, swapped: bool) -> u32 {
    if !swapped {
        return physical;
    }
    let (left, right) = (physical & (1 << 1), physical & (1 << 2));
    (physical & !(0b110)) | (left << 1) | (right >> 1)
}

/// A fire key (RT on foot: `Mouse1`) held at the last poll.
static FIRE_HELD: AtomicBool = AtomicBool::new(false);

/// One log line per `LOG_GAP` at most per gate; the lines left out are
/// counted into the next one.
const LOG_GAP: Duration = Duration::from_millis(250);
const FIRE_LOG_GAP: Duration = Duration::from_secs(2);
static CONTEXT_LOG: Mutex<(Option<Instant>, u32)> = Mutex::new((None, 0));
static TRIGGER_LOG: Mutex<(Option<Instant>, u32)> = Mutex::new((None, 0));
static CAPTURE_LOG: Mutex<(Option<Instant>, u32)> = Mutex::new((None, 0));
static FIRE_LOG: Mutex<(Option<Instant>, u32)> = Mutex::new((None, 0));

/// Whether a line may go out now (`Some`: the lines left out since the last).
fn log_gate(gate: &Mutex<(Option<Instant>, u32)>, now: Instant) -> Option<u32> {
    log_gate_gap(gate, now, LOG_GAP)
}

fn log_gate_gap(gate: &Mutex<(Option<Instant>, u32)>, now: Instant, gap: Duration) -> Option<u32> {
    let mut g = gate.lock().unwrap_or_else(|e| e.into_inner());
    if g.0.is_some_and(|t| now.saturating_duration_since(t) < gap) {
        g.1 = g.1.saturating_add(1);
        return None;
    }
    g.0 = Some(now);
    Some(std::mem::take(&mut g.1))
}

/// Why the layer reads a menu now: the title's flag or screen (`map`,
/// `frontend`, `user_pause`, `menu_pause`, `sys_pause`, `no_local_player`,
/// `pause_menu`, `shop_menu`, `extra_pause`, `modal`), or `?`.
fn menu_why(ui: UiMode) -> &'static str {
    if ui == UiMode::Map || crate::mouselook::map_active() {
        return "map";
    }
    crate::mouselook::title_paused().unwrap_or("?")
}

/// The mouse captured for the look (`captured`) at the last poll.
static CAPTURE_WAS: AtomicBool = AtomicBool::new(false);

/// A change of the mouse's capture for the look, logged when a menu did not
/// make it (a menu's is the context line's): the focus, F10.
fn note_capture(captured: bool, live: bool, now: Instant) {
    if CAPTURE_WAS.swap(captured, Relaxed) == captured {
        return;
    }
    let why = if captured {
        "the mouse aims again"
    } else if MENU_OPEN.load(Relaxed) {
        "the mouse is let go: F10's menu"
    } else if !live {
        "the mouse is let go: the game window lost the focus"
    } else {
        return;
    };
    if let Some(skipped) = log_gate(&CAPTURE_LOG, now) {
        tracing::info!(skipped, "mouse and keyboard: {why}");
    }
}

/// The cursor is over a window of this process.
fn cursor_over_ours() -> bool {
    let mut at = POINT { x: 0, y: 0 };
    let mut pid = 0;
    // SAFETY: plain Win32 queries.
    unsafe {
        if wm::GetCursorPos(&mut at) == 0 {
            return false;
        }
        let w = wm::WindowFromPoint(at);
        if w.is_null() {
            return false;
        }
        wm::GetWindowThreadProcessId(w, &mut pid);
    }
    pid == std::process::id()
}

/// Fire pressed while the game window is not the input's: why (`None`: not
/// the game's click).
fn fire_lost(now: Instant, why: Option<String>) {
    if let Some(why) = why
        && let Some(skipped) = log_gate_gap(&FIRE_LOG, now, FIRE_LOG_GAP)
    {
        tracing::info!(skipped, "mouse and keyboard: fire pressed, nothing shoots: {why}");
    }
}

/// Fire pressed where it does nothing in the world: why, and where.
fn fire_lost_in(now: Instant, why: String, ctx: Context, seat: Seat, ui: UiMode) {
    if let Some(skipped) = log_gate_gap(&FIRE_LOG, now, FIRE_LOG_GAP) {
        tracing::info!(
            context = ?ctx,
            ?seat,
            ?ui,
            look_ran_ms_ago = ?crate::mouselook::look_ran_ms_ago(),
            wheel = crate::mouselook::radial_wheel_active(),
            skipped,
            "mouse and keyboard: fire pressed, nothing shoots: {why}"
        );
    }
}
/// Mouse buttons held since a menu let the mouse go: ignored until let go.
static SWALLOWED: AtomicU32 = AtomicU32::new(0);

/// The windows' message handler (`larp_gpu::on_window_input`): mouse
/// buttons and the wheel noted, the buttons forgotten with the focus, and
/// the cursor hidden over the client area while the look holds it. Every
/// message but a hidden cursor's goes on to the window as before.
pub(crate) fn window_message(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> Option<isize> {
    if !enabled() {
        return None;
    }
    crate::mouselook::window_message(hwnd, message, lparam);
    // The title's menus and map: the cursor shows and is theirs.
    let ui = crate::mouselook::ui_mode();
    if ui != UiMode::None {
        match message {
            wm::WM_SETCURSOR if (lparam & 0xFFFF) as u32 == wm::HTCLIENT => {
                // SAFETY: plain Win32 calls on the window's thread; a system cursor.
                unsafe { wm::SetCursor(wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW)) };
                return Some(1);
            }
            wm::WM_KILLFOCUS => forget_buttons(),
            _ => {
                super::menumouse::window_message(ui, hwnd, message, wparam, lparam);
            }
        }
        return None;
    }
    match message {
        wm::WM_MOUSEWHEEL => wheel_scroll(hwnd, i32::from((wparam >> 16) as u16 as i16)),
        wm::WM_KILLFOCUS => forget_buttons(),
        wm::WM_SETCURSOR if (lparam & 0xFFFF) as u32 == wm::HTCLIENT && hides_cursor() => {
            // SAFETY: a plain Win32 call on the window's thread.
            unsafe { wm::SetCursor(std::ptr::null_mut()) };
            return Some(1);
        }
        _ => {
            note_button(message, wparam);
        }
    }
    None
}

// ---- The keybinding page's side ----

/// Every action the keybinding page lists (by context, with the title's
/// Default-scheme labels), with its default keys, the keys bound now (the
/// file larp reads) and the key its PC icon shows ([`icons_on`]: then kept
/// on it). Empty while mouse and keyboard is off.
#[allow(dead_code)] // The keybinding page's (crate::settings), wired on its own branch.
pub fn actions() -> Vec<ActionKeys> {
    let Some(cfg) = config() else { return Vec::new() };
    model::actions_in(&cfg.text).unwrap_or_default()
}

/// Whether the PC key icons are on (`LARP_PC_ICONS`): the file larp reads
/// is then made from the player's, each icon's key kept on its button.
#[allow(dead_code)] // The keybinding page's (crate::settings), wired on its own branch.
pub fn icons_on() -> bool {
    std::env::var_os("LARP_PC_ICONS").is_some_and(|v| !v.is_empty())
}

/// The player's own file, where a change is written: `LARP_MNK_BINDINGS_USER`
/// (the launcher's, beside the exe), else the one a made file names (`#
/// source:`, `larp pc-icons`), else the file larp reads (`LARP_MNK_BINDINGS`).
/// `None` while no file is given.
#[allow(dead_code)] // The keybinding page's (crate::settings), wired on its own branch.
pub fn bindings_file() -> Option<PathBuf> {
    if let Some(user) = std::env::var_os("LARP_MNK_BINDINGS_USER").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(user));
    }
    let active = active_path()?;
    if let Ok(text) = std::fs::read_to_string(&active)
        && let Some(source) = model::made_from(&text)
    {
        return Some(PathBuf::from(source));
    }
    Some(active)
}

/// A key or combo as `bindings.ini` writes it, from any spelling (`shift + x`: `Shift+X`).
#[allow(dead_code)] // The keybinding page's (crate::settings), wired on its own branch.
pub fn entry_name(text: &str) -> Option<String> {
    model::entry_name(text)
}

/// A key's name as `bindings.ini` writes it (`Space`, `Mouse1`, `W`).
#[allow(dead_code)] // The keybinding page's (crate::settings), wired on its own branch.
pub fn key_name(vk: u8) -> String {
    model::key_name(vk)
}

/// The virtual key a name stands for (any case; `0x..` codes too).
#[allow(dead_code)] // The keybinding page's (crate::settings), wired on its own branch.
pub fn key_from_name(name: &str) -> Option<u8> {
    model::vk(name)
}

/// Binds the action `id` ([`ActionKeys::id`]: `<context>.<name>`, as
/// `OnFoot.A` or `Vehicle.RT`) to `keys` (key names or combos such as `Shift+X`; none: nothing there),
/// in its context's section of the player's file ([`bindings_file`]; made
/// from the defaults when missing), and applies it now ([`reload`]). With
/// the PC key icons on, the file larp reads is made again from the player's,
/// the icons shown now kept (they show the player's keys from the next
/// start, [`restart_needed`]); a key another button's icon shows there is
/// refused (it would not hold), saying which. Nothing is written when the
/// result would not read.
#[allow(dead_code)] // The keybinding page's (crate::settings), wired on its own branch.
pub fn set_binding(id: &str, keys: &[&str]) -> Result<(), String> {
    let action = model::action(id).ok_or_else(|| format!("no action {id}"))?;
    let keys = keys
        .iter()
        .map(|k| model::Entry::parse(k).map(|e| e.name()))
        .collect::<Result<Vec<_>, _>>()?;
    if let Some((layout, mode)) = icons_shown() {
        // A combo (`Shift+X`) is no icon's key: only a single key can take one's.
        for k in keys.iter().filter(|k| !k.contains('+')) {
            if let Some((button, shown)) = model::icon_holding(&layout, action.context, action.name, k, mode) {
                return Err(icon_refusal(&layout, action.context, button, shown));
            }
        }
    }
    edit(|text| model::set_keys(text, Some(action.context), action.name, &keys))
}

/// The icons the file larp reads keeps keys for (a made one: `Some`), and
/// its run mode.
fn icons_shown() -> Option<(model::Layout, SprintMode)> {
    let text = std::fs::read_to_string(active_path()?).ok()?;
    let layout = model::Layout::from_made(&text)?;
    let mode = model::read(&text).map(|b| b.sprint_mode()).unwrap_or_default();
    Some((layout, mode))
}

/// Why a key `shown` on the icon of `button` cannot go to another action in
/// `ctx`, for the player.
fn icon_refusal(layout: &model::Layout, ctx: Context, button: &str, shown: &str) -> String {
    let theirs = model::ACTIONS
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(button) && ctx.chain().contains(&Some(a.context)))
        .or_else(|| model::ACTIONS.iter().find(|a| a.name.eq_ignore_ascii_case(button)))
        .map_or(button, |a| a.label);
    let player = bindings_file()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .map(|t| model::Layout::of(Some(&t)));
    if player.is_some_and(|p| p.key(button) != layout.key(button)) {
        format!("{shown} is on the PC icon of {theirs} until the next start, so it stays there until then")
    } else {
        format!("{shown} is the PC icon key of {theirs}: give {theirs} another key first")
    }
}

/// Every setting of the bindings file with its value (the file larp
/// reads), the values it takes and what they do, for a page. Change one
/// with [`set_setting`]. Empty while mouse and keyboard is off.
#[allow(dead_code)] // The keybinding page's (crate::settings), wired on its own branch.
pub fn settings() -> Vec<SettingInfo> {
    let Some(cfg) = config() else { return Vec::new() };
    model::settings_in(&cfg.text).unwrap_or_default()
}

/// Sets a setting of the player's file (`Sensitivity`, `AimSensitivity`,
/// `InvertY`, `NativeAim`, `MenuMouse`, `SprintMode`, `VehicleCamera`) and
/// applies it now ([`reload`]; [`restart_needed`] says what waits for the
/// next start).
#[allow(dead_code)] // The keybinding page's (crate::settings), wired on its own branch.
pub fn set_setting(name: &str, value: &str) -> Result<(), String> {
    let name = model::SETTINGS
        .into_iter()
        .find(|s| s.eq_ignore_ascii_case(name.trim()))
        .ok_or_else(|| format!("no setting {name}"))?;
    edit(|text| model::set_setting(text, name, value.trim()))
}

/// The player's file changed by `change`, written, the file larp reads made
/// again from it when it is a made one, and both applied.
#[allow(dead_code)] // The keybinding page's (crate::settings), wired on its own branch.
fn edit(change: impl FnOnce(&str) -> String) -> Result<(), String> {
    let file = bindings_file().ok_or("mouse and keyboard is off (no LARP_MNK_BINDINGS)")?;
    let old = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => model::DEFAULTS.to_string(),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    let new = change(&model::upgrade_stock(&old).unwrap_or(old));
    Config::parse(new.clone()).map_err(|e| format!("not written, it would not read: {e}"))?;
    std::fs::write(&file, &new).map_err(|e| format!("{}: {e}", file.display()))?;
    if let Some(active) = active_path().filter(|a| *a != file) {
        // The icons shown now (made at the start) keep their keys until the next.
        let shown = std::fs::read_to_string(&active).ok().and_then(|t| model::Layout::from_made(&t));
        if let Some(layout) = shown {
            let name = file.display().to_string();
            let remade = model::with_layout_keys(Some(&new), &name, Some(&name), &layout);
            std::fs::write(&active, &remade.text).map_err(|e| format!("{}: {e}", active.display()))?;
        } else {
            tracing::warn!(
                written = %file.display(),
                read = %active.display(),
                "mouse and keyboard: the file written is not the one larp reads; the change waits"
            );
        }
    }
    reload()
}

/// Reads the bindings file again (`LARP_MNK_BINDINGS`) and applies it now:
/// the keys of every context, `Sensitivity`, `SprintMode`,
/// `AimSensitivity`, `InvertY` and `VehicleCamera` (`auto` and `off` only
/// when the driving camera's hook is in: it was not `on` at the start).
/// `NativeAim` and `MenuMouse` wait for the next start ([`restart_needed`]).
/// Keys held now are ignored until let go. A file that does not read
/// changes nothing (`Err`: why).
#[allow(dead_code)] // The keybinding page's (crate::settings), wired on its own branch.
pub fn reload() -> Result<(), String> {
    let path = active_path().ok_or("mouse and keyboard is off (no LARP_MNK_BINDINGS)")?;
    let new = read_config(&path)?;
    let _ = config();
    crate::mouselook::set_aim(new.aim.sensitivity, new.aim.invert_y);
    crate::mouselook::vehicle::set_mode(new.aim.vehicle_camera);
    tracing::info!(
        file = %path.display(),
        sensitivity = new.sensitivity,
        sprint = ?new.sprint_mode,
        vehicle_camera = new.aim.vehicle_camera.as_str(),
        "mouse and keyboard: bindings.ini read again, applied"
    );
    *CONFIG.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(new));
    RELOADED.store(true, Relaxed);
    Ok(())
}

/// What of the file now waits for the next start: `NativeAim` and
/// `MenuMouse` changed since it, `VehicleCamera` other than `on` without the
/// hook, the PC key icons when the player's keys are no longer the ones they
/// show, `ButtonPrompts` asking for other buttons than shown, or mouse and
/// keyboard off at the start.
#[allow(dead_code)] // The keybinding page's (crate::settings), wired on its own branch.
pub fn restart_needed() -> Vec<&'static str> {
    let Some(now) = config() else { return Vec::new() };
    let Some(Some(start)) = LOADED.get() else { return vec!["mouse and keyboard (off at the start)"] };
    let mut out = Vec::new();
    if icons_on()
        && let Some(made) = std::env::var_os("LARP_PC_ICONS").and_then(|d| larp_pc_icons::Made::read(Path::new(&d)))
        && let Some(player) = bindings_file().and_then(|f| std::fs::read_to_string(f).ok())
        && !made.shows(&larp_pc_icons::Shown::of(Some(&player)))
    {
        out.push("PC key icons");
    }
    if now.aim.native != start.native {
        out.push("NativeAim");
    }
    if now.aim.menus != start.menus {
        out.push("MenuMouse");
    }
    if now.aim.vehicle_camera != AutoCenter::On && !crate::mouselook::vehicle::hooked() {
        out.push("VehicleCamera");
    }
    // The launcher reads `ButtonPrompts` at the start (keyboard: the PC key icons made,
    // controller: the game's own buttons); a choice this run's icons do not show waits.
    if let Some(player) = bindings_file().and_then(|f| std::fs::read_to_string(f).ok())
        && let Ok(b) = model::read(&player)
        && let Some(prompts) = b.setting("ButtonPrompts")
        && match prompts.trim().to_ascii_lowercase().as_str() {
            "keyboard" => !icons_on(),
            "controller" => icons_on(),
            _ => false,
        }
    {
        out.push("ButtonPrompts");
    }
    out
}

// ---- Scripted keys for tests ----

/// Keys held on a timetable, `LARP_MNK_SCRIPT=<file>`, for runs nobody
/// plays: as if typed, through the bindings and their contexts, whether the
/// game window has the focus or not. One step a line, `#` starts a comment:
///
/// ```text
/// <when> <what>
/// <when>: <seconds>s since the process started
///         | d<draws>: once the host draws <draws> a frame or more over a
///           second (the world, not a loading screen)
///         | +<seconds>s: that long after the step above happened
/// <what>: down <key> | up <key>
///         | press <key> [<ms>]   down, held <ms> (150), up
///         | move <dx> <dy>       the mouse moved (counts, as raw input's:
///                                right and down positive)
/// ```
///
/// Keys are `bindings.ini`'s names (`W`, `Space`, `Esc`, `Mouse1`). Steps
/// happen in file order, each at the first poll at or after its moment. A
/// bad line refuses the whole script.
struct KeyScript {
    started: Instant,
    steps: Vec<KeyStep>,
    next: usize,
    /// When the last step happened.
    last: Option<Instant>,
    held: Vec<u8>,
    releases: Vec<(Instant, u8)>,
    /// The host's draws a frame over the last second or more, and when, with
    /// the draws and frames then, it was last measured.
    draw_rate: (f64, Instant, u64, u64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum KeyWhen {
    Seconds(Duration),
    Draws(u64),
    After(Duration),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum KeyWhat {
    Down(u8),
    Up(u8),
    Press(u8, Duration),
    Move(i32, i32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct KeyStep {
    when: KeyWhen,
    what: KeyWhat,
}

fn seconds(word: &str) -> Option<Duration> {
    word.strip_suffix('s')?
        .parse::<f64>()
        .ok()
        .filter(|s| *s >= 0.0)
        .and_then(|s| Duration::try_from_secs_f64(s).ok())
}

/// The steps of a key script, or the first bad line (from 1) and what is
/// wrong.
fn parse_key_script(text: &str) -> Result<Vec<KeyStep>, (usize, String)> {
    let mut steps = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let words: Vec<&str> = line.split('#').next().unwrap_or_default().split_whitespace().collect();
        let Some((first, rest)) = words.split_first() else { continue };
        let bad = |why: String| (i + 1, why);
        let when = if let Some(after) = first.strip_prefix('+') {
            KeyWhen::After(seconds(after).ok_or_else(|| bad(format!("bad time `{first}`")))?)
        } else if let Some(draws) = first.strip_prefix('d') {
            KeyWhen::Draws(draws.parse().map_err(|_| bad(format!("bad draw count `{first}`")))?)
        } else {
            KeyWhen::Seconds(seconds(first).ok_or_else(|| bad(format!("`{first}` is no time")))?)
        };
        let key = |k: &str| model::vk(k).ok_or_else(|| bad(format!("`{k}` is no key")));
        let what = match rest {
            ["down", k] => KeyWhat::Down(key(*k)?),
            ["up", k] => KeyWhat::Up(key(*k)?),
            ["press", k] => KeyWhat::Press(key(*k)?, Duration::from_millis(150)),
            ["press", k, ms] => {
                let ms = ms.parse::<u64>().ok().filter(|ms| *ms > 0).ok_or_else(|| bad(format!("`{ms}` is no hold")))?;
                KeyWhat::Press(key(*k)?, Duration::from_millis(ms))
            }
            ["move", dx, dy] => {
                let count = |c: &str| c.parse::<i32>().ok().filter(|c| c.unsigned_abs() <= 100_000);
                match (count(dx), count(dy)) {
                    (Some(dx), Some(dy)) => KeyWhat::Move(dx, dy),
                    _ => return Err(bad(format!("`{dx} {dy}` is no mouse motion"))),
                }
            }
            _ => return Err(bad("not a step (down, up, press, move)".into())),
        };
        steps.push(KeyStep { when, what });
    }
    Ok(steps)
}

impl KeyScript {
    fn new(steps: Vec<KeyStep>, started: Instant) -> Self {
        Self {
            started,
            steps,
            next: 0,
            last: None,
            held: Vec::new(),
            releases: Vec::new(),
            draw_rate: (0.0, started, 0, 0),
        }
    }

    /// Brings the script up to `now` (`frame` frames begun, `draws` draws
    /// run): releases first, then every step due, in order. Returns the keys
    /// held.
    fn advance(&mut self, now: Instant, frame: u64, draws: u64) -> Vec<u8> {
        let held = &mut self.held;
        self.releases.retain(|&(at, k)| {
            let due = at <= now;
            if due {
                held.retain(|h| *h != k);
            }
            !due
        });
        let (_, since, drawn, frames) = self.draw_rate;
        if now.saturating_duration_since(since) >= Duration::from_secs(1) {
            let rate = draws.saturating_sub(drawn) as f64 / frame.saturating_sub(frames).max(1) as f64;
            self.draw_rate = (rate, now, draws, frame);
        }
        while let Some(&step) = self.steps.get(self.next) {
            let due = match step.when {
                KeyWhen::Seconds(at) => now.saturating_duration_since(self.started) >= at,
                KeyWhen::Draws(at) => self.draw_rate.0 >= at as f64,
                KeyWhen::After(after) => now >= self.last.unwrap_or(self.started) + after,
            };
            if !due {
                break;
            }
            self.next += 1;
            self.last = Some(now);
            tracing::info!(
                "key script: {:.1} s, frame {frame}: {:?}",
                now.saturating_duration_since(self.started).as_secs_f64(),
                step.what
            );
            match step.what {
                KeyWhat::Down(k) => {
                    if !self.held.contains(&k) {
                        self.held.push(k);
                    }
                }
                KeyWhat::Up(k) => self.held.retain(|h| *h != k),
                KeyWhat::Press(k, hold) => {
                    if !self.held.contains(&k) {
                        self.held.push(k);
                    }
                    self.releases.push((now + hold, k));
                }
                KeyWhat::Move(dx, dy) => crate::mouselook::add_script_counts(dx, dy),
            }
        }
        self.held.clone()
    }
}

/// When the process was created; the script's seconds count from it (as
/// `LARP_INPUT_SCRIPT`'s).
fn process_start() -> Instant {
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: our own process and four valid out pointers.
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) };
    let now = Instant::now();
    // FILETIME: 100 ns units since 1601, 11,644,473,600 s before 1970.
    let created = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    let created = Duration::from_nanos(created.saturating_mul(100));
    let since_1601 =
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default() + Duration::from_secs(11_644_473_600);
    since_1601
        .checked_sub(created)
        .filter(|_| ok != 0 && created != Duration::ZERO)
        .and_then(|age| now.checked_sub(age))
        .unwrap_or(now)
}

/// The keys the test scripts (`LARP_MNK_SCRIPT`, `LARP_MNK_LIVE`) hold now;
/// `None` without either.
fn key_script_held(now: Instant) -> Option<Vec<u8>> {
    match (fixed_script_held(now), live_script_held(now)) {
        (None, None) => None,
        (fixed, live) => {
            let mut held = fixed.unwrap_or_default();
            for k in live.unwrap_or_default() {
                if !held.contains(&k) {
                    held.push(k);
                }
            }
            Some(held)
        }
    }
}

/// `LARP_MNK_LIVE=<file>`: a key script read again each time the file
/// changes (looked at every quarter second), its seconds counted from that
/// read, the steps of the one before dropped and its keys let go: a test
/// played step by step from outside while the game runs without the focus.
fn live_script_held(now: Instant) -> Option<Vec<u8>> {
    struct Live {
        path: PathBuf,
        seen: Option<std::time::SystemTime>,
        looked: Option<Instant>,
        script: Option<KeyScript>,
    }
    static LIVE: OnceLock<Option<Mutex<Live>>> = OnceLock::new();
    let live = LIVE
        .get_or_init(|| {
            let path = PathBuf::from(std::env::var_os("LARP_MNK_LIVE").filter(|p| !p.is_empty())?);
            tracing::info!(path = %path.display(), "key script: live, read again each time the file changes");
            Some(Mutex::new(Live { path, seen: None, looked: None, script: None }))
        })
        .as_ref()?;
    let mut l = live.lock().unwrap_or_else(|e| e.into_inner());
    if l.looked.is_none_or(|at| now.saturating_duration_since(at) >= Duration::from_millis(250)) {
        l.looked = Some(now);
        let modified = std::fs::metadata(&l.path).and_then(|m| m.modified()).ok();
        if modified.is_some() && modified != l.seen {
            l.seen = modified;
            let read = std::fs::read_to_string(&l.path)
                .map_err(|e| e.to_string())
                .and_then(|text| parse_key_script(&text).map_err(|(line, e)| format!("line {line}: {e}")));
            match read {
                Ok(steps) => {
                    tracing::info!(steps = steps.len(), "key script: live file read, played from now");
                    l.script = Some(KeyScript::new(steps, now));
                }
                Err(e) => tracing::warn!("key script: live file refused, the last one goes on: {e}"),
            }
        }
    }
    let (frame, draws) = (larp_gpu::frame::current(), larp_gpu::frame::draws());
    Some(l.script.as_mut().map(|s| s.advance(now, frame, draws)).unwrap_or_default())
}

/// The keys `LARP_MNK_SCRIPT`'s script holds now; `None` without one.
fn fixed_script_held(now: Instant) -> Option<Vec<u8>> {
    static SCRIPT: OnceLock<Option<Mutex<KeyScript>>> = OnceLock::new();
    let script = SCRIPT.get_or_init(|| {
        let path = PathBuf::from(std::env::var_os("LARP_MNK_SCRIPT").filter(|p| !p.is_empty())?);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| tracing::warn!(path = %path.display(), %e, "key script: not read, none is played"))
            .ok()?;
        match parse_key_script(&text) {
            Ok(steps) => {
                tracing::info!(path = %path.display(), steps = steps.len(), "key script: played through the bindings");
                Some(Mutex::new(KeyScript::new(steps, process_start())))
            }
            Err((line, e)) => {
                tracing::warn!(path = %path.display(), line, "key script: refused, none is played: {e}");
                None
            }
        }
    });
    let script = script.as_ref()?;
    let mut s = script.lock().unwrap_or_else(|e| e.into_inner());
    Some(s.advance(now, larp_gpu::frame::current(), larp_gpu::frame::draws()))
}

#[cfg(test)]
mod tests {

    /// The wheel sets a held trigger's pressure: RT while held, else LT; a
    /// press within the keep goes on at its level, a later one fully.
    #[test]
    fn wheel_notches_count_as_steps_and_still_press() {
        let mut w = Wheel::default();
        w.scroll(-3 * WHEEL_DELTA);
        w.scroll(WHEEL_DELTA / 2);
        assert_eq!(w.take_steps(), -3);
        assert_eq!(w.take_steps(), 0);
        assert_eq!(w.poll(0), Some(WHEEL_DOWN), "the notch still presses its key");
    }

    #[test]
    fn the_wheel_sets_a_held_triggers_pressure() {
        let t0 = Instant::now();
        let mut w = TriggerWheel::default();
        assert_eq!(w.update([false, true], Context::OnFoot, t0), [0.0, 1.0], "a press is full");
        assert_eq!(w.target, Some(1));
        assert!((w.nudge(1, -8) - 0.6).abs() < 1e-6, "8 notches down: 60 %");
        assert!((w.update([false, true], Context::OnFoot, t0)[1] - 0.6).abs() < 1e-6);
        assert!((w.nudge(1, -40) - LEVEL_MIN).abs() < 1e-6, "never below the least");
        w.nudge(1, 7);
        w.update([false, false], Context::OnFoot, t0 + Duration::from_secs(1));
        assert_eq!(w.target, None, "nothing held: the wheel is the wheel's");
        let again = w.update([false, true], Context::OnFoot, t0 + Duration::from_secs(2))[1];
        assert!((again - 0.4).abs() < 1e-6, "a press within the keep goes on at 40 %: {again}");
        w.update([false, false], Context::OnFoot, t0 + Duration::from_secs(3));
        assert_eq!(w.update([false, true], Context::OnFoot, t0 + Duration::from_secs(10))[1], 1.0, "later: full");
        w.update([false, false], Context::OnFoot, t0 + Duration::from_secs(11));
        w.update([true, false], Context::Aiming, t0 + Duration::from_secs(11));
        assert_eq!(w.target, Some(0), "LT held (the aim's context): LT, the wheel zooms a scope too");
        w.update([true, false], Context::Vehicle, t0 + Duration::from_secs(11));
        assert_eq!(w.target, Some(0), "LT alone in a vehicle: LT");
        w.update([true, true], Context::Menu, t0 + Duration::from_secs(11));
        assert_eq!(w.target, None, "never on a menu");
    }


    #[test]
    fn focus_chord_presses_both_sticks_together() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut f = Focus::default();
        // Ctrl (B) then C: B held back, then both sticks after the gap, never B.
        assert_eq!(f.step(B, B, true, false, ms(0)), 0, "Ctrl alone waits");
        assert_eq!(f.step(B | RIGHT_STICK, B, true, true, ms(50)), 0, "the gap: neither stick");
        assert_eq!(f.step(B | RIGHT_STICK, B, true, true, ms(120)), LEFT_STICK | RIGHT_STICK);
        assert_eq!(f.step(B, B, true, false, ms(200)), 0, "C let go, Ctrl held: no crouch");
        assert_eq!(f.step(0, 0, false, false, ms(250)), 0);
        // Ctrl alone held past the wait is B as ever.
        assert_eq!(f.step(B, B, true, false, ms(300)), 0);
        assert_eq!(f.step(B, B, true, false, ms(460)), B);
        assert_eq!(f.step(0, 0, false, false, ms(500)), 0);
        // C first (right stick in), then Shift: both released for the gap, then both.
        let mut f = Focus::default();
        assert_eq!(f.step(RIGHT_STICK, 0, false, false, ms(0)), RIGHT_STICK);
        assert_eq!(f.step(RIGHT_STICK, 0, true, true, ms(30)), 0);
        assert_eq!(f.step(RIGHT_STICK, 0, true, true, ms(100)), LEFT_STICK | RIGHT_STICK);
        // Other keys pass through the chord.
        assert_eq!(f.step(RIGHT_STICK | A, 0, true, true, ms(140)), LEFT_STICK | RIGHT_STICK | A);
    }
    use super::*;

    fn defaults() -> Config {
        Config::parse(model::DEFAULTS.to_string()).unwrap()
    }

    #[test]
    fn the_defaults_bind_gta_v_keys_per_context() {
        let c = defaults();
        let w = model::vk("W").unwrap();
        let on_foot = c.table(Context::OnFoot).outputs(w);
        assert_eq!(on_foot.axes, 1 << 5, "W: forward on foot");
        let driving = c.table(Context::Vehicle).outputs(w);
        assert_eq!((driving.axes, driving.buttons), (1 << 1, 0), "W: the gas (RT) in a car");
        assert_eq!(c.table(Context::Aircraft).outputs(w).axes, 1 << 1, "W: throttle in the air");
        let space = model::vk("Space").unwrap();
        assert_eq!(c.table(Context::OnFoot).outputs(space).buttons, A, "Space jumps");
        assert_eq!(c.table(Context::Vehicle).outputs(space).buttons, A, "Space: the handbrake");
        let esc = model::vk("Esc").unwrap();
        assert_eq!(c.table(Context::OnFoot).outputs(esc).buttons, MENU, "Esc pauses");
        assert_eq!(c.table(Context::Menu).outputs(esc).buttons, B, "Esc goes back on menus");
        // The left Shift (as the poll reports it) runs on foot and sounds the horn in a car.
        assert!(c.table(Context::OnFoot).outputs(0xA0).sprint);
        assert_eq!(c.table(Context::OnFoot).outputs(0xA0).buttons, 0);
        assert_eq!(c.table(Context::Vehicle).outputs(0xA0).buttons, LEFT_STICK);
        assert!(!c.table(Context::Vehicle).outputs(0xA0).sprint);
        // The left mouse button shoots: RT on foot, RB (drive-by) in a car.
        assert_eq!(c.table(Context::OnFoot).outputs(1).axes, 1 << 1);
        assert_eq!(c.table(Context::Vehicle).outputs(1).buttons, RIGHT_SHOULDER);
        // The wheel zooms the scope while aiming only.
        assert_eq!(c.table(Context::Aiming).outputs(WHEEL_UP).buttons, UP);
        assert_eq!(c.table(Context::OnFoot).outputs(WHEEL_UP), Outputs::default());
        assert_eq!(c.aim, AimSettings { sensitivity: Some(0.0015), ..AimSettings::default() });
        assert_eq!(c.sprint_mode, SprintMode::Click);
        assert!(!c.upgraded);
    }

    #[test]
    fn the_tables_are_in_context_order() {
        for (i, c) in Context::ALL.into_iter().enumerate() {
            assert_eq!(c as usize, i);
        }
    }

    #[test]
    fn at_the_start_a_bad_line_or_value_is_left_out() {
        let bad = "Sensitivity = fast\nInvertY = 1\nA = Space\nNosuch = B\n";
        assert!(Config::parse(bad.to_owned()).is_err());
        let (c, said) = Config::parse_at_start(bad.to_owned()).unwrap();
        assert!(c.aim.invert_y && c.sensitivity == 0.045, "{}", c.sensitivity);
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(Config::parse_at_start("InvertY = 1\n".to_owned()).unwrap().1.is_empty());
    }

    #[test]
    fn a_bad_value_refuses_the_file_and_a_former_stock_one_reads_as_the_defaults() {
        assert!(Config::parse("VehicleCamera = sometimes\n".into()).err().unwrap().contains("VehicleCamera"));
        assert!(Config::parse("Sensitivity = -1\n".into()).is_err());
        assert!(Config::parse("Jump = Space\n".into()).is_err());
        let cnf = "Sensitivity = 0.2\nMoveUp = W\nMoveDown = S\nMoveLeft = A\nMoveRight = D\nSprint = Shift\n\
                   RT = Mouse1\nLT = Mouse2\nA = Enter\nB = R, Backspace\nX = Space\nY = F\nLB = Tab\nRB = Q\n\
                   LS = Ctrl\nRS = Mouse3\nMenu = Esc\nView = V\nDpadUp = Up\nDpadDown = Down\nDpadLeft = Left\n\
                   DpadRight = Right\n";
        let c = Config::parse(cnf.into()).unwrap();
        assert!(c.upgraded);
        assert_eq!(c.sensitivity, 0.2, "its settings kept");
        assert_eq!(c.tables, defaults().tables);
    }

    #[test]
    fn the_context_follows_the_title() {
        assert_eq!(context_of(true, Seat::Driver, true), Context::Menu);
        assert_eq!(context_of(false, Seat::Driver, false), Context::Vehicle);
        // A passenger aims and shoots as on foot (the mouse's left button is RT there).
        assert_eq!(context_of(false, Seat::Passenger, true), Context::Aiming);
        assert_eq!(context_of(false, Seat::Passenger, false), Context::OnFoot);
        let c = defaults();
        let ctx = context_of(false, Seat::Passenger, false);
        assert_eq!(c.table(ctx).outputs(1).axes, 1 << 1, "Mouse1: RT as a passenger");
        assert_eq!(c.table(context_of(false, Seat::Passenger, true)).outputs(2).axes, 1, "Mouse2: LT as a passenger");
        assert_eq!(c.table(context_of(false, Seat::Driver, false)).outputs(1).buttons, RIGHT_SHOULDER, "the driver's drive-by");
        assert_eq!(context_of(false, Seat::AircraftPilot, false), Context::Aircraft);
        assert_eq!(context_of(false, Seat::None, false), Context::OnFoot);
        assert_eq!(context_of(false, Seat::None, true), Context::Aiming);
    }

    #[test]
    fn keys_held_into_another_context_wait_to_be_let_go_where_they_would_press_anew() {
        let c = defaults();
        let t = |ctx| c.table(ctx);
        let k = |n| model::vk(n).unwrap();
        // Esc paused: held into the menu it does not go back.
        assert_eq!(swallowed_at_change(t(Context::OnFoot), t(Context::Menu), &[k("Esc")], &ChordState::default()), [k("Esc")]);
        // W held into a car drives on; F (interact, then exit) is Y in both.
        assert!(swallowed_at_change(t(Context::OnFoot), t(Context::Vehicle), &[k("W"), k("F")], &ChordState::default()).is_empty());
        // Running with Shift into a car does not sound the horn; firing does not drive-by.
        assert_eq!(swallowed_at_change(t(Context::OnFoot), t(Context::Vehicle), &[0xA0, 1], &ChordState::default()), [0xA0, 1]);
        // Aiming keeps everything.
        let held = [k("W"), 0xA0, 2, k("Up")];
        assert!(swallowed_at_change(t(Context::OnFoot), t(Context::Aiming), &held, &ChordState::default()).is_empty());
        assert!(swallowed_at_change(t(Context::Aiming), t(Context::OnFoot), &held, &ChordState::default()).is_empty());
        // Back from the menu, Esc (B there) held does not pause again.
        assert_eq!(swallowed_at_change(t(Context::Menu), t(Context::OnFoot), &[k("Esc")], &ChordState::default()), [k("Esc")]);
    }

    /// A poll of `table` with `held` keys: the combos stepped, then what the table makes of them.
    fn poll_table(t: &Table, cs: &mut ChordState, held: &[&str]) -> Resolved {
        let held: Vec<u8> = held.iter().map(|n| model::vk(n).unwrap()).collect();
        cs.step(&t.chords(), &held);
        t.resolve(&held, cs)
    }

    const COMBOS: &str = "MoveUp = W\nRT = Mouse1\nA = Space, Shift+X\nB = X\nLS = Shift\nY = Ctrl+F\nLookUp = Alt+I\n\
                          [Vehicle]\nA = Ctrl+Space\n[Aiming]\nLT = Mouse2, Shift+Mouse3\n";

    #[test]
    fn combos_press_their_button_per_context() {
        let c = Config::parse(COMBOS.to_string()).unwrap();
        let on_foot = c.table(Context::OnFoot);
        assert_eq!(on_foot.chords().len(), 3, "Shift+X, Ctrl+F, Alt+I");
        assert_eq!(c.table(Context::Vehicle).chords().len(), 3, "Ctrl+Space; Ctrl+F and Alt+I (shared)");
        assert!(c.table(Context::Menu).chords().contains(&Chord::parse("Ctrl+F").unwrap()), "shared lines hold in menus too");
        // On foot: Shift+X presses A (not B, X's own), with Shift's own run/stick binding on.
        let mut cs = ChordState::default();
        let t = c.table(Context::OnFoot);
        assert_eq!(poll_table(t, &mut cs, &[]).buttons, 0);
        assert_eq!(poll_table(t, &mut cs, &["Shift"]).buttons, LEFT_STICK, "a modifier bound alone works");
        let r = poll_table(t, &mut cs, &["Shift", "X"]);
        assert_eq!(r.buttons, A | LEFT_STICK, "the combo, and Shift's own");
        // Shift let go first: the combo stays until X is let go, and X's own B never fires.
        assert_eq!(poll_table(t, &mut cs, &["X"]).buttons, A);
        assert_eq!(poll_table(t, &mut cs, &["X", "Shift"]).buttons, A | LEFT_STICK);
        assert_eq!(poll_table(t, &mut cs, &[]).buttons, 0, "nothing stuck");
        // X without Shift is B, Shift pressed after changes nothing for B.
        assert_eq!(poll_table(t, &mut cs, &["X"]).buttons, B);
        assert_eq!(poll_table(t, &mut cs, &["X", "Shift"]).buttons, B | LEFT_STICK);
        poll_table(t, &mut cs, &[]);
        // Another context, another table: in a vehicle Shift+X is no combo (B's X, as bound).
        let mut cs = ChordState::default();
        let v = c.table(Context::Vehicle);
        poll_table(v, &mut cs, &[]);
        poll_table(v, &mut cs, &["Shift"]);
        assert_eq!(poll_table(v, &mut cs, &["Shift", "X"]).buttons, B | LEFT_STICK);
        poll_table(v, &mut cs, &[]);
        assert_eq!(poll_table(v, &mut cs, &["Ctrl", "Space"]).buttons, A, "Ctrl+Space is the handbrake there");
        // A combo on a stick way and one on the run key's table.
        let mut cs = ChordState::default();
        poll_table(t, &mut cs, &[]);
        let r = poll_table(t, &mut cs, &["Alt", "I"]);
        assert!(r.axes[8] || r.axes[9] || r.axes.iter().any(|a| *a), "Alt+I pushes the right stick up: {r:?}");
        // Aiming has its own combo for LT.
        let mut cs = ChordState::default();
        let a_t = c.table(Context::Aiming);
        poll_table(a_t, &mut cs, &[]);
        poll_table(a_t, &mut cs, &["Shift"]);
        assert!(poll_table(a_t, &mut cs, &["Shift", "Mouse3"]).axes[0], "Shift+Mouse3 aims");
    }

    #[test]
    fn a_combo_wins_over_a_single_key_with_the_same_last_key_and_modifier_order_is_free() {
        let c = Config::parse("A = Shift+X, Space\nB = X\nY = Ctrl+Shift+X\n".to_string()).unwrap();
        let t = c.table(Context::OnFoot);
        let mut cs = ChordState::default();
        poll_table(t, &mut cs, &[]);
        // Ctrl then Shift then X, or Shift then Ctrl then X: the most specific (Y) wins.
        poll_table(t, &mut cs, &["Shift"]);
        poll_table(t, &mut cs, &["Shift", "Ctrl"]);
        assert_eq!(poll_table(t, &mut cs, &["Shift", "Ctrl", "X"]).buttons, Y);
        poll_table(t, &mut cs, &[]);
        assert_eq!(poll_table(t, &mut cs, &["Shift", "X"]).buttons, A, "not B");
        assert_eq!(poll_table(t, &mut cs, &["Shift", "X", "Space"]).buttons, A);
        poll_table(t, &mut cs, &[]);
        assert_eq!(poll_table(t, &mut cs, &["X"]).buttons, B);
        // The right-hand Ctrl and the plain Shift the poll reads both do.
        poll_table(t, &mut cs, &[]);
        poll_table(t, &mut cs, &["RShift"]);
        assert_eq!(poll_table(t, &mut cs, &["RShift", "X"]).buttons, A);
    }

    #[test]
    fn a_combo_held_into_a_context_without_it_waits_to_be_let_go() {
        let c = Config::parse(COMBOS.to_string()).unwrap();
        let t = |ctx| c.table(ctx);
        let x = model::vk("X").unwrap();
        let mut cs = ChordState::default();
        poll_table(t(Context::OnFoot), &mut cs, &[]);
        poll_table(t(Context::OnFoot), &mut cs, &["Shift", "X"]);
        // Into a vehicle, where Shift+X is no combo and X alone is B: X waits, not a new B.
        assert_eq!(swallowed_at_change(t(Context::OnFoot), t(Context::Vehicle), &[x], &cs), [x]);
        // Into aiming, which has the combo too (A there as well): it carries on.
        assert!(swallowed_at_change(t(Context::OnFoot), t(Context::Aiming), &[x], &cs).is_empty());
    }

    #[test]
    fn a_file_with_combos_reads_and_the_old_format_reads_the_same() {
        assert!(Config::parse(COMBOS.to_string()).is_ok());
        assert!(Config::parse("A = Shift+Nope\n".to_string()).is_err(), "a bad combo refuses the file as a bad key does");
        let d = defaults();
        assert!(d.table(Context::OnFoot).chords().is_empty());
        assert_eq!(d.table(Context::OnFoot).resolve(&[model::vk("Space").unwrap()], &ChordState::default()).buttons, A);
    }

    #[test]
    fn a_key_script_holds_keys_on_its_timetable() {
        let steps = parse_key_script(
            "# a walk\n10s down W\n+2s press Space 200\nd1000 press Esc\n+0.5s up W # stop\n",
        )
        .unwrap();
        assert_eq!(steps.len(), 4);
        assert_eq!(steps[1], KeyStep { when: KeyWhen::After(Duration::from_secs(2)), what: KeyWhat::Press(0x20, Duration::from_millis(200)) });
        assert_eq!(parse_key_script("5s jump Space").unwrap_err().0, 1);
        assert_eq!(parse_key_script("\n5s down Banana").unwrap_err().0, 2);
        let t0 = Instant::now();
        let mut s = KeyScript::new(steps, t0);
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        assert!(s.advance(at(9_000), 100, 1_000).is_empty());
        assert_eq!(s.advance(at(10_000), 110, 2_000), [b'W']);
        assert_eq!(s.advance(at(12_000), 130, 3_000), [b'W', 0x20]);
        assert_eq!(s.advance(at(12_250), 132, 3_200), [b'W'], "Space let go after 200 ms");
        // Loading screens: a few draws a frame; the world thousands.
        assert_eq!(s.advance(at(14_000), 150, 3_400), [b'W']);
        assert_eq!(s.advance(at(15_500), 160, 23_400), [b'W', 0x1B]);
        assert_eq!(s.advance(at(15_700), 162, 23_800), [b'W']);
        assert!(s.advance(at(16_000), 165, 30_000).is_empty());
        let moves = parse_key_script("1s move 400 -20\n+0.1s move -5 0 # back\n").unwrap();
        assert_eq!(moves[0].what, KeyWhat::Move(400, -20));
        assert_eq!(moves[1].what, KeyWhat::Move(-5, 0));
        assert_eq!(parse_key_script("1s move 4").unwrap_err().0, 1);
        assert_eq!(parse_key_script("1s move left 0").unwrap_err().0, 1);
    }

    #[test]
    fn the_defaults_put_the_right_stick_on_keys_and_mouse_drags() {
        let c = defaults();
        let k = |n| model::vk(n).unwrap();
        for ctx in Context::ALL {
            let t = c.table(ctx);
            assert_eq!(t.axes[6..10], [vec![k("J")], vec![k("L")], vec![k("K")], vec![k("I")]], "{ctx:?}");
            assert_eq!(t.right_drag, [k("Mouse5")], "{ctx:?}");
            assert_eq!(t.left_drag, [k("Mouse4")], "{ctx:?}");
        }
        assert_eq!((c.aim.entry_mouse, c.aim.drag_range), (EntryMouse::Off, 400.0));
        let set = |line: &str| Config::parse(format!("{line}\n")).map(|c| c.aim);
        assert_eq!(set("EntryMouse = jack").unwrap().entry_mouse, EntryMouse::Jack);
        // The old default every player's file holds reads as off; `mouse` keeps the old lock.
        assert_eq!(set("EntryMouse = entry").unwrap().entry_mouse, EntryMouse::Off);
        assert_eq!(set("EntryMouse = mouse").unwrap().entry_mouse, EntryMouse::Entry);
        assert_eq!(set("EntryMouse = off").unwrap().entry_mouse, EntryMouse::Off);
        assert!(set("EntryMouse = sometimes").is_err());
        assert_eq!(set("StickDragRange = 10").unwrap().drag_range, DRAG_RANGE_MIN);
        assert!(set("StickDragRange = -3").is_err());
        // A file of its own from before these lines: theirs, on keys it leaves free.
        let old = "MoveUp = W\nLookLeft =\nY = J, F\nRB = Mouse5\n";
        let c = Config::parse(old.into()).unwrap();
        let t = c.table(Context::OnFoot);
        assert!(t.axes[6].is_empty(), "its own empty line kept");
        assert_eq!(t.axes[7], [k("L")]);
        assert_eq!(t.right_drag, Vec::<u8>::new(), "Mouse5 is its RB");
        assert_eq!(t.left_drag, [k("Mouse4")]);
    }

    #[test]
    fn a_dragged_stick_stays_inside_its_rim_and_past_the_dead_zone() {
        let mut d = Drag::default();
        d.add(1, 0, 400.0);
        assert_eq!(d.stick(), [0.0; 2], "a twitch rests");
        d.add(199, 0, 400.0);
        let s = d.stick();
        assert!((s[0] - (0.24 + 0.76 * 0.5)).abs() < 1e-5 && s[1] == 0.0, "{s:?}");
        // Up the screen is the stick's up; far out it stays on the rim.
        d.add(0, -4000, 400.0);
        let s = d.stick();
        assert!((s[0].hypot(s[1]) - 1.0).abs() < 1e-5 && s[1] > 0.99, "{s:?}");
        assert_eq!(d.reach, 1.0);
        // Round the rim: left.
        d.add(-4000, 0, 400.0);
        assert!(d.stick()[0] < -0.99, "{:?}", d.stick());
        assert!(on_rim([1.0, 1.0]).iter().all(|v| (v - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6));
        assert_eq!(on_rim([0.0, -1.0]), [0.0, -1.0]);
    }

    fn near(a: Option<[f32; 2]>, b: [f32; 2]) -> bool {
        a.is_some_and(|a| (a[0] - b[0]).abs() < 1e-5 && (a[1] - b[1]).abs() < 1e-5)
    }

    #[test]
    fn getting_in_drags_the_right_stick_and_lets_go_after_it_or_its_time() {
        assert_eq!(MouseOn::of(false, false, false), MouseOn::Look);
        assert_eq!(MouseOn::of(true, false, false), MouseOn::Entry);
        assert_eq!(MouseOn::of(true, true, false), MouseOn::RightStick);
        assert_eq!(MouseOn::of(true, true, true), MouseOn::LeftStick);
        let t0 = Instant::now();
        let mut d = Drags::default();
        assert!(d.entry(true, t0));
        let (right, left) = d.step(MouseOn::Entry, true, [false; 2], (400, 0), 400.0);
        assert!(near(right, [1.0, 0.0]) && left == Some([0.0; 2]), "{right:?} {left:?}");
        // The left stick's key held while getting in: the right one stays.
        let (right, left) = d.step(MouseOn::LeftStick, true, [false, true], (-200, 0), 400.0);
        assert!(near(right, [1.0, 0.0]) && near(left, [-0.62, 0.0]), "{right:?} {left:?}");
        // Let go of the key, still getting in: both stay where they are.
        let (right, left) = d.step(MouseOn::Entry, true, [false; 2], (0, 0), 400.0);
        assert!(near(right, [1.0, 0.0]) && near(left, [-0.62, 0.0]), "{right:?} {left:?}");
        // In: both centre, the mouse looks.
        assert!(!d.entry(false, t0 + Duration::from_secs(3)));
        assert_eq!(d.step(MouseOn::Look, false, [false; 2], (0, 0), 400.0), (None, None));
        assert_eq!((d.right, d.left), (Drag::default(), Drag::default()));
        // Getting in that runs on past its time gives the mouse back until it ends.
        assert!(d.entry(true, t0 + Duration::from_secs(10)));
        assert!(d.entry(true, t0 + Duration::from_secs(69)));
        assert!(!d.entry(true, t0 + Duration::from_secs(70)));
        assert!(!d.entry(true, t0 + Duration::from_secs(90)));
        assert!(!d.entry(false, t0 + Duration::from_secs(91)));
        assert!(d.entry(true, t0 + Duration::from_secs(92)), "the next one holds it again");
        // The hotwire after a break-in: the sticks start at the centre, and
        // stay where the mouse leaves them while it lasts.
        let mut d = Drags::default();
        d.step(MouseOn::Entry, true, [false; 2], (400, 0), 400.0);
        d.hotwire(true);
        let (right, _) = d.step(MouseOn::Entry, true, [false; 2], (-200, 0), 400.0);
        assert!(near(right, [-0.62, 0.0]), "{right:?}");
        d.hotwire(true);
        let (right, _) = d.step(MouseOn::Entry, true, [false; 2], (0, 0), 400.0);
        assert!(near(right, [-0.62, 0.0]), "{right:?}");
        // A drag key alone: its stick only while held.
        let mut d = Drags::default();
        let (right, left) = d.step(MouseOn::RightStick, false, [true, false], (0, -400), 400.0);
        assert!(near(right, [0.0, 1.0]) && left.is_none(), "{right:?} {left:?}");
        assert_eq!(d.step(MouseOn::Look, false, [false; 2], (5, 5), 400.0), (None, None));
    }

    #[test]
    fn a_swapped_mouse_reads_as_the_players_primary_and_secondary() {
        let (l, r, m) = (1u32 << 1, 1u32 << 2, 1u32 << 4);
        assert_eq!(logical_buttons(l | m, false), l | m);
        assert_eq!(logical_buttons(r, true), l, "the physical right is Mouse1 for a left hand");
        assert_eq!(logical_buttons(l | m, true), r | m);
        assert_eq!(logical_buttons(l | r, true), l | r);
    }

    #[test]
    fn a_held_fire_goes_on_through_a_blink_of_a_menu_but_not_after_one() {
        let t0 = Instant::now();
        assert!(!swallow_after_ui(Some(t0), t0 + Duration::from_millis(40)), "a blink: the hold is the world's");
        assert!(swallow_after_ui(Some(t0), t0 + UI_BLIP), "a menu that lasted: its click is ignored until let go");
        assert!(swallow_after_ui(None, t0));
    }

    #[test]
    fn the_log_gates_count_what_they_leave_out() {
        let gate = Mutex::new((None, 0));
        let t0 = Instant::now();
        assert_eq!(log_gate(&gate, t0), Some(0));
        assert_eq!(log_gate(&gate, t0 + Duration::from_millis(10)), None);
        assert_eq!(log_gate(&gate, t0 + Duration::from_millis(20)), None);
        assert_eq!(log_gate(&gate, t0 + LOG_GAP + Duration::from_millis(1)), Some(2));
    }

    #[test]
    fn the_left_button_shoots_in_every_context_of_play() {
        // RT on foot, aiming and as a passenger; RB (drive-by) at the wheel: never nothing.
        let c = defaults();
        for ctx in [Context::OnFoot, Context::Aiming, Context::Vehicle, Context::Aircraft] {
            assert_ne!(c.table(ctx).outputs(1), Outputs::default(), "{ctx:?}");
        }
        for (seat, aiming) in [(Seat::None, false), (Seat::None, true), (Seat::Passenger, false), (Seat::Passenger, true)] {
            assert_eq!(c.table(context_of(false, seat, aiming)).outputs(1).axes, 1 << 1, "{seat:?} {aiming}");
        }
    }
}
