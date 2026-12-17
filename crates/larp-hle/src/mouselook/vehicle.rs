//! Where the player sits (on foot, a vehicle's seat, an aircraft's controls), read from the
//! title's entity and component state, and the driving camera's auto-centre as GTA V's PC has it,
//! for retail b99f876b only (RVAs from the preferred base `0x140000000`).
//!
//! Ported from GIMZZY larp 2.0.0, GPL-3.0-or-later (`crates/larp-hle/src/vehicle.rs`, reduced: no
//! F8 key, no `controls.ini`, no cinematic-camera reads); it in turn from gamingwithhomie/larp
//! (`crates/larp-hle/src/vehicle.rs`, GPL-3.0-or-later) and Darner (`darner-hle/src/mousehook.rs`,
//! GPL-3.0, TrustNo1).
//!
//! [`seat`] tells the bindings' contexts apart (`gameinput::mnk`: `[Vehicle]`, `[Aircraft]`).
//! [`entry`] tells a vehicle being got into (a carjack, a break-in, a hotwire), read as the
//! title's own natives read it: there the mouse moves the right stick and the camera holds
//! (`EntryMouse`, `gameinput::mnk`).
//! The auto-centre (`VehicleCamera` in `bindings.ini`): `auto` (the default) leaves the driving
//! camera where the mouse put it for 1.5 s after the mouse last moved, then lets the title centre
//! it behind the vehicle; `off` never centres it while the player sits in a vehicle; `on` is the
//! title's own (a pad's). The follow camera's call to its auto-centre update
//! (`0x1407c5ee1: call 0x140b69900`) is redirected; while bypassed, the heading and pitch the
//! camera had are put back after the update and its springs set at rest there.
//!
//! `LARP_VEHICLE=0` turns both off (no read of the title's entities, no hook): the bindings'
//! `[Vehicle]` and `[Aircraft]` then never apply, and the camera centres as the title does.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use larp_loader::callhook::{self, Regs};

/// How the driving camera centres (`VehicleCamera`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum AutoCenter {
    /// The title's own: it centres behind the vehicle as with a pad.
    On = 0,
    /// GTA V's PC way: held where the mouse put it for 1.5 s, then centred.
    #[default]
    Auto = 1,
    /// Never centred while the player sits in a vehicle.
    Off = 2,
}

impl AutoCenter {
    pub fn parse(v: &str) -> Option<Self> {
        match v.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "0" | "off" | "false" | "no" => Some(Self::Off),
            "1" | "on" | "true" | "yes" => Some(Self::On),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Auto => "auto",
            Self::Off => "off",
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Auto,
            2 => Self::Off,
            _ => Self::On,
        }
    }
}

/// The follow camera's call to its auto-centre update.
const AUTO_CENTER_CALL_SITE: usize = 0x007c_5ee1;
const AUTO_CENTER_UPDATE: usize = 0x00b6_9900;
/// In `auto`, the camera stays free this long after the mouse moved.
const AUTO_CENTER_IDLE_US: u64 = 1_500_000;

const ENTITY_TYPE_VEHICLE: u8 = 2;
const ENTITY_TYPE_PED: u8 = 3;
const INVALID_HANDLE_IDX: u32 = 0x0001_ffff;
/// The vehicle's model info (`[veh + 0x20]`): `(u8 [+0x99] & 7) == 5` is a vehicle's; `u32
/// [+0x1dc]` its type (1 plane, 5 helicopter, 6 blimp).
const MODEL_TYPE_MASK: u8 = 0x07;
const MODEL_TYPE_VEHICLE: u8 = 5;
const VEH_MODEL_TYPE_OFF: u64 = 0x1dc;
const VEH_TYPE_AIRCRAFT_MASK: u32 = 0x62;
/// The peds' component table: stride (u32), map (*u16), pools.
const PED_COMP_STRIDE: usize = 0x0abb_eecc;
const PED_COMP_MAP: usize = 0x0abb_eed8;
const PED_COMP_POOLS: usize = 0x0abb_eee8;
const PED_COMP_VEH_ALT: usize = 0x46;
const PED_COMP_VEHICLE: usize = 0x47;
const PED_IN_VEHICLE_BIT: u32 = 0x20;
/// The ped pool, and the entity pools' ped entry.
const PED_POOL: usize = 0x0abb_6918;
const ENTITY_POOL_PED: usize = 0x0abb_e7d8;
/// Getting in (`entry`), read as the title's own natives read it (b99f876b):
/// - `IS_PED_JACKING` (`0x144bd0e20` -> `0x142144c20`): bit 4 of the vehicle component's byte
///   `+0x54c`; `IS_PED_BEING_JACKED` (`0x142145040`): bit 5.
/// - `IS_PED_GETTING_INTO_A_VEHICLE` (`0x144bf5b70` -> `0x142146630` -> `0x145234ca0` /
///   `0x145234cf0` -> `0x144e92640`): the enter-vehicle task (type `0x9d`, whose `+0x140` is the
///   vehicle's handle) in the running-task list at `+0x120` of the ped's component `0x46`: `u32`
///   entries (type in the high half, slot in bits 12..15, its generation in bits 8..11, valid while
///   the byte at `+0x78 + slot` is that generation), their count at `+0x68`, a 64-bit filter at
///   `+0x70` (bit `type % 64`).
/// - `IS_PED_TRYING_TO_ENTER_A_LOCKED_VEHICLE` (`0x144bf6470` -> `0x145e8fb70`): the byte
///   `+0x3c3` bit 5, then the same task type in the list at `+0x350` (count at `+0x3b8`, no
///   generation check), and the vehicle component's state hash `+0x4e4` = `0x305e0bf1`.
const VEH_COMP_JACK_FLAGS: u64 = 0x54c;
const JACKING_BIT: u8 = 0x10;
const BEING_JACKED_BIT: u8 = 0x20;
/// The vehicle component's entry state (a hash; `0x305e0bf1` at a locked door).
const VEH_COMP_ENTRY_STATE: u64 = 0x4e4;
const TASK_ENTER_VEHICLE: u32 = 0x9d;
/// Starting the engine at the wheel: a moment with a key, the whole hotwire (its two stick
/// gauges) in a car broken into (seen in game 12-08: it runs from sitting down until the engine
/// starts, and is gone while driving).
const TASK_START_ENGINE: u32 = 0x99;
const TASK_LIST: u64 = 0x120;
const TASK_LIST_LOCKED: u64 = 0x350;
const TASK_LIST_LOCKED_FLAG: u64 = 0x3c3;
const TASK_LIST_COUNT: u64 = 0x68;
const TASK_LIST_FILTER: u64 = 0x70;
const TASK_LIST_GENERATIONS: u64 = 0x78;
/// Entries before the count (`0x68 / 4`).
const TASK_LIST_MAX: i32 = 26;

/// The per-entity-type component registry; `+0x77` the seat component's slot.
const GLOBAL_COMP_REGISTRY: usize = 0x0abb_f3b0;
const GLOBAL_COMP_REG_STRIDE: usize = 0x238;
const VEH_SEAT_COMP_SLOT_OFF: usize = 0x77;

static AC_AFTER: AtomicUsize = AtomicUsize::new(0);
static AC_HOOKED: AtomicBool = AtomicBool::new(false);
static MODE: AtomicU8 = AtomicU8::new(AutoCenter::On as u8);
static LAST_MOUSE_MOVE_US: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Auto-centre updates under way on this thread, bypassed: (real return, auto-centre,
    /// heading, pitch).
    static AC_CALLS: RefCell<Vec<(u64, u64, f32, f32)>> = const { RefCell::new(Vec::new()) };
}

fn now_us() -> u64 {
    super::now_us() + 1
}

/// The seat reads and the camera hook are on (`LARP_VEHICLE` unset or not `0`).
fn switched_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_VEHICLE").map_or(true, |v| v.trim() != "0");
        if !on {
            tracing::info!("vehicle: off (LARP_VEHICLE=0): no seat reads, the title's camera centring");
        }
        on
    })
}

/// The mouse moved (raw input or the stick's look): `auto` holds the camera for 1.5 s from now.
pub fn note_mouse_motion() {
    if AC_HOOKED.load(Ordering::Relaxed) {
        LAST_MOUSE_MOVE_US.store(now_us(), Ordering::Relaxed);
    }
}

/// Whether the auto-centre call is hooked (`VehicleCamera` other than `on` at the start).
pub fn hooked() -> bool {
    AC_HOOKED.load(Ordering::Relaxed)
}

/// The mode now.
pub fn mode() -> AutoCenter {
    AutoCenter::from_u8(MODE.load(Ordering::Relaxed))
}

/// Changes the mode live (`gameinput::mnk::reload`); without the hook (started with `on`) only
/// `on` holds until the next start.
pub fn set_mode(mode: AutoCenter) {
    MODE.store(mode as u8, Ordering::Release);
}

fn bypass_at(mode: AutoCenter, last_move_us: u64, now: u64) -> bool {
    match mode {
        AutoCenter::Off => true,
        AutoCenter::On => false,
        AutoCenter::Auto => last_move_us != 0 && now.saturating_sub(last_move_us) < AUTO_CENTER_IDLE_US,
    }
}

/// Hooks the auto-centre call when `mode` is not `on`.
///
/// # Safety
/// `base` is the mapped title image of [`super::BUILD`] and no title thread runs yet.
pub(super) unsafe fn install(base: usize, mode: AutoCenter) {
    if !switched_on() {
        return;
    }
    MODE.store(mode as u8, Ordering::Release);
    if mode == AutoCenter::On {
        tracing::info!("vehicle camera: the title's own centring (VehicleCamera = on)");
        return;
    }
    let stub = match callhook::after_stub(ac_returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!("vehicle camera: the title's centring stays, no return stub: {e}");
            return;
        }
    };
    AC_AFTER.store(stub, Ordering::Relaxed);
    // SAFETY: the caller's promise; `redirect_call` checks the 5 bytes are that call first.
    match unsafe { callhook::redirect_call(base + AUTO_CENTER_CALL_SITE, base + AUTO_CENTER_UPDATE, ac_entered) } {
        Ok(()) => {
            AC_HOOKED.store(true, Ordering::Release);
            tracing::info!(mode = mode.as_str(), "vehicle camera: centring as GTA V's PC (VehicleCamera)");
        }
        Err(e) => tracing::warn!("vehicle camera: the title's centring stays, the call is not the one expected: {e}"),
    }
}

/// Before the auto-centre update (`rcx` the auto-centre, `dl` a flag): when it is bypassed, the
/// heading and pitch it follows now are kept and its return taken.
unsafe extern "C" fn ac_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers and return slot.
    let regs = unsafe { &mut *regs };
    let Ok(Some((h, p))) = std::panic::catch_unwind(|| auto_center_state(regs.rcx, regs.rdx)) else {
        return;
    };
    AC_CALLS.with(|c| c.borrow_mut().push((regs.ret, regs.rcx, h, p)));
    regs.ret = AC_AFTER.load(Ordering::Relaxed) as u64;
}

unsafe extern "C" fn ac_returned(_rax: u64, slot: *mut u64) {
    let Some((ret, ac, h, p)) = AC_CALLS.with(|c| c.borrow_mut().pop()) else {
        std::process::abort();
    };
    // SAFETY: the after stub's return-address slot.
    unsafe { *slot = ret };
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: `ac` was checked in `auto_center_state` for this call.
        unsafe { hold(ac, h, p) };
    });
}

/// The heading and pitch the auto-centre at `ac` follows, when its update is bypassed now (flag
/// 0, the player in a vehicle).
fn auto_center_state(ac: u64, flag: u64) -> Option<(f32, f32)> {
    let mode = mode();
    if !bypass_at(mode, LAST_MOUSE_MOVE_US.load(Ordering::Relaxed), now_us())
        || (flag & 0xff) != 0
        || !super::ptr_ok(ac)
        || seat() == Seat::None
    {
        return None;
    }
    // SAFETY: `ac + 0xd8` / `ac + 0xe0` hold pointers to the heading and pitch now, each checked.
    let (h, p) = unsafe {
        let h_ptr = ((ac + 0xd8) as *const u64).read_unaligned();
        let p_ptr = ((ac + 0xe0) as *const u64).read_unaligned();
        if !super::ptr_ok(h_ptr) || !super::ptr_ok(p_ptr) {
            return None;
        }
        ((h_ptr as *const f32).read_unaligned(), (p_ptr as *const f32).read_unaligned())
    };
    (h.is_finite() && p.is_finite()).then_some((h, p))
}

/// A damped spring (0x1c bytes) at rest at `val`.
///
/// # Safety
/// `spring` is one.
unsafe fn reset_spring(spring: *mut u8, val: f32) {
    // SAFETY: the caller's.
    unsafe {
        spring.cast::<f32>().write_unaligned(val);
        spring.add(0x04).cast::<f32>().write_unaligned(0.0);
        spring.add(0x10).cast::<f32>().write_unaligned(val);
        spring.add(0x18).cast::<f32>().write_unaligned(1.0);
    }
}

/// The auto-centre's outputs held at `(h, p)`, its springs at rest.
///
/// # Safety
/// `ac` is the live auto-centre whose update just returned.
unsafe fn hold(ac: u64, h: f32, p: f32) {
    let out = [h, p, 0.0f32, 0.0f32];
    // SAFETY: the caller's; the output pointer is checked before use.
    unsafe {
        let out_ptr = ((ac + 0xe8) as *const u64).read_unaligned();
        if super::ptr_ok(out_ptr) {
            (out_ptr as *mut [f32; 4]).write_unaligned(out);
        }
        let a = ac as *mut u8;
        a.add(0xf0).cast::<[f32; 4]>().write_unaligned(out);
        reset_spring(a.add(0x48), 0.0);
        reset_spring(a.add(0x64), 0.0);
        reset_spring(a.add(0x80), h);
        reset_spring(a.add(0x9c), p);
        a.add(0x178).cast::<f32>().write_unaligned(0.0);
    }
}

/// Where the local player sits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Seat {
    /// On foot, or out of play (a menu, the map, a loading screen, another build).
    #[default]
    None,
    Driver,
    /// At the controls of a plane or helicopter.
    AircraftPilot,
    Passenger,
}

fn ptr_ok_u16(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 1) == 0
}

/// The local player getting into a vehicle, as the title's natives tell it ([`entry`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    /// The enter-vehicle task runs: walking to the door, opening it, a carjack, a break-in at a
    /// locked door, sitting down (`IS_PED_GETTING_INTO_A_VEHICLE`, and the locked door's list).
    pub entering: bool,
    /// Pulling someone out of the seat (`IS_PED_JACKING`).
    pub jacking: bool,
    /// Being pulled out (`IS_PED_BEING_JACKED`): not the player's own action.
    pub being_jacked: bool,
    /// At the wheel, starting the engine ([`TASK_START_ENGINE`]): the hotwire of a car broken
    /// into, whose prompt asks for the sticks.
    pub hotwiring: bool,
    /// The vehicle component's entry state hash (`+0x4e4`; 0: none read), for the log.
    pub state: u32,
}

impl Entry {
    /// The player is getting in (the task, a carjack, or the hotwire after it).
    pub fn active(self) -> bool {
        self.entering || self.jacking || self.hotwiring
    }
}

/// Whether the running-task list at `list` holds a task of `kind`, as the title's `0x144e92640`
/// looks (`generations`: its slot's generation checked) or `0x145e8fb70` (not checked).
///
/// # Safety
/// `list` is a checked pointer to a task list of the ped's component `0x46`.
unsafe fn task_list_has(list: u64, kind: u32, generations: bool) -> bool {
    // SAFETY: the caller's; the count is bounded to the entries before it.
    unsafe {
        if generations {
            let filter = ((list + TASK_LIST_FILTER) as *const u64).read_unaligned();
            if (filter >> (kind & 63)) & 1 == 0 {
                return false;
            }
        }
        let count = ((list + TASK_LIST_COUNT) as *const i32).read_unaligned();
        if !(1..=TASK_LIST_MAX).contains(&count) {
            return false;
        }
        (0..count as u64).any(|i| {
            let e = ((list + i * 4) as *const u32).read_unaligned();
            if e >> 16 != kind {
                return false;
            }
            if !generations {
                return true;
            }
            let slot = u64::from((e >> 12) & 0xf);
            let generation = ((e >> 8) & 0xf) as u8;
            ((list + TASK_LIST_GENERATIONS + slot) as *const u8).read() == generation
        })
    }
}

/// The kinds of the tasks in the local player's running-task list (their slot's generation
/// checked), sorted, without repeats; empty out of reach.
///
/// # Safety
/// `base` is the title image of [`super::BUILD`] (or a test arena covering its globals).
unsafe fn running_kinds(base: usize) -> Vec<u16> {
    // SAFETY: the caller's; every pointer checked before it is read through, the count bounded.
    unsafe {
        let player = ((base + super::LOCAL_PLAYER) as *const u64).read_unaligned();
        if !super::ptr_ok(player) || ((player + 0x30) as *const u8).read() != ENTITY_TYPE_PED {
            return Vec::new();
        }
        let handle = ((player + 0x9c) as *const u32).read_unaligned();
        let Some(tasks) = ped_comp(base, handle, PED_COMP_VEH_ALT) else { return Vec::new() };
        let list = tasks + TASK_LIST;
        let count = ((list + TASK_LIST_COUNT) as *const i32).read_unaligned();
        if !(1..=TASK_LIST_MAX).contains(&count) {
            return Vec::new();
        }
        let mut kinds: Vec<u16> = (0..count as u64)
            .filter_map(|i| {
                let e = ((list + i * 4) as *const u32).read_unaligned();
                let slot = u64::from((e >> 12) & 0xf);
                let generation = ((e >> 8) & 0xf) as u8;
                (((list + TASK_LIST_GENERATIONS + slot) as *const u8).read() == generation).then_some((e >> 16) as u16)
            })
            .collect();
        kinds.sort_unstable();
        kinds.dedup();
        kinds
    }
}

/// Logs the local player's running task kinds where they change while seated at the wheel or
/// getting in (`vehicle tasks:`, at most `LOGGED` lines a run), to tell the tasks of a hotwire,
/// a break-in and a carjack apart.
fn log_running_kinds(seated: bool, entering: bool) {
    static LAST: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());
    static LINES: AtomicU32 = AtomicU32::new(0);
    const LOGGED: u32 = 400;
    if !(seated || entering) || LINES.load(Ordering::Relaxed) >= LOGGED {
        return;
    }
    let base = super::IMAGE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    // SAFETY: the image of [`super::BUILD`] (`IMAGE` is set only for it).
    let kinds = unsafe { running_kinds(base) };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last != kinds {
        LINES.fetch_add(1, Ordering::Relaxed);
        let shown: Vec<String> = kinds.iter().map(|k| format!("{k:#x}")).collect();
        tracing::info!(seated, entering, kinds = shown.join(" "), "vehicle tasks: running");
        *last = kinds;
    }
}

/// # Safety
/// `base` is the title image of [`super::BUILD`] (or a test arena covering its globals).
unsafe fn entry_in(base: usize) -> Entry {
    // SAFETY: the caller's; every pointer checked before it is read through.
    unsafe {
        let player = ((base + super::LOCAL_PLAYER) as *const u64).read_unaligned();
        if !super::ptr_ok(player) || ((player + 0x30) as *const u8).read() != ENTITY_TYPE_PED {
            return Entry::default();
        }
        let handle = ((player + 0x9c) as *const u32).read_unaligned();
        let mut out = Entry::default();
        if let Some(veh) = ped_comp(base, handle, PED_COMP_VEHICLE) {
            let flags = ((veh + VEH_COMP_JACK_FLAGS) as *const u8).read();
            out.jacking = flags & JACKING_BIT != 0;
            out.being_jacked = flags & BEING_JACKED_BIT != 0;
            out.state = ((veh + VEH_COMP_ENTRY_STATE) as *const u32).read_unaligned();
        }
        if let Some(tasks) = ped_comp(base, handle, PED_COMP_VEH_ALT) {
            out.entering = task_list_has(tasks + TASK_LIST, TASK_ENTER_VEHICLE, true)
                || (((tasks + TASK_LIST_LOCKED_FLAG) as *const u8).read() & 0x20 != 0
                    && task_list_has(tasks + TASK_LIST_LOCKED, TASK_ENTER_VEHICLE, false));
            out.hotwiring = seat_in(base) == Seat::Driver && task_list_has(tasks + TASK_LIST, TASK_START_ENGINE, true);
        }
        out
    }
}

/// The vehicle component's entry state while the player just sits at the wheel. A hotwire
/// begins and ends in it: run pl1 (2026-12-08) went 0x8451f94f -> 0x7755e70d while the wires
/// were worked -> 0x8451f94f as the engine started, and the car drove off.
const ENTRY_STATE_SEATED: u32 = 0x8451_f94f;
/// The entry state while the hotwire's wires are worked (pl1).
const ENTRY_STATE_WIRES: u32 = 0x7755_e70d;
/// The entry states of a break-in: at the locked door, then the window broken (pl1: 0x305e0bf1
/// -> 0x6abf7836, the seat 5 s later, the hotwire's prompt at once).
const ENTRY_STATES_BREAK_IN: [u32; 2] = [0x305e_0bf1, 0x6abf_7836];
/// How long after a break-in sitting at the wheel with [`TASK_START_ENGINE`] is its hotwire.
/// The task also runs at an ordinary engine start (after a carjack, in a car got into plainly:
/// pl1, pl3, t24), where the hotwire's own turn of the right stick would spin the camera.
const BREAK_IN_TO_HOTWIRE: std::time::Duration = std::time::Duration::from_secs(20);

/// The hotwire of one seating at the wheel. [`TASK_START_ENGINE`] stays in the running list
/// for the whole drive of a hotwired car (pl1: from the hotwire until a police officer pulled
/// the player out, 45 s), so the task alone would hold the camera all drive long. The hotwire
/// is over once the entry state has left [`ENTRY_STATE_SEATED`] and come back to it, or once the
/// player drives ([`hotwire_over`]: gas or brake held); it is asked again only at the next
/// seating.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Hotwire {
    worked: bool,
    over: bool,
    /// This seating's start-engine task is a hotwire (a break-in just before, or the wires seen).
    armed: bool,
    /// When a break-in's entry state was last seen.
    broke_in_at: Option<std::time::Instant>,
}

impl Hotwire {
    /// `now` as read, with `hotwiring` cleared once this seating's hotwire is over.
    #[cfg(test)]
    fn step(&mut self, now: Entry, driver: bool) -> Entry {
        self.step_at(now, driver, std::time::Instant::now())
    }

    fn step_at(&mut self, mut now: Entry, driver: bool, at: std::time::Instant) -> Entry {
        if ENTRY_STATES_BREAK_IN.contains(&now.state) {
            self.broke_in_at = Some(at);
        }
        if !driver {
            *self = Self { broke_in_at: self.broke_in_at, ..Self::default() };
            return now;
        }
        if now.hotwiring && !self.armed {
            let after_break_in = self.broke_in_at.is_some_and(|t| at.saturating_duration_since(t) <= BREAK_IN_TO_HOTWIRE);
            if after_break_in || now.state == ENTRY_STATE_WIRES {
                self.armed = true;
                self.broke_in_at = None;
            } else {
                // An ordinary engine start: not the hotwire, nothing holds or turns.
                now.hotwiring = false;
            }
        }
        if now.hotwiring {
            if now.state != ENTRY_STATE_SEATED {
                self.worked = true;
            } else if self.worked && !self.over {
                self.over = true;
                tracing::info!("vehicle entry: the hotwire is over (the entry state is back to seated): the mouse moves the camera");
            }
            if self.over {
                now.hotwiring = false;
            }
        }
        // Once the player has driven off (gas or brake held, [`hotwire_over`]), nothing of this
        // seating holds the camera: a carjack's or break-in's flag that stays set while driving
        // (as the hotwire's task does) is let go too. A new seating asks again.
        if self.over {
            now.entering = false;
            now.jacking = false;
        }
        now
    }
}

static HOTWIRE: std::sync::Mutex<Hotwire> =
    std::sync::Mutex::new(Hotwire { worked: false, over: false, armed: false, broke_in_at: None });

/// The player drives while the hotwire is asked (the input's gas or brake held a moment): the
/// hotwire of this seating is over, and the mouse goes back to the camera.
pub fn hotwire_over() {
    let mut h = HOTWIRE.lock().unwrap_or_else(|e| e.into_inner());
    if !h.over {
        h.over = true;
        tracing::info!("vehicle entry: the hotwire is over (gas or brake held): the mouse moves the camera");
    }
}

/// Whether the local player is getting into a vehicle now (out of play, on another build or with
/// `LARP_VEHICLE=0`: never). Changes are logged (`vehicle entry:`), with the entry state hashes
/// seen, so a run's log tells the phases of a carjack, a break-in or a hotwire apart.
pub fn entry() -> Entry {
    static LAST: std::sync::Mutex<(Entry, Option<std::time::Instant>)> = std::sync::Mutex::new((
        Entry { entering: false, jacking: false, being_jacked: false, hotwiring: false, state: 0 },
        None,
    ));
    let base = super::IMAGE.load(Ordering::Acquire);
    let now = if base == 0 || !switched_on() || super::title_paused().is_some() || super::map_active() {
        Entry::default()
    } else {
        // SAFETY: the image of [`super::BUILD`] (`IMAGE` is set only for it).
        let driver = unsafe { seat_in(base) } == Seat::Driver;
        // SAFETY: as above.
        let now = HOTWIRE.lock().unwrap_or_else(|e| e.into_inner()).step_at(unsafe { entry_in(base) }, driver, std::time::Instant::now());
        log_running_kinds(driver, now.active());
        now
    };
    // Changes logged since the last start; a state that flickers stops being logged past this.
    static CHANGES: AtomicU32 = AtomicU32::new(0);
    const CHANGES_LOGGED: u32 = 32;
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let (was, since) = *last;
    let shown = |e: Entry| (e.entering, e.jacking, e.being_jacked, e.hotwiring, if e.active() { e.state } else { 0 });
    if shown(was) != shown(now) {
        let started = since.unwrap_or_else(std::time::Instant::now);
        let since = match (was.active(), now.active()) {
            (false, true) => {
                CHANGES.store(0, Ordering::Relaxed);
                tracing::info!(jacking = now.jacking, state = format_args!("{:#010x}", now.state), "vehicle entry: started");
                Some(std::time::Instant::now())
            }
            (true, false) => {
                tracing::info!(seconds = format_args!("{:.1}", started.elapsed().as_secs_f32()), "vehicle entry: ended");
                None
            }
            _ if CHANGES.fetch_add(1, Ordering::Relaxed) >= CHANGES_LOGGED => since,
            _ => {
                tracing::info!(
                    entering = now.entering,
                    jacking = now.jacking,
                    being_jacked = now.being_jacked,
                    hotwiring = now.hotwiring,
                    state = format_args!("{:#010x}", now.state),
                    at = format_args!("{:.1}", started.elapsed().as_secs_f32()),
                    "vehicle entry: changed"
                );
                since
            }
        };
        *last = (now, since);
    }
    now
}

/// The wheelchair Jason sits in at the hospital's discharge (chapter 1): the title seats him in it
/// as a vehicle's driver (model hash at the model info's `+0x60`; nameless, vehicle type 0, its
/// handling's top speed 14 km/h in the speedometer's log), but he shoots and aims from it as on
/// foot: RT fires, LT aims, the left stick pushes the chair.
pub(crate) const WHEELCHAIR_MODEL: u64 = 0x7f65_8022_2551_992e;

/// `LARP_WHEELCHAIR_ON_FOOT=1`: in the wheelchair ([`WHEELCHAIR_MODEL`]) the keyboard and mouse
/// use the on-foot bindings (the left button shoots, the right one aims, W A S D push the chair)
/// instead of the driving ones, where the left button was the drive-by's RB and W the gas's RT
/// (user 12-17: "i click on shooting nothing happen and sometime things happen").
pub fn wheelchair_on_foot() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_WHEELCHAIR_ON_FOOT").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("vehicle: the wheelchair takes the on-foot keys and mouse buttons (LARP_WHEELCHAIR_ON_FOOT=1)");
        }
        on
    })
}

/// Whether the local player sits in the wheelchair ([`WHEELCHAIR_MODEL`]).
pub fn in_wheelchair() -> bool {
    let Some((_, veh)) = player_vehicle() else {
        return false;
    };
    // SAFETY: `player_vehicle` gives a checked vehicle of the title's image.
    unsafe { is_wheelchair(veh) }
}

/// # Safety
/// `veh` is a checked vehicle.
unsafe fn is_wheelchair(veh: u64) -> bool {
    // SAFETY: the caller's.
    unsafe { model_of(veh) }.is_some_and(|(model, _)| model == WHEELCHAIR_MODEL)
}

/// Where the local player sits now: [`Seat::None`] on foot, out of play or on another build.
pub fn seat() -> Seat {
    static LAST: AtomicU8 = AtomicU8::new(0);
    let base = super::IMAGE.load(Ordering::Acquire);
    let seat = if base == 0 || !switched_on() || super::title_paused().is_some() || super::map_active() {
        Seat::None
    } else {
        // SAFETY: the image of [`super::BUILD`] (`IMAGE` is set only for it): its local player,
        // then its entity state, each pointer checked before it is read through.
        unsafe { seat_in(base) }
    };
    let code = seat as u8;
    if LAST.swap(code, Ordering::Relaxed) != code {
        tracing::info!(?seat, "vehicle: the player's seat changed");
    }
    seat
}

/// The vehicles' component table, as the peds' ([`PED_COMP_STRIDE`]): stride, map, pools.
const VEH_COMP_STRIDE: usize = 0x0abb_dfe4;
const VEH_COMP_MAP: usize = 0x0abb_dff0;
const VEH_COMP_POOLS: usize = 0x0abb_e000;

/// The vehicle the local player sits in (any seat): the title image's base and the vehicle.
/// `None` as [`seat`] has it: on foot, out of play, another build.
pub(crate) fn player_vehicle() -> Option<(usize, u64)> {
    let base = super::IMAGE.load(Ordering::Acquire);
    if base == 0 || !switched_on() || super::title_paused().is_some() || super::map_active() {
        return None;
    }
    // SAFETY: the image of [`super::BUILD`] (`IMAGE` is set only for it), each pointer checked
    // before it is read through.
    unsafe {
        let player = ((base + super::LOCAL_PLAYER) as *const u64).read_unaligned();
        if !super::ptr_ok(player) {
            return None;
        }
        let handle = ((player + 0x9c) as *const u32).read_unaligned();
        vehicle_ped_is_in(base, player, handle).map(|veh| (base, veh & !0x0f))
    }
}

/// Component `slot` of the vehicle with entity id `id`.
///
/// # Safety
/// `base` is the image of [`super::BUILD`].
pub(crate) unsafe fn vehicle_comp(base: usize, id: u32, slot: usize) -> Option<u64> {
    if (id & 0x003e_0000) != 0x0004_0000 {
        return None;
    }
    // SAFETY: `.data` globals of the image.
    unsafe {
        let stride = ((base + VEH_COMP_STRIDE) as *const u32).read_unaligned() as usize;
        let map = ((base + VEH_COMP_MAP) as *const u64).read_unaligned();
        let pools = ((base + VEH_COMP_POOLS) as *const u64).read_unaligned();
        ecs_slot_ptr((id & INVALID_HANDLE_IDX) as usize, stride, map, pools, slot)
    }
}

/// The model hash and the vehicle type ([`VEH_MODEL_TYPE_OFF`]) of the vehicle at `veh`.
///
/// # Safety
/// `veh` is a checked vehicle.
pub(crate) unsafe fn model_of(veh: u64) -> Option<(u64, u32)> {
    // SAFETY: the vehicle's model info, pointer-checked.
    unsafe {
        let info = ((veh + 0x20) as *const u64).read_unaligned();
        if !super::ptr_ok(info) || ((info + 0x99) as *const u8).read() & MODEL_TYPE_MASK != MODEL_TYPE_VEHICLE {
            return None;
        }
        Some((((info + 0x60) as *const u64).read_unaligned(), ((info + VEH_MODEL_TYPE_OFF) as *const u32).read_unaligned()))
    }
}

/// # Safety
/// `base` is the title image of [`super::BUILD`] (or a test arena covering its globals).
unsafe fn seat_in(base: usize) -> Seat {
    // SAFETY: the caller's; pointers checked.
    unsafe {
        let player = ((base + super::LOCAL_PLAYER) as *const u64).read_unaligned();
        if !super::ptr_ok(player) {
            return Seat::None;
        }
        let handle = ((player + 0x9c) as *const u32).read_unaligned();
        match vehicle_ped_is_in(base, player, handle) {
            None => Seat::None,
            Some(veh) if is_driver_of(base, veh, player) => {
                if is_aircraft(veh) {
                    Seat::AircraftPilot
                } else {
                    Seat::Driver
                }
            }
            Some(_) => Seat::Passenger,
        }
    }
}

/// # Safety
/// `map` and `pools` may be any values.
unsafe fn ecs_slot_ptr(ent_idx: usize, stride: usize, map: u64, pools: u64, comp_id: usize) -> Option<u64> {
    if ent_idx == INVALID_HANDLE_IDX as usize
        || !(1..=512).contains(&stride)
        || comp_id >= stride
        || !ptr_ok_u16(map)
        || !super::ptr_ok(pools)
    {
        return None;
    }
    // SAFETY: pointer-shaped tables, the component below the stride.
    unsafe {
        let slot = (map as *const u16).add(ent_idx * stride + comp_id).read_unaligned();
        if slot == 0xffff {
            return None;
        }
        let pool_base = ((pools + (comp_id * 16) as u64) as *const u64).read_unaligned();
        let elem_size = ((pools + (comp_id * 16 + 8) as u64) as *const u64).read_unaligned();
        if !super::ptr_ok(pool_base) || !(1..=0x4_0000).contains(&elem_size) {
            return None;
        }
        let comp = pool_base.checked_add(u64::from(slot).checked_mul(elem_size)?)?;
        super::ptr_ok(comp).then_some(comp)
    }
}

/// # Safety
/// `base` is the image of [`super::BUILD`].
unsafe fn ped_comp(base: usize, ped_handle: u32, comp_id: usize) -> Option<u64> {
    if (ped_handle & 0x003e_0000) != 0x0006_0000 {
        return None;
    }
    // SAFETY: `.data` globals of the image.
    unsafe {
        let stride = ((base + PED_COMP_STRIDE) as *const u32).read_unaligned() as usize;
        let map = ((base + PED_COMP_MAP) as *const u64).read_unaligned();
        let pools = ((base + PED_COMP_POOLS) as *const u64).read_unaligned();
        ecs_slot_ptr((ped_handle & INVALID_HANDLE_IDX) as usize, stride, map, pools, comp_id)
    }
}

/// # Safety
/// `base` is the image of [`super::BUILD`].
unsafe fn ped_from_pool_ref(base: usize, ped_ref: u32) -> Option<u64> {
    let idx = ped_ref & INVALID_HANDLE_IDX;
    if idx == INVALID_HANDLE_IDX {
        return None;
    }
    // SAFETY: the ped pool (a `.data` global), its fields pointer-checked.
    unsafe {
        let mut pool = ((base + PED_POOL) as *const u64).read_unaligned();
        if !super::ptr_ok(pool) {
            pool = ((base + ENTITY_POOL_PED) as *const u64).read_unaligned();
        }
        if !super::ptr_ok(pool) {
            return None;
        }
        let storage = (pool as *const u64).read_unaligned();
        let elem_size = u64::from(((pool + 0x08) as *const u32).read_unaligned());
        let flags_ptr = ((pool + 0x28) as *const u64).read_unaligned();
        let occ_mask = ((pool + 0x30) as *const u32).read_unaligned();
        if !super::ptr_ok(storage) || !super::ptr_ok(flags_ptr) || occ_mask == 0 || !(1..=0x4_0000).contains(&elem_size) {
            return None;
        }
        let flag = ((flags_ptr + u64::from(idx) * 4) as *const u32).read_unaligned();
        if (flag & occ_mask) != occ_mask || (flag & 0x07fe_0000) != (ped_ref & 0xfffe_0000) {
            return None;
        }
        let ped = storage.checked_add(u64::from(idx).checked_mul(elem_size)?)?;
        (super::ptr_ok(ped) && ((ped + 0x30) as *const u8).read() == ENTITY_TYPE_PED).then_some(ped)
    }
}

/// # Safety
/// `base` is the image of [`super::BUILD`]; `player` a checked pointer.
unsafe fn vehicle_ped_is_in(base: usize, player: u64, ped_handle: u32) -> Option<u64> {
    // SAFETY: the player checked a ped, then its vehicle components.
    unsafe {
        if ((player + 0x30) as *const u8).read() != ENTITY_TYPE_PED {
            return None;
        }
        if let Some(comp) = ped_comp(base, ped_handle, PED_COMP_VEHICLE) {
            let flags = ((comp + 0x10) as *const u32).read_unaligned();
            let veh = ((comp + 0x898) as *const u64).read_unaligned();
            if flags & PED_IN_VEHICLE_BIT != 0
                && super::ptr_ok(veh)
                && ((veh + 0x30) as *const u8).read() == ENTITY_TYPE_VEHICLE
            {
                return Some(veh);
            }
        }
        if let Some(comp) = ped_comp(base, ped_handle, PED_COMP_VEH_ALT)
            && ((comp + 0xdb2) as *const u8).read() & 1 != 0
        {
            let veh = ((comp + 0xda0) as *const u64).read_unaligned();
            if super::ptr_ok(veh) && ((veh + 0x30) as *const u8).read() == ENTITY_TYPE_VEHICLE {
                return Some(veh);
            }
        }
        None
    }
}

/// # Safety
/// `base` is the image of [`super::BUILD`].
unsafe fn veh_seat_comp(base: usize, veh_handle: u32) -> Option<u64> {
    if (veh_handle & 0x003e_0000) != 0x0004_0000 {
        return None;
    }
    let ent_idx = (veh_handle & INVALID_HANDLE_IDX) as usize;
    let type_idx = ((veh_handle >> 17) & 0x1f) as usize;
    // SAFETY: the registry, in the image's `.data` (32 entries).
    unsafe {
        let reg = base + GLOBAL_COMP_REGISTRY + type_idx * GLOBAL_COMP_REG_STRIDE;
        let stride = ((reg + 0x14) as *const u32).read_unaligned() as usize;
        let comp_slot = ((reg + VEH_SEAT_COMP_SLOT_OFF) as *const u8).read() as usize;
        if comp_slot == 0xff {
            return None;
        }
        let map = ((reg + 0x20) as *const u64).read_unaligned();
        let pools = ((reg + 0x30) as *const u64).read_unaligned();
        ecs_slot_ptr(ent_idx, stride, map, pools, comp_slot)
    }
}

/// # Safety
/// `base` is the image of [`super::BUILD`]; `veh` a checked vehicle.
unsafe fn is_driver_of(base: usize, veh: u64, player: u64) -> bool {
    // SAFETY: the vehicle's seat manager (`seat_comp + 0x40`) and its driver's ped.
    unsafe {
        let veh_handle = ((veh + 0x9c) as *const u32).read_unaligned();
        let Some(seat_comp) = veh_seat_comp(base, veh_handle) else {
            return false;
        };
        let seat_mgr = seat_comp + 0x40;
        let driver_seat = (seat_mgr as *const u8).read() as usize;
        if driver_seat > 0x0f {
            return false;
        }
        let ped_ref = ((seat_mgr + 0x44 + (driver_seat * 4) as u64) as *const u32).read_unaligned();
        ped_from_pool_ref(base, ped_ref) == Some(player)
    }
}

/// # Safety
/// `veh` may be any value.
unsafe fn is_aircraft(veh: u64) -> bool {
    let veh = veh & !0x0f;
    if !super::ptr_ok(veh) {
        return false;
    }
    // SAFETY: the vehicle's model info, pointer-checked.
    unsafe {
        let model_info = ((veh + 0x20) as *const u64).read_unaligned();
        if !super::ptr_ok(model_info) || ((model_info + 0x99) as *const u8).read() & MODEL_TYPE_MASK != MODEL_TYPE_VEHICLE {
            return false;
        }
        let veh_type = ((model_info + VEH_MODEL_TYPE_OFF) as *const u32).read_unaligned();
        veh_type <= 6 && (VEH_TYPE_AIRCRAFT_MASK >> veh_type) & 1 != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hotwire_ends_when_its_state_comes_back_to_seated_or_the_player_drives() {
        let at = |hotwiring, state| Entry { entering: false, jacking: false, being_jacked: false, hotwiring, state };
        let mut h = Hotwire::default();
        // pl1: a break-in at the door, then seated, the start-engine task runs; the wires are
        // worked; back to seated.
        let door = Entry { entering: true, jacking: false, being_jacked: false, hotwiring: false, state: 0x6abf_7836 };
        assert_eq!(h.step(door, false), door);
        assert!(h.step(at(true, ENTRY_STATE_SEATED), true).hotwiring, "the prompt: the mouse is the stick");
        assert!(h.step(at(true, 0x7755_e70d), true).hotwiring, "the wires worked");
        assert!(!h.step(at(true, ENTRY_STATE_SEATED), true).hotwiring, "the engine runs: the camera is back");
        assert!(!h.step(at(true, ENTRY_STATE_SEATED), true).hotwiring, "the task stays all drive: still the camera");
        // Out of the seat: the next seating asks again.
        assert_eq!(h.step(at(false, 0), false), at(false, 0));
        assert!(!h.step(at(true, ENTRY_STATE_SEATED), true).hotwiring, "no break-in: an ordinary engine start");
        assert_eq!(h.step(at(false, 0), false), at(false, 0));
        assert_eq!(h.step(door, false), door);
        assert!(h.step(at(true, ENTRY_STATE_SEATED), true).hotwiring, "a new seating's hotwire");
        // The player drives before the state moved (gas or brake held).
        h.over = true;
        assert!(!h.step(at(true, ENTRY_STATE_SEATED), true).hotwiring);
        // Not the hotwire: passed through as read.
        assert_eq!(h.step(at(false, 0x1234_5678), true), at(false, 0x1234_5678));
    }

    #[test]
    fn an_engine_start_without_a_break_in_is_no_hotwire() {
        let at = |hotwiring, state| Entry { entering: false, jacking: false, being_jacked: false, hotwiring, state };
        let t0 = std::time::Instant::now();
        let mut h = Hotwire::default();
        // pl3 / t24: a carjack or a plain entry, then the start-engine task at the wheel.
        assert!(!h.step_at(at(true, ENTRY_STATE_SEATED), true, t0).hotwiring);
        assert!(!h.step_at(at(true, 0x6b18_29b4), true, t0).hotwiring);
        // The wires' own state still tells a hotwire.
        assert!(h.step_at(at(true, ENTRY_STATE_WIRES), true, t0).hotwiring);
        // A break-in long before is not this seating's.
        let mut h = Hotwire::default();
        let door = Entry { entering: true, jacking: false, being_jacked: false, hotwiring: false, state: 0x305e_0bf1 };
        h.step_at(door, false, t0);
        let late = t0 + BREAK_IN_TO_HOTWIRE + std::time::Duration::from_secs(1);
        assert!(!h.step_at(at(true, ENTRY_STATE_SEATED), true, late).hotwiring);
        // Within the window it is.
        let mut h = Hotwire::default();
        h.step_at(door, false, t0);
        assert!(h.step_at(at(true, ENTRY_STATE_SEATED), true, t0 + std::time::Duration::from_secs(5)).hotwiring);
    }

    #[test]
    fn a_carjack_flag_that_stays_set_lets_go_once_the_player_drives() {
        let jack = Entry { entering: false, jacking: true, being_jacked: false, hotwiring: false, state: ENTRY_STATE_SEATED };
        let mut h = Hotwire::default();
        assert!(h.step(jack, true).active(), "the jack: the camera holds");
        h.over = true; // gas or brake held a moment ([`hotwire_over`])
        assert!(!h.step(jack, true).active(), "driving: the flag left set no longer holds the camera");
        assert_eq!(h.step(Entry::default(), false), Entry::default());
        assert!(h.step(jack, true).active(), "a new seating holds again");
    }

    #[test]
    fn auto_holds_for_1_5_s_after_the_mouse_moved() {
        assert!(!bypass_at(AutoCenter::On, 100, 200));
        assert!(bypass_at(AutoCenter::Off, 0, 10_000_000));
        assert!(!bypass_at(AutoCenter::Auto, 0, 500_000), "no motion yet: the title centres");
        assert!(bypass_at(AutoCenter::Auto, 1_000_000, 2_499_999));
        assert!(!bypass_at(AutoCenter::Auto, 1_000_000, 2_500_000));
        assert_eq!(AutoCenter::parse(" AUTO "), Some(AutoCenter::Auto));
        assert_eq!(AutoCenter::parse("0"), Some(AutoCenter::Off));
        assert_eq!(AutoCenter::parse("on"), Some(AutoCenter::On));
        assert_eq!(AutoCenter::parse("sometimes"), None);
        assert_eq!(AutoCenter::default(), AutoCenter::Auto);
    }

    /// A fake image and heap: the player a ped in a car's driver seat, through the component
    /// tables as the title keeps them; then a passenger, then a plane's pilot, then on foot.
    #[test]
    fn the_seat_is_read_through_the_component_tables() {
        // Aligned buffers (u64) standing for the image's globals and the heap.
        let mut image = vec![0u64; (GLOBAL_COMP_REGISTRY + 32 * GLOBAL_COMP_REG_STRIDE) / 8 + 16];
        let mut heap = vec![0u64; 0x2000];
        let base = image.as_mut_ptr() as usize;
        let h = heap.as_mut_ptr() as usize;
        let put = |at: usize, off: usize, v: &[u8]| {
            // SAFETY: inside the buffers (offsets below their sizes).
            unsafe { std::ptr::copy_nonoverlapping(v.as_ptr(), (at + off) as *mut u8, v.len()) }
        };
        // Heap layout (byte offsets from `h`).
        let (storage, player, veh, model) = (0x100, 0x400, 0x600, 0x800);
        let (pool, storage_flags, seat_map, seat_pools, seat_comp) = (0x1800, 0x1900, 0x1a00, 0x1b00, 0x1c00);
        let (ped_map, ped_pools, veh_comp) = (0x2000, 0x2400, 0x3000);
        let ped_handle: u32 = 0x0006_0000 | 3; // a ped, index 3
        let veh_handle: u32 = 0x0004_0000 | 5; // type index 2 (a vehicle), index 5
        // The player: a ped with its handle.
        put(h, player + 0x30, &[ENTITY_TYPE_PED]);
        put(h, player + 0x9c, &ped_handle.to_ne_bytes());
        put(base, super::super::LOCAL_PLAYER, &((h + player) as u64).to_ne_bytes());
        // The peds' component table: stride 0x50, map[3 * 0x50 + 0x47] = slot 0 of pool 0x47.
        put(base, PED_COMP_STRIDE, &0x50u32.to_ne_bytes());
        put(base, PED_COMP_MAP, &((h + ped_map) as u64).to_ne_bytes());
        put(base, PED_COMP_POOLS, &((h + ped_pools) as u64).to_ne_bytes());
        let mut map = vec![0xffffu16; 4 * 0x50];
        map[3 * 0x50 + PED_COMP_VEHICLE] = 0;
        let map_bytes: Vec<u8> = map.iter().flat_map(|v| v.to_ne_bytes()).collect();
        assert!(map_bytes.len() <= ped_pools - ped_map);
        put(h, ped_map, &map_bytes);
        put(h, ped_pools + PED_COMP_VEHICLE * 16, &((h + veh_comp) as u64).to_ne_bytes());
        put(h, ped_pools + PED_COMP_VEHICLE * 16 + 8, &0x900u64.to_ne_bytes());
        // Its vehicle component: in a vehicle, the vehicle's pointer.
        put(h, veh_comp + 0x10, &PED_IN_VEHICLE_BIT.to_ne_bytes());
        put(h, veh_comp + 0x898, &((h + veh) as u64).to_ne_bytes());
        // The vehicle: its type, handle and a car's model.
        put(h, veh + 0x30, &[ENTITY_TYPE_VEHICLE]);
        put(h, veh + 0x9c, &veh_handle.to_ne_bytes());
        put(h, veh + 0x20, &((h + model) as u64).to_ne_bytes());
        put(h, model + 0x99, &[MODEL_TYPE_VEHICLE]);
        put(h, model + VEH_MODEL_TYPE_OFF as usize, &0u32.to_ne_bytes());
        // The registry entry of type index 2: stride 4, the seat component in slot 1.
        let reg = GLOBAL_COMP_REGISTRY + 2 * GLOBAL_COMP_REG_STRIDE;
        put(base, reg + 0x14, &4u32.to_ne_bytes());
        put(base, reg + VEH_SEAT_COMP_SLOT_OFF, &[1]);
        put(base, reg + 0x20, &((h + seat_map) as u64).to_ne_bytes());
        put(base, reg + 0x30, &((h + seat_pools) as u64).to_ne_bytes());
        put(h, seat_map + (5 * 4 + 1) * 2, &0u16.to_ne_bytes());
        put(h, seat_pools + 16, &((h + seat_comp) as u64).to_ne_bytes());
        put(h, seat_pools + 16 + 8, &0x100u64.to_ne_bytes());
        // Its seat manager: the driver's seat 0, its ped reference = the player's.
        put(h, seat_comp + 0x40, &[0]);
        let ped_ref: u32 = 0x0006_0000 | 3;
        put(h, seat_comp + 0x40 + 0x44, &ped_ref.to_ne_bytes());
        // The ped pool: storage (the player at index 3, 0x100 bytes each), flags.
        assert_eq!(storage + 3 * 0x100, player);
        put(base, PED_POOL, &((h + pool) as u64).to_ne_bytes());
        put(h, pool, &((h + storage) as u64).to_ne_bytes());
        put(h, pool + 0x08, &0x100u32.to_ne_bytes());
        put(h, pool + 0x28, &((h + storage_flags) as u64).to_ne_bytes());
        put(h, pool + 0x30, &1u32.to_ne_bytes());
        put(h, storage_flags + 3 * 4, &((ped_ref & 0x07fe_0000) | 1).to_ne_bytes());
        // SAFETY: `base` and the heap hold every field read above.
        let seat = || unsafe { seat_in(base) };
        assert_eq!(seat(), Seat::Driver);
        // SAFETY: as above.
        assert!(!unsafe { is_wheelchair((h + veh) as u64) }, "a car is no wheelchair");
        put(h, model + 0x60, &WHEELCHAIR_MODEL.to_ne_bytes());
        // SAFETY: as above.
        assert!(unsafe { is_wheelchair((h + veh) as u64) }, "the wheelchair's model, read as the speedometer reads it");
        assert_eq!(seat(), Seat::Driver, "seated in it as its driver: only the keys' context plays it as on foot");
        put(h, model + 0x60, &0u64.to_ne_bytes());
        // Another ped in the driver's seat: a passenger.
        put(h, seat_comp + 0x40 + 0x44, &(0x0006_0000u32 | 2).to_ne_bytes());
        assert_eq!(seat(), Seat::Passenger);
        // Back at the wheel, of a plane (type 1).
        put(h, seat_comp + 0x40 + 0x44, &ped_ref.to_ne_bytes());
        put(h, model + VEH_MODEL_TYPE_OFF as usize, &1u32.to_ne_bytes());
        assert_eq!(seat(), Seat::AircraftPilot);
        // Out: the in-vehicle bit off.
        put(h, veh_comp + 0x10, &0u32.to_ne_bytes());
        assert_eq!(seat(), Seat::None);
        drop((image, heap));
    }

    /// A fake image and heap: the player's vehicle component (`0x47`) and task component (`0x46`)
    /// through the component tables; the enter-vehicle task in its running-task list, then a
    /// stale entry of it, then a carjack, then the locked door's list.
    #[test]
    fn getting_in_is_read_as_the_titles_natives_read_it() {
        let mut image = vec![0u64; (GLOBAL_COMP_REGISTRY + 32 * GLOBAL_COMP_REG_STRIDE) / 8 + 16];
        let mut heap = vec![0u64; 0x1000];
        let base = image.as_mut_ptr() as usize;
        let h = heap.as_mut_ptr() as usize;
        let put = |at: usize, off: usize, v: &[u8]| {
            // SAFETY: inside the buffers (offsets below their sizes).
            unsafe { std::ptr::copy_nonoverlapping(v.as_ptr(), (at + off) as *mut u8, v.len()) }
        };
        let (player, ped_map, ped_pools, veh_comp, task_comp) = (0x100, 0x400, 0x800, 0x1000, 0x2000);
        let ped_handle: u32 = 0x0006_0000 | 3;
        put(h, player + 0x30, &[ENTITY_TYPE_PED]);
        put(h, player + 0x9c, &ped_handle.to_ne_bytes());
        put(base, super::super::LOCAL_PLAYER, &((h + player) as u64).to_ne_bytes());
        put(base, PED_COMP_STRIDE, &0x50u32.to_ne_bytes());
        put(base, PED_COMP_MAP, &((h + ped_map) as u64).to_ne_bytes());
        put(base, PED_COMP_POOLS, &((h + ped_pools) as u64).to_ne_bytes());
        let mut map = vec![0xffffu16; 4 * 0x50];
        map[3 * 0x50 + PED_COMP_VEHICLE] = 0;
        map[3 * 0x50 + PED_COMP_VEH_ALT] = 0;
        let map_bytes: Vec<u8> = map.iter().flat_map(|v| v.to_ne_bytes()).collect();
        put(h, ped_map, &map_bytes);
        for (comp, at) in [(PED_COMP_VEHICLE, veh_comp), (PED_COMP_VEH_ALT, task_comp)] {
            put(h, ped_pools + comp * 16, &((h + at) as u64).to_ne_bytes());
            put(h, ped_pools + comp * 16 + 8, &0x900u64.to_ne_bytes());
        }
        // SAFETY: `base` and the heap hold every field read.
        let entry = || unsafe { entry_in(base) };
        assert_eq!(entry(), Entry::default(), "on foot, nothing running");
        // The enter-vehicle task in slot 2, generation 5, among two others.
        let list = task_comp + TASK_LIST as usize;
        let enter: u32 = (TASK_ENTER_VEHICLE << 16) | (2 << 12) | (5 << 8);
        for (i, e) in [0x0012_0000u32, enter, 0x00a0_1100].into_iter().enumerate() {
            put(h, list + i * 4, &e.to_ne_bytes());
        }
        put(h, list + TASK_LIST_COUNT as usize, &3i32.to_ne_bytes());
        put(h, list + TASK_LIST_FILTER as usize, &(1u64 << (TASK_ENTER_VEHICLE % 64)).to_ne_bytes());
        put(h, list + TASK_LIST_GENERATIONS as usize + 2, &[5]);
        assert!(entry().entering && entry().active() && !entry().jacking);
        // Its slot reused (generation 6): stale, not running.
        put(h, list + TASK_LIST_GENERATIONS as usize + 2, &[6]);
        assert!(!entry().active());
        // A carjack: the vehicle component's flag, with its state hash.
        put(h, veh_comp + VEH_COMP_JACK_FLAGS as usize, &[JACKING_BIT]);
        put(h, veh_comp + VEH_COMP_ENTRY_STATE as usize, &0x1234_5678u32.to_ne_bytes());
        assert_eq!(entry(), Entry { entering: false, jacking: true, being_jacked: false, hotwiring: false, state: 0x1234_5678 });
        // Being pulled out is not the player getting in.
        put(h, veh_comp + VEH_COMP_JACK_FLAGS as usize, &[BEING_JACKED_BIT]);
        assert!(entry().being_jacked && !entry().active());
        // A locked door: the second list, its flag set.
        let locked = task_comp + TASK_LIST_LOCKED as usize;
        put(h, locked, &(TASK_ENTER_VEHICLE << 16).to_ne_bytes());
        put(h, locked + TASK_LIST_COUNT as usize, &1i32.to_ne_bytes());
        assert!(!entry().active(), "its flag not set");
        put(h, task_comp + TASK_LIST_LOCKED_FLAG as usize, &[0x20]);
        assert!(entry().entering);
        // A count past the list's room reads as none.
        put(h, locked + TASK_LIST_COUNT as usize, &1000i32.to_ne_bytes());
        assert!(!entry().entering);
        drop((image, heap));
    }
}
